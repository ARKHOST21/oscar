//! End-to-end encryption: `matrix-sdk-crypto`'s `OlmMachine` driven by
//! Oscar's own HTTP client.
//!
//! The machine owns the cryptography and the state (Olm account, sessions,
//! Megolm keys, tracked devices) in a persistent SQLite store. This module only
//! moves data: sync responses in, the machine's requests out over HTTP, their
//! responses back in. It never logs plaintext or key material.

use crate::{MatrixError, encode_segment};
use matrix_sdk_crypto::types::events::room::encrypted::EncryptedEvent;
use matrix_sdk_crypto::types::requests::{AnyOutgoingRequest, ToDeviceRequest};
use matrix_sdk_crypto::{
    CollectStrategy, DecryptionSettings, EncryptionSettings, EncryptionSyncChanges, OlmMachine,
    OlmMachineBuilder, TrustRequirement,
};
use matrix_sdk_sqlite::SqliteCryptoStore;
use oscar_core::Secret;
use ruma::api::client::sync::sync_events::DeviceLists;
use ruma::api::{IncomingResponse, IncomingResponseExt};
use ruma::events::{AnyMessageLikeEventContent, AnyToDeviceEvent};
use ruma::serde::Raw;
use ruma::{OneTimeKeyAlgorithm, OwnedUserId, RoomId, TransactionId, UInt, UserId};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Whose devices Oscar trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Decrypt from, and share keys with, devices cross-signed by their owner.
    CrossSigned,
    /// Any device.
    Any,
}

impl Trust {
    /// `MATRIX_E2EE_TRUST`: `cross-signed` (default) or `any`.
    pub fn from_env() -> Result<Self, MatrixError> {
        match std::env::var("MATRIX_E2EE_TRUST").ok().as_deref() {
            None | Some("") | Some("cross-signed") => Ok(Self::CrossSigned),
            Some("any") => Ok(Self::Any),
            Some(other) => Err(MatrixError::Decode(format!(
                "MATRIX_E2EE_TRUST must be cross-signed or any, not {other:?}"
            ))),
        }
    }

    fn decryption(self) -> DecryptionSettings {
        DecryptionSettings {
            sender_device_trust_requirement: match self {
                Self::CrossSigned => TrustRequirement::CrossSignedOrLegacy,
                Self::Any => TrustRequirement::Untrusted,
            },
        }
    }

    fn sharing(self) -> CollectStrategy {
        match self {
            Self::CrossSigned => CollectStrategy::IdentityBasedStrategy,
            Self::Any => CollectStrategy::AllDevices,
        }
    }
}

/// What `ensure_cross_signing` found or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossSigning {
    /// Identity created, published, and this device signed by it.
    Bootstrapped,
    /// Already published by this store.
    AlreadySet,
    /// The account has an identity this store does not hold (made by another
    /// client). Left alone; verify Oscar's session from that client.
    ForeignIdentity,
    /// The homeserver wants a password to publish keys; nothing published.
    NeedsInteractiveAuth,
    /// The account's existing identity was imported from secret storage
    /// with the recovery key, and this device is signed by it.
    Imported,
}

/// Outcome of decrypting one timeline event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decryption {
    /// The event with its plaintext `type` and `content`; envelope fields
    /// (`event_id`, `sender`, `origin_server_ts`) are the server's.
    Plain(serde_json::Value),
    /// The room key has not arrived (yet). Retry after later syncs.
    MissingKey(String),
    /// The sender's device does not meet the trust policy.
    Untrusted(String),
    /// Anything else (bad ciphertext, replay, unsupported algorithm).
    Failed(String),
}

pub struct Crypto {
    machine: OlmMachine,
    base: String,
    token: Secret,
    http: reqwest::Client,
    trust: Trust,
    store: PathBuf,
    /// One pump at a time: the sync loop and a send must not both send the
    /// same outgoing request. It is held while requests are on their way to
    /// the homeserver, so the receiving loop never waits for it without a
    /// limit (see [`Crypto::receive_sync_beside`]).
    pump: tokio::sync::Mutex<()>,
    /// How long the homeserver gets to answer one request.
    timeout: std::time::Duration,
    /// A flush for the receiving loop is running on a task of its own.
    flushing: std::sync::atomic::AtomicBool,
    /// Flushes that took the pump so far, and the newest of them that sent
    /// everything queued.
    flushes_begun: std::sync::atomic::AtomicU64,
    flushes_done: std::sync::atomic::AtomicU64,
    /// The devices behind new keys are known once a flush begun at this
    /// count or later is done (see [`Crypto::devices_outstanding`]).
    devices_due: std::sync::atomic::AtomicU64,
}

/// How a flush the receiving loop waited for ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flushed {
    Done,
    Failed,
    /// Not within the wait; it goes on beside.
    Late,
}

/// How long the receiving loop waits for the devices behind new keys to be
/// fetched (so the keys, and the messages they open, are judged knowing
/// the device) before it goes on without them.
pub const SENDER_DEVICES_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// After a flush for the receiving loop failed, the next one waits this
/// long (what was queued stays queued; a send flushes too).
const FLUSH_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

impl Crypto {
    /// Open (or create) the store for `user`/`device` under `root` and publish
    /// device keys if needed.
    pub async fn open(
        base: &str,
        token: &str,
        user: &str,
        device: &str,
        root: &Path,
        trust: Trust,
    ) -> Result<Self, MatrixError> {
        Self::open_with(
            base,
            token,
            user,
            device,
            root,
            trust,
            crate::http_builder().build().unwrap_or_default(),
            crate::REQUEST_TIMEOUT,
        )
        .await
    }

