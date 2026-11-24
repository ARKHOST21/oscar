//! `MATRIX_RECOVERY_KEY`: an account whose cross-signing identity another
//! client made (a phone) keeps it; Oscar's device imports the keys from
//! secret storage with the recovery key and is signed by them.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use matrix_sdk_crypto::secret_storage::SecretStorageKey;
use oscar_core::Secret;
use oscar_matrix::crypto::{CrossSigning, Crypto, Trust};
use ruma::events::secret::request::SecretName;
use serde_json::json;

const OSCAR: &str = "@oscar:test";

/// A crypto store root not made yet (Oscar makes it), in a folder of its own.
fn store_root() -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new("recovery", "store")
}

#[tokio::test]
async fn a_recovery_key_imports_the_identity_another_client_made() {
    let hs = FakeHomeserver::start();

    // The phone makes the account's identity and keeps its private keys in
    // secret storage, as clients do.
    let phone_store = store_root();
    let phone_token = hs.login(OSCAR, "PHONE");
    let phone = Crypto::open(
        &hs.url,
        &phone_token,
        OSCAR,
        "PHONE",
        &phone_store,
        Trust::Any,
    )
    .await
    .unwrap();
    assert_eq!(
        phone.ensure_cross_signing().await.unwrap(),
        CrossSigning::Bootstrapped
    );
    let store = phone.store_path().to_path_buf();
    drop(phone);
    let user = ruma::UserId::parse(OSCAR).unwrap();
    let device: ruma::OwnedDeviceId = "PHONE".into();
    let sqlite = matrix_sdk_sqlite::SqliteCryptoStore::open(&store, None)
        .await
        .unwrap();
    let machine = matrix_sdk_crypto::OlmMachineBuilder::new(&user, &device)
        .with_crypto_store(sqlite)
        .build()
        .await
        .unwrap();
    let export = machine.export_cross_signing_keys().await.unwrap().unwrap();
    let key = SecretStorageKey::new();
    let id = key.key_id().to_string();
    fake_homeserver::put_account_data(
        &hs,
        OSCAR,
        "m.secret_storage.default_key",
        json!({"key": id}),
    );
    fake_homeserver::put_account_data(
        &hs,
        OSCAR,
        &format!("m.secret_storage.key.{id}"),
        serde_json::to_value(key.event_content()).unwrap(),
    );
    for (name, seed) in [
        ("m.cross_signing.master", export.master_key.clone()),
        (
            "m.cross_signing.self_signing",
            export.self_signing_key.clone(),
        ),
        (
            "m.cross_signing.user_signing",
            export.user_signing_key.clone(),
        ),
    ] {
        let encrypted = key.encrypt(seed.unwrap().into_bytes(), &SecretName::from(name));
        fake_homeserver::put_account_data(
            &hs,
            OSCAR,
            name,
            json!({"encrypted": {id.clone(): encrypted}}),
        );
    }

    // Oscar's own device finds an identity it does not hold.
    let oscar_store = store_root();
    let oscar_token = hs.login(OSCAR, "OSCARDEV");
    let oscar = Crypto::open(
        &hs.url,
        &oscar_token,
        OSCAR,
        "OSCARDEV",
        &oscar_store,
        Trust::Any,
    )
    .await
    .unwrap();
    assert_eq!(
        oscar.ensure_cross_signing().await.unwrap(),
        CrossSigning::ForeignIdentity
    );
    // A wrong key opens nothing and changes nothing.
    let wrong = Secret::new(SecretStorageKey::new().to_base58());
    let err = oscar.import_cross_signing(&wrong).await.unwrap_err();
    assert!(err.to_string().contains("does not open"), "{err}");
    assert!(!err.to_string().contains(&key.to_base58()));
    // The right one imports the identity and signs this device with it.
    assert_eq!(
        oscar
            .import_cross_signing(&Secret::new(key.to_base58()))
            .await
            .unwrap(),
        CrossSigning::Imported
    );
    let self_signing = fake_homeserver::self_signing_key_id(&hs, OSCAR).unwrap();
    assert!(
        fake_homeserver::device_signers(&hs, OSCAR, "OSCARDEV").contains(&self_signing),
        "{:?}",
        fake_homeserver::device_signers(&hs, OSCAR, "OSCARDEV")
    );
    assert_eq!(
        oscar.ensure_cross_signing().await.unwrap(),
        CrossSigning::AlreadySet,
        "the identity is held now; nothing is reset"
    );
}

#[tokio::test]
async fn without_secret_storage_the_import_says_so() {
    let oscar_store = store_root();
    let hs = FakeHomeserver::start();
    let token = hs.login(OSCAR, "OSCARDEV");
    let oscar = Crypto::open(&hs.url, &token, OSCAR, "OSCARDEV", &oscar_store, Trust::Any)
        .await
        .unwrap();
    let err = oscar
        .import_cross_signing(&Secret::new("EsT0 fake recovery key"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no secret storage"), "{err}");
}