    /// [`Crypto::open`], talking to the homeserver through `http` (the
    /// client's own, with `MATRIX_PROXY`), each request answered within
    /// `timeout`.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_with(
        base: &str,
        token: &str,
        user: &str,
        device: &str,
        root: &Path,
        trust: Trust,
        http: reqwest::Client,
        timeout: std::time::Duration,
    ) -> Result<Self, MatrixError> {
        let user_id = UserId::parse(user).map_err(|e| MatrixError::Decode(e.to_string()))?;
        let device_id: ruma::OwnedDeviceId = device.into();
        let user_dir = root.join(encode_segment(user));
        let store = user_dir.join(encode_segment(device));
        for dir in [root, user_dir.as_path(), store.as_path()] {
            create_private_dir(dir)?;
        }
        let passphrase = std::env::var("MATRIX_CRYPTO_PASSPHRASE")
            .ok()
            .filter(|p| !p.is_empty());
        let sqlite = SqliteCryptoStore::open(&store, passphrase.as_deref())
            .await
            .map_err(|e| MatrixError::Crypto(format!("open crypto store: {e}")))?;
        let machine = OlmMachineBuilder::new(&user_id, &device_id)
            .with_crypto_store(sqlite)
            .build()
            .await
            .map_err(|e| MatrixError::Crypto(format!("load crypto account: {e}")))?;
        let crypto = Self {
            machine,
            base: base.trim_end_matches('/').to_string(),
            token: Secret::new(token),
            http,
            trust,
            store,
            pump: tokio::sync::Mutex::new(()),
            timeout,
            flushing: std::sync::atomic::AtomicBool::new(false),
            flushes_begun: Default::default(),
            flushes_done: Default::default(),
            devices_due: Default::default(),
        };
        crypto.flush().await?;
        Ok(crypto)
    }

    /// Give the homeserver `timeout` to answer each request from now on.
    pub fn with_request_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout.max(std::time::Duration::from_millis(1));
        self
    }

    pub fn trust(&self) -> Trust {
        self.trust
    }

    /// Room-key forwarding is a cargo feature of `matrix-sdk-crypto`
    /// (`automatic-room-key-forwarding`) that Oscar does not enable, so it is
    /// off by construction. Exposed so a test can hold that line.
    pub fn forwards_room_keys(&self) -> bool {
        self.machine.is_room_key_forwarding_enabled()
    }

    pub fn store_path(&self) -> &Path {
        &self.store
    }

    /// This device's ed25519 signing key (base64), as published.
    pub fn ed25519(&self) -> String {
        self.machine.identity_keys().ed25519.to_base64()
    }

    /// Check that the server's copy of our device key is ours. A mismatch
    /// means the store and the server disagree about who this device is.
    pub async fn check_published_key(&self) -> Result<(), MatrixError> {
        let user = self.machine.user_id().to_string();
        let device = self.machine.device_id().to_string();
        let body = serde_json::json!({"device_keys": {user.clone(): [device.clone()]}});
        let value = self.post("/_matrix/client/v3/keys/query", &body).await?;
        let published = value
            .pointer(&format!(
                "/device_keys/{}/{}/keys/ed25519:{}",
                json_pointer(&user),
                json_pointer(&device),
                json_pointer(&device)
            ))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        match published {
            Some(key) if key == self.ed25519() => Ok(()),
            Some(_) => Err(MatrixError::Crypto(
                "the homeserver has different keys for this device than the local crypto store; \
                 E2EE is disabled for this device (use a new login)"
                    .into(),
            )),
            None => Err(MatrixError::Crypto(
                "this device's keys are not published on the homeserver".into(),
            )),
        }
    }

    /// Make sure this account has a cross-signing identity and this device is
    /// signed by it, so clients that exclude unsigned ("insecure") devices
    /// still share room keys with Oscar. Never resets an identity the server
    /// already has: that would break every other session's trust.
    pub async fn ensure_cross_signing(&self) -> Result<CrossSigning, MatrixError> {
        let user = self.machine.user_id().to_string();
        let query = self
            .post(
                "/_matrix/client/v3/keys/query",
                &serde_json::json!({"device_keys": {user.clone(): []}}),
            )
            .await?;
        let on_server = query
            .pointer(&format!("/master_keys/{}", json_pointer(&user)))
            .is_some_and(|v| !v.is_null());
        let local = self.machine.cross_signing_status().await;
        let local_complete = local.has_master && local.has_self_signing && local.has_user_signing;
        if on_server {
            return Ok(if local_complete {
                CrossSigning::AlreadySet
            } else {
                CrossSigning::ForeignIdentity
            });
        }

        let _pump = self.pump.lock().await;
        let crypto_err = |e: &dyn std::fmt::Display| MatrixError::Crypto(e.to_string());
        // Nothing on the server: a local identity that never got published
        // can be replaced safely.
        let requests = self
            .machine
            .bootstrap_cross_signing(local.has_master)
            .await
            .map_err(|e| crypto_err(&e))?;
        if let Some(r) = &requests.upload_keys_req {
            self.send_request(r.request_id(), r.request()).await?;
        }
        let signing = &requests.upload_signing_keys_req;
        let mut body = serde_json::Map::new();
        for (name, key) in [
            ("master_key", &signing.master_key),
            ("self_signing_key", &signing.self_signing_key),
            ("user_signing_key", &signing.user_signing_key),
        ] {
            if let Some(key) = key {
                body.insert(
                    name.into(),
                    serde_json::to_value(key).map_err(|e| MatrixError::Decode(e.to_string()))?,
                );
            }
        }
        let raw = match self
            .post_raw(
                "/_matrix/client/v3/keys/device_signing/upload",
                &serde_json::Value::Object(body),
            )
            .await
        {
            Ok(raw) => raw,
            Err(MatrixError::Status { status: 401, .. }) => {
                return Ok(CrossSigning::NeedsInteractiveAuth);
            }
            Err(e) => return Err(e),
        };
        let parsed = parse::<ruma::api::client::keys::upload_signing_keys::v3::Response>(raw)?;
        self.machine
            .mark_request_as_sent(
                &TransactionId::new(),
                matrix_sdk_crypto::types::requests::AnyIncomingResponse::SigningKeysUpload(&parsed),
            )
            .await
            .map_err(|e| crypto_err(&e))?;
        let signatures = serde_json::to_value(&requests.upload_signatures_req.signed_keys)
            .map_err(|e| MatrixError::Decode(e.to_string()))?;
        let raw = self
            .post_raw("/_matrix/client/v3/keys/signatures/upload", &signatures)
            .await?;
        let parsed = parse::<ruma::api::client::keys::upload_signatures::v3::Response>(raw)?;
        self.machine
            .mark_request_as_sent(&TransactionId::new(), &parsed)
            .await
            .map_err(|e| crypto_err(&e))?;
        Ok(CrossSigning::Bootstrapped)
    }

    /// Import the account's existing cross-signing keys from secret storage
    /// (SSSS) with the recovery key — or the passphrase it was made from —
    /// then sign this device with them, so clients that trust the account's
    /// identity trust Oscar's session too. For an account whose identity
    /// another client made ([`CrossSigning::ForeignIdentity`]). The key
    /// opens the secrets here and is never stored, logged or sent.
    pub async fn import_cross_signing(
        &self,
        recovery: &Secret,
    ) -> Result<CrossSigning, MatrixError> {
        use matrix_sdk_crypto::secret_storage::{AesHmacSha2EncryptedData, SecretStorageKey};
        use ruma::events::EventContentFromType;
        use ruma::events::secret::request::SecretName;
        use ruma::events::secret_storage::key::SecretStorageKeyEventContent;
        let crypto_err = |e: &dyn std::fmt::Display| MatrixError::Crypto(e.to_string());
        let user = self.machine.user_id().to_owned();
        let data = |kind: String| {
            let path = format!(
                "/_matrix/client/v3/user/{}/account_data/{}",
                encode_segment(user.as_str()),
                encode_segment(&kind)
            );
            async move { self.get(&path).await }
        };
        let default = data("m.secret_storage.default_key".into())
            .await
            .map_err(|e| MatrixError::Crypto(format!("the account has no secret storage ({e})")))?;
        let key_id = default
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| MatrixError::Crypto("secret storage names no default key".into()))?
            .to_string();
        let kind = format!("m.secret_storage.key.{key_id}");
        let description = data(kind.clone()).await?;
        let raw = serde_json::value::RawValue::from_string(description.to_string())
            .map_err(|e| MatrixError::Decode(e.to_string()))?;
        let content = SecretStorageKeyEventContent::from_parts(&kind, &raw)
            .map_err(|e| MatrixError::Decode(format!("secret storage key: {e}")))?;
        let key = SecretStorageKey::from_account_data(recovery.expose().trim(), content).map_err(
            |_| {
                MatrixError::Crypto(
                    "MATRIX_RECOVERY_KEY does not open this account's secret storage".into(),
                )
            },
        )?;
        let mut seeds = Vec::new();
        for name in [
            "m.cross_signing.master",
            "m.cross_signing.self_signing",
            "m.cross_signing.user_signing",
        ] {
            let stored = data(name.into()).await.map_err(|e| {
                MatrixError::Crypto(format!("{name} is not in secret storage ({e})"))
            })?;
            let encrypted: AesHmacSha2EncryptedData = serde_json::from_value(
                stored
                    .pointer(&format!("/encrypted/{}", json_pointer(key.key_id())))
                    .cloned()
                    .ok_or_else(|| {
                        MatrixError::Crypto(format!("{name} is not stored under the default key"))
                    })?,
            )
            .map_err(|e| MatrixError::Decode(format!("{name}: {e}")))?;
            let plain = key
                .decrypt(&encrypted, &SecretName::from(name))
                .map_err(|_| MatrixError::Crypto(format!("{name} does not decrypt")))?;
            let seed = String::from_utf8(plain)
                .map_err(|_| MatrixError::Crypto(format!("{name} is not text")))?;
            seeds.push(zeroize::Zeroizing::new(seed));
        }
        // The public identity first, so the private keys can be checked
        // against it.
        self.machine
            .update_tracked_users([user.as_ref()])
            .await
            .map_err(|e| crypto_err(&e))?;
        self.flush().await?;
        let export = matrix_sdk_crypto::store::types::CrossSigningKeyExport {
            master_key: Some(seeds[0].to_string()),
            self_signing_key: Some(seeds[1].to_string()),
            user_signing_key: Some(seeds[2].to_string()),
        };
        let status = self
            .machine
            .import_cross_signing_keys(export)
            .await
            .map_err(|e| {
                MatrixError::Crypto(format!(
                    "the stored keys do not match the account's identity: {e}"
                ))
            })?;
        if !(status.has_master && status.has_self_signing) {
            return Err(MatrixError::Crypto(
                "secret storage did not hold a usable identity".into(),
            ));
        }
        // Sign this device with the imported self-signing key.
        let _pump = self.pump.lock().await;
        let device = self
            .machine
            .get_device(self.machine.user_id(), self.machine.device_id(), None)
            .await
            .map_err(|e| crypto_err(&e))?
            .ok_or_else(|| MatrixError::Crypto("this device is not known yet".into()))?;
        let request = device.verify().await.map_err(|e| crypto_err(&e))?;
        let signatures = serde_json::to_value(&request.signed_keys)
            .map_err(|e| MatrixError::Decode(e.to_string()))?;
        let raw = self
            .post_raw("/_matrix/client/v3/keys/signatures/upload", &signatures)
            .await?;
        let parsed = parse::<ruma::api::client::keys::upload_signatures::v3::Response>(raw)?;
        self.machine
            .mark_request_as_sent(&TransactionId::new(), &parsed)
            .await
            .map_err(|e| crypto_err(&e))?;
        Ok(CrossSigning::Imported)
    }

    /// A GET with the access token, as JSON.
    async fn get(&self, path: &str) -> Result<serde_json::Value, MatrixError> {
        let request = self
            .http
            .get(format!("{}{}", self.base, path))
            .bearer_auth(self.token.expose());
        let (status, bytes) = crate::send_patiently(
            || request.try_clone().expect("a GET can be cloned"),
            crate::RATE_LIMIT_PATIENCE,
            self.timeout,
        )
        .await?;
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&String::from_utf8_lossy(&bytes), 300),
            });
        }
        serde_json::from_slice(&bytes).map_err(|e| MatrixError::Decode(e.to_string()))
    }

    /// Feed the E2EE parts of a `/sync` response to the machine (to-device
    /// messages, device-list changes, one-time-key counts), then send whatever
    /// it asks for.
    pub async fn receive_sync(&self, sync: &serde_json::Value) -> Result<(), MatrixError> {
        if self.track_senders(sync).await? {
            self.flush().await?;
        }
        self.feed_sync(sync).await?;
        self.flush().await
    }

    /// [`Self::receive_sync`] for the receiving loop, which serves every
    /// room and so never waits for the homeserver without a limit here:
    /// what the machine asks for is sent on a task of its own. Only the
    /// devices behind new keys (of people who just sent some, or whose
    /// devices changed) are waited for, before and after the keys are
    /// read as in [`Self::receive_sync`], and for [`SENDER_DEVICES_WAIT`]
    /// at most each time; a send that holds the pump meanwhile (it is
    /// sharing a room key, or the homeserver is slow to answer it) costs
    /// such a batch that long and no other batch anything.
    pub async fn receive_sync_beside(
        self: &std::sync::Arc<Self>,
        sync: &serde_json::Value,
    ) -> Result<(), MatrixError> {
        // Whatever goes wrong before the keys are read, they are read: the
        // homeserver hands each to-device message over once.
        let senders = match self.track_senders(sync).await {
            Ok(any) => any,
            Err(e) => {
                eprintln!("e2ee: the senders of new keys: {e}");
                false
            }
        };
        // Waited for once per batch: when the first wait ran out (a send
        // holds the pump, the homeserver is slow) a second one would too.
        let mut first = Flushed::Done;
        if senders {
            first = self.flush_within(SENDER_DEVICES_WAIT).await;
        }
        self.feed_sync(sync).await?;
        // New keys, or devices that changed: what the machine now asks the
        // homeserver (the devices behind those keys) decides whether the
        // messages of this very batch may be read, so it is waited for, a
        // little. Anything else is sent beside.
        if !(senders || has_device_changes(sync)) {
            self.flush_beside();
            return Ok(());
        }
        if first == Flushed::Late || self.flush_within(SENDER_DEVICES_WAIT).await != Flushed::Done {
            // Not fetched (yet): the receiving loop goes on, and what this
            // batch's keys open is not refused as coming from an unknown
            // device before the devices are here (see
            // `devices_outstanding`). The fetch goes on, or is tried
            // again, beside.
            self.devices_wanted();
            self.flush_beside();
        }
        Ok(())
    }

    /// The devices behind the keys just read are not fetched yet: they are
    /// once a flush that begins from now on is done (one that began before
    /// may have asked the machine before it knew of them).
    fn devices_wanted(&self) {
        use std::sync::atomic::Ordering;
        let due = self.flushes_begun.load(Ordering::SeqCst) + 1;
        self.devices_due.fetch_max(due, Ordering::SeqCst);
    }

    /// Whether devices behind keys already read are still being fetched (a
    /// wait for them ran out, or the homeserver failed the query). Until
    /// they are here, a message that looks like it comes from an unverified
    /// session may only be one whose session is not known yet: it is kept
    /// and judged again, not refused (see [`PendingDecryptions::retry`]).
    pub fn devices_outstanding(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.flushes_done.load(Ordering::SeqCst) < self.devices_due.load(Ordering::SeqCst)
    }

    /// Send what the machine has queued on a task of its own and wait for
    /// it `limit` at most. Not done by then (the homeserver is slow, or a
    /// send holds the pump): it goes on beside.
    async fn flush_within(self: &std::sync::Arc<Self>, limit: std::time::Duration) -> Flushed {
        let crypto = self.clone();
        let flushed = tokio::spawn(async move { crypto.flush().await });
        match tokio::time::timeout(limit, flushed).await {
            Ok(Ok(Ok(()))) => Flushed::Done,
            Ok(Ok(Err(e))) => {
                eprintln!("e2ee: the devices behind new keys: {e}");
                Flushed::Failed
            }
            Ok(Err(e)) => {
                eprintln!("e2ee: the devices behind new keys: {e}");
                Flushed::Failed
            }
            Err(_) => {
                eprintln!(
                    "e2ee: the devices behind new keys were not fetched within {}s; reading on, \
                     and judging their messages once they are",
                    limit.as_secs()
                );
                Flushed::Late
            }
        }
    }

    /// Send what the machine has queued on a task of its own, one such
    /// task at a time. A round that finds one still running leaves it to
    /// the next round (the receiving loop comes by several times a second).
    fn flush_beside(self: &std::sync::Arc<Self>) {
        use std::sync::atomic::Ordering;
        if self.flushing.swap(true, Ordering::SeqCst) {
            return;
        }
        let crypto = self.clone();
        tokio::spawn(async move {
            if let Err(e) = crypto.flush().await {
                eprintln!("e2ee: {e}");
                tokio::time::sleep(FLUSH_RETRY_AFTER).await;
            }
            crypto.flushing.store(false, Ordering::SeqCst);
        });
    }

    /// Track the users who sent the to-device messages of `sync`; whether
    /// there were any (their devices are then worth fetching before the
    /// messages are read).
    async fn track_senders(&self, sync: &serde_json::Value) -> Result<bool, MatrixError> {
        // Know who sent each to-device message before processing it: a room
        // key from a device the machine has never queried is recorded as
        // "unknown device", and under the cross-signed policy every message in
        // that session would then be refused. Track the senders and fetch
        // their devices (with cross-signing signatures) first.
        let senders: Vec<OwnedUserId> = sync
            .pointer("/to_device/events")
            .and_then(|v| v.as_array())
            .map(|events| {
                events
                    .iter()
                    .filter_map(|e| e.get("sender").and_then(|s| s.as_str()))
                    .filter_map(|s| UserId::parse(s).ok())
                    .filter(|u| u.as_str() != self.machine.user_id().as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        if senders.is_empty() {
            return Ok(false);
        }
        let refs: Vec<&UserId> = senders.iter().map(AsRef::as_ref).collect();
        self.machine
            .update_tracked_users(refs)
            .await
            .map_err(|e| MatrixError::Crypto(e.to_string()))?;
        Ok(true)
    }

    /// Hand the E2EE parts of `sync` to the machine. Nothing is sent.
    async fn feed_sync(&self, sync: &serde_json::Value) -> Result<(), MatrixError> {
        let to_device: Vec<Raw<AnyToDeviceEvent>> = sync
            .pointer("/to_device/events")
            .and_then(|v| v.as_array())
            .map(|events| {
                events
                    .iter()
                    .filter_map(|e| serde_json::from_value(e.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        let lists: DeviceLists = sync
            .get("device_lists")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let counts: BTreeMap<OneTimeKeyAlgorithm, UInt> = sync
            .get("device_one_time_keys_count")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let fallback: Option<Vec<OneTimeKeyAlgorithm>> = sync
            .get("device_unused_fallback_key_types")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let changes = EncryptionSyncChanges {
            to_device_events: to_device,
            changed_devices: &lists,
            one_time_keys_counts: &counts,
            unused_fallback_keys: fallback.as_deref(),
            next_batch_token: sync
                .get("next_batch")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        };
        self.machine
            .receive_sync_changes(changes, &self.trust.decryption())
            .await
            .map_err(|e| MatrixError::Crypto(format!("process sync: {e}")))?;
        Ok(())
    }

    /// Decrypt one `m.room.encrypted` timeline event.
    pub async fn decrypt(&self, room: &str, event: &serde_json::Value) -> Decryption {
        let Ok(room_id) = RoomId::parse(room) else {
            return Decryption::Failed("bad room id".into());
        };
        let raw: Raw<EncryptedEvent> = match serde_json::from_value(event.clone()) {
            Ok(raw) => raw,
            Err(e) => return Decryption::Failed(format!("not an encrypted event: {e}")),
        };
        match self
            .machine
            .decrypt_room_event(&raw, &room_id, &self.trust.decryption())
            .await
        {
            Ok(decrypted) => {
                match serde_json::from_str::<serde_json::Value>(decrypted.event.json().get()) {
                    Ok(plain) => Decryption::Plain(merge_decrypted(event, &plain)),
                    Err(e) => Decryption::Failed(format!("decrypted event is not JSON: {e}")),
                }
            }
            Err(e) => classify(&e),
        }
    }

    /// Encrypt `content` of `event_type` for `room`, sharing the room key with
    /// the devices of `members` the trust policy allows. Returns the
    /// `m.room.encrypted` content to send.
    pub async fn encrypt(
        &self,
        room: &str,
        members: &[String],
        event_type: &str,
        content: &serde_json::Value,
    ) -> Result<serde_json::Value, MatrixError> {
        let room_id = RoomId::parse(room).map_err(|e| MatrixError::Decode(e.to_string()))?;
        let users: Vec<OwnedUserId> = members
            .iter()
            .filter_map(|m| UserId::parse(m.as_str()).ok())
            .collect();
        // A plain Vec rather than a mapping closure: closures here make the
        // future not general enough to be Send under async-trait.
        let user_refs: Vec<&UserId> = users.iter().map(AsRef::as_ref).collect();
        let _pump = self.pump.lock().await;
        let crypto_err = |e: &dyn std::fmt::Display| MatrixError::Crypto(e.to_string());

        self.machine
            .update_tracked_users(user_refs.clone())
            .await
            .map_err(|e| crypto_err(&e))?;
        self.flush_locked().await?;
        if let Some((txn, claim)) = self
            .machine
            .get_missing_sessions(user_refs.clone().into_iter())
            .await
            .map_err(|e| crypto_err(&e))?
        {
            let body = serde_json::json!({
                "one_time_keys": claim.one_time_keys,
                "timeout": claim.timeout.map(|t| t.as_millis() as u64).unwrap_or(10_000),
            });
            let response = self
                .post_raw("/_matrix/client/v3/keys/claim", &body)
                .await?;
            let parsed = parse::<ruma::api::client::keys::claim_keys::v3::Response>(response)?;
            self.machine
                .mark_request_as_sent(&txn, &parsed)
                .await
                .map_err(|e| crypto_err(&e))?;
        }
        let settings = EncryptionSettings {
            sharing_strategy: self.trust.sharing(),
            ..Default::default()
        };
        for request in self
            .machine
            .share_room_key(&room_id, user_refs.clone().into_iter(), settings)
            .await
            .map_err(|e| crypto_err(&e))?
        {
            let parsed = self.send_to_device(&request).await?;
            self.machine
                .mark_request_as_sent(&request.txn_id, &parsed)
                .await
                .map_err(|e| crypto_err(&e))?;
        }
        let raw = serde_json::value::to_raw_value(content)
            .map_err(|e| MatrixError::Decode(e.to_string()))?;
        let result = self
            .machine
            .encrypt_room_event_raw(
                &room_id,
                event_type,
                &Raw::<AnyMessageLikeEventContent>::from_json(raw),
            )
            .await
            .map_err(|e| crypto_err(&e))?;
        serde_json::from_str(result.content.json().get())
            .map_err(|e| MatrixError::Decode(e.to_string()))
    }

    /// Send every request the machine has queued.
    pub async fn flush(&self) -> Result<(), MatrixError> {
        use std::sync::atomic::Ordering;
        let _pump = self.pump.lock().await;
        let begun = self.flushes_begun.fetch_add(1, Ordering::SeqCst) + 1;
        self.flush_locked().await?;
        self.flushes_done.fetch_max(begun, Ordering::SeqCst);
        Ok(())
    }

    async fn flush_locked(&self) -> Result<(), MatrixError> {
        // Responses can queue follow-ups (a key upload reveals the count is
        // still low; a query reveals new devices). Bounded so a misbehaving
        // server cannot spin us.
        for _ in 0..8 {
            let requests = self
                .machine
                .outgoing_requests()
                .await
                .map_err(|e| MatrixError::Crypto(e.to_string()))?;
            if requests.is_empty() {
                return Ok(());
            }
            for request in requests {
                self.send_request(request.request_id(), request.request())
                    .await?;
            }
        }
        Ok(())
    }

    async fn send_request(
        &self,
        id: &TransactionId,
        request: &AnyOutgoingRequest,
    ) -> Result<(), MatrixError> {
        use ruma::api::client::keys;
        let mark = |e: matrix_sdk_crypto::OlmError| MatrixError::Crypto(e.to_string());
        match request {
            AnyOutgoingRequest::KeysUpload(r) => {
                let mut body = serde_json::json!({
                    "one_time_keys": r.one_time_keys,
                    "fallback_keys": r.fallback_keys,
                });
                if let Some(device_keys) = &r.device_keys {
                    body["device_keys"] = serde_json::to_value(device_keys)
                        .map_err(|e| MatrixError::Decode(e.to_string()))?;
                }
                let raw = self
                    .post_raw("/_matrix/client/v3/keys/upload", &body)
                    .await?;
                let parsed = parse::<keys::upload_keys::v3::Response>(raw)?;
                self.machine
                    .mark_request_as_sent(id, &parsed)
                    .await
                    .map_err(mark)
            }
            AnyOutgoingRequest::KeysQuery(r) => {
                let body = serde_json::json!({
                    "device_keys": r.device_keys,
                    "timeout": r.timeout.map(|t| t.as_millis() as u64).unwrap_or(10_000),
                });
                let raw = self
                    .post_raw("/_matrix/client/v3/keys/query", &body)
                    .await?;
                let parsed = parse::<keys::get_keys::v3::Response>(raw)?;
                self.machine
                    .mark_request_as_sent(id, &parsed)
                    .await
                    .map_err(mark)
            }
            AnyOutgoingRequest::KeysClaim(r) => {
                let body = serde_json::json!({
                    "one_time_keys": r.one_time_keys,
                    "timeout": r.timeout.map(|t| t.as_millis() as u64).unwrap_or(10_000),
                });
                let raw = self
                    .post_raw("/_matrix/client/v3/keys/claim", &body)
                    .await?;
                let parsed = parse::<keys::claim_keys::v3::Response>(raw)?;
                self.machine
                    .mark_request_as_sent(id, &parsed)
                    .await
                    .map_err(mark)
            }
            AnyOutgoingRequest::ToDeviceRequest(r) => {
                let parsed = self.send_to_device(r).await?;
                self.machine
                    .mark_request_as_sent(id, &parsed)
                    .await
                    .map_err(mark)
            }
            AnyOutgoingRequest::SignatureUpload(r) => {
                let body = serde_json::to_value(&r.signed_keys)
                    .map_err(|e| MatrixError::Decode(e.to_string()))?;
                let raw = self
                    .post_raw("/_matrix/client/v3/keys/signatures/upload", &body)
                    .await?;
                let parsed = parse::<keys::upload_signatures::v3::Response>(raw)?;
                self.machine
                    .mark_request_as_sent(id, &parsed)
                    .await
                    .map_err(mark)
            }
            AnyOutgoingRequest::RoomMessage(r) => {
                // Only produced by in-room verification, which Oscar does not
                // start; send it faithfully so the queue drains.
                let event_type = ruma::events::MessageLikeEventContent::event_type(&*r.content);
                let body = serde_json::to_value(&r.content)
                    .map_err(|e| MatrixError::Decode(e.to_string()))?;
                let path = format!(
                    "/_matrix/client/v3/rooms/{}/send/{}/{}",
                    encode_segment(r.room_id.as_str()),
                    encode_segment(&event_type.to_string()),
                    encode_segment(r.txn_id.as_str())
                );
                let raw = self.put_raw(&path, &body).await?;
                let parsed =
                    parse::<ruma::api::client::message::send_message_event::v3::Response>(raw)?;
                self.machine
                    .mark_request_as_sent(id, &parsed)
                    .await
                    .map_err(mark)
            }
        }
    }

    async fn send_to_device(
        &self,
        r: &ToDeviceRequest,
    ) -> Result<ruma::api::client::to_device::send_event_to_device::v3::Response, MatrixError> {
        let path = format!(
            "/_matrix/client/v3/sendToDevice/{}/{}",
            encode_segment(&r.event_type.to_string()),
            encode_segment(r.txn_id.as_str())
        );
        let raw = self
            .put_raw(&path, &serde_json::json!({"messages": r.messages}))
            .await?;
        parse(raw)
    }

    async fn post(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, MatrixError> {
        let raw = self.post_raw(path, body).await?;
        serde_json::from_slice(&raw).map_err(|e| MatrixError::Decode(e.to_string()))
    }

    async fn post_raw(&self, path: &str, body: &serde_json::Value) -> Result<Vec<u8>, MatrixError> {
        self.call(self.http.post(format!("{}{}", self.base, path)), body)
            .await
    }

    async fn put_raw(&self, path: &str, body: &serde_json::Value) -> Result<Vec<u8>, MatrixError> {
        self.call(self.http.put(format!("{}{}", self.base, path)), body)
            .await
    }

    async fn call(
        &self,
        request: reqwest::RequestBuilder,
        body: &serde_json::Value,
    ) -> Result<Vec<u8>, MatrixError> {
        let request = request.bearer_auth(self.token.expose()).json(body);
        let (status, bytes) = crate::send_patiently(
            || request.try_clone().expect("a JSON request can be cloned"),
            crate::RATE_LIMIT_PATIENCE,
            self.timeout,
        )
        .await?;
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&String::from_utf8_lossy(&bytes), 300),
            });
        }
        Ok(bytes.to_vec())
    }
}

/// Whether `sync` says that someone's devices changed (or that someone
/// left with theirs).
fn has_device_changes(sync: &serde_json::Value) -> bool {
    ["/device_lists/changed", "/device_lists/left"]
        .iter()
        .filter_map(|path| sync.pointer(path).and_then(|v| v.as_array()))
        .any(|users| !users.is_empty())
}

/// Parse a successful response body into a ruma response type.
fn parse<R: IncomingResponse>(body: Vec<u8>) -> Result<R, MatrixError> {
    let response = http::Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .body(body.as_slice())
        .map_err(|e| MatrixError::Decode(e.to_string()))?;
    R::try_from_http_response(response).map_err(|e| MatrixError::Decode(e.to_string()))
}

/// The decrypted `type`/`content` on the server's envelope. The envelope's
/// `event_id`, `sender` and timestamps are kept; a cleartext relation (used
/// for reactions and threads) is carried over when the payload has none.
pub fn merge_decrypted(
    envelope: &serde_json::Value,
    plain: &serde_json::Value,
) -> serde_json::Value {
    let mut event = envelope.clone();
    event["type"] = plain
        .get("type")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut content = plain
        .get("content")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if content.get("m.relates_to").is_none()
        && let Some(relation) = envelope.pointer("/content/m.relates_to")
        && let Some(obj) = content.as_object_mut()
    {
        obj.insert("m.relates_to".into(), relation.clone());
    }
    event["content"] = content;
    event
}

fn classify(e: &matrix_sdk_crypto::MegolmError) -> Decryption {
    use matrix_sdk_crypto::MegolmError;
    let text = e.to_string();
    match e {
        MegolmError::MissingRoomKey(_) => Decryption::MissingKey(text),
        MegolmError::SenderIdentityNotTrusted(_) => Decryption::Untrusted(text),
        _ => Decryption::Failed(text),
    }
}

fn json_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn create_private_dir(path: &Path) -> Result<(), MatrixError> {
    std::fs::create_dir_all(path)
        .map_err(|e| MatrixError::Crypto(format!("create {}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| MatrixError::Crypto(format!("chmod {}: {e}", path.display())))?;
    }
    Ok(())
}

/// An encrypted timeline event that did not decrypt.
#[derive(Debug, Clone)]
pub struct Undecrypted {
    pub room: String,
    pub event: serde_json::Value,
    pub event_id: String,
    pub sender: String,
    pub outcome: Decryption,
}

/// What `decrypt_sync` did to one sync response.
#[derive(Debug, Default)]
pub struct SyncDecryption {
    /// Event ids decrypted in place.
    pub decrypted: std::collections::BTreeSet<String>,
    /// Room key not here yet: retry after later syncs.
    pub missing: Vec<Undecrypted>,
    /// Untrusted sender device or broken ciphertext: never retried.
    pub refused: Vec<Undecrypted>,
}

impl Crypto {
    /// Decrypt every `m.room.encrypted` event in the joined rooms of a sync
    /// response, replacing each with its plaintext form in place. Events that
    /// do not decrypt stay encrypted (so `parse_sync` ignores them) and are
    /// reported.
    pub async fn decrypt_sync(&self, sync: &mut serde_json::Value) -> SyncDecryption {
        let mut report = SyncDecryption::default();
        let Some(rooms) = sync
            .pointer_mut("/rooms/join")
            .and_then(|v| v.as_object_mut())
        else {
            return report;
        };
        for (room_id, room) in rooms.iter_mut() {
            let Some(events) = room
                .pointer_mut("/timeline/events")
                .and_then(|v| v.as_array_mut())
            else {
                continue;
            };
            for event in events.iter_mut() {
                if event.get("type").and_then(|t| t.as_str()) != Some("m.room.encrypted") {
                    continue;
                }
                let field = |name: &str| {
                    event
                        .get(name)
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string()
                };
                let (event_id, sender) = (field("event_id"), field("sender"));
                match self.decrypt(room_id, event).await {
                    Decryption::Plain(plain) => {
                        *event = plain;
                        report.decrypted.insert(event_id);
                    }
                    outcome => {
                        let undecrypted = Undecrypted {
                            room: room_id.clone(),
                            event: event.clone(),
                            event_id,
                            sender,
                            outcome: outcome.clone(),
                        };
                        if matches!(outcome, Decryption::MissingKey(_)) {
                            report.missing.push(undecrypted);
                        } else {
                            report.refused.push(undecrypted);
                        }
                    }
                }
            }
        }
        report
    }
}

/// Events waiting for their room key. The key often arrives a sync or two
/// after the message; after `ttl` the event is given up on and reported.
pub struct PendingDecryptions {
    items: Vec<(Undecrypted, std::time::Instant)>,
    ttl: std::time::Duration,
}

impl PendingDecryptions {
    pub fn new(ttl: std::time::Duration) -> Self {
        Self {
            items: Vec::new(),
            ttl,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn add(&mut self, event: Undecrypted) {
        if !self.items.iter().any(|(e, _)| e.event_id == event.event_id) {
            self.items.push((event, std::time::Instant::now()));
        }
    }

    /// Try every waiting event again. Returns the ones that decrypted, as
    /// `(room, plaintext event)`, and the ones that ran out of time or turned
    /// out to be refused.
    ///
    /// An event whose session looks unverified waits too, for as long as
    /// the devices behind new keys are still being fetched
    /// ([`Crypto::devices_outstanding`]): its session may only be unknown
    /// so far. With the devices here it is read, or refused for good.
    pub async fn retry(
        &mut self,
        crypto: &Crypto,
    ) -> (Vec<(String, serde_json::Value)>, Vec<Undecrypted>) {
        let mut decrypted = Vec::new();
        let mut gave_up = Vec::new();
        let mut keep = Vec::new();
        // Asked before decrypting: devices that arrive in between only
        // cost one more round.
        let fetching = crypto.devices_outstanding();
        for (mut item, since) in std::mem::take(&mut self.items) {
            match crypto.decrypt(&item.room, &item.event).await {
                Decryption::Plain(plain) => decrypted.push((item.room, plain)),
                Decryption::MissingKey(reason) if since.elapsed() < self.ttl => {
                    item.outcome = Decryption::MissingKey(reason);
                    keep.push((item, since));
                }
                Decryption::Untrusted(reason) if fetching && since.elapsed() < self.ttl => {
                    item.outcome = Decryption::Untrusted(reason);
                    keep.push((item, since));
                }
                outcome => {
                    item.outcome = outcome;
                    gave_up.push(item);
                }
            }
        }
        self.items = keep;
        (decrypted, gave_up)
    }
}

/// A minimal sync response carrying `events` in their rooms' timelines, so
/// late-decrypted events go through `parse_sync` like any other.
pub fn timeline_sync(events: &[(String, serde_json::Value)]) -> serde_json::Value {
    let mut join = serde_json::Map::new();
    for (room, event) in events {
        let entry = join
            .entry(room.clone())
            .or_insert_with(|| serde_json::json!({"timeline": {"events": []}}));
        if let Some(list) = entry
            .pointer_mut("/timeline/events")
            .and_then(|v| v.as_array_mut())
        {
            list.push(event.clone());
        }
    }
    serde_json::json!({"rooms": {"join": join}})
}

/// The notice for an event Oscar could not read, or `None` when a retry is
/// still worthwhile. Never includes the ciphertext or key details.
pub fn undecryptable_notice(outcome: &Decryption) -> Option<&'static str> {
    match outcome {
        Decryption::Plain(_) => None,
        Decryption::MissingKey(_) => Some(
            "🔒 I couldn't decrypt your last message: my session never received its key. \
             Please send it again; if this keeps happening, check that your client shares \
             room keys with Oscar's session.",
        ),
        Decryption::Untrusted(_) => Some(
            "🔒 I can't read messages from this session of yours: it is not verified \
             (cross-signed) by your account. Verify it from another of your sessions, or ask \
             the operator to set MATRIX_E2EE_TRUST=any.",
        ),
        Decryption::Failed(_) => Some(
            "🔒 I couldn't decrypt your last message (the encrypted data was not valid for \
             my session). Please send it again.",
        ),
    }
}
