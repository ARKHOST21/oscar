//! What the vault holds: logins, payment cards and addresses (see
//! [`crate::wallet`]). Handles are unique across all three.

use crate::error::VaultError;
use crate::origin::{Binding, Origin};
use crate::totp::{Algorithm, Totp, base32_decode};
use crate::wallet::{Address, AddressFields, Card, NewAddress, NewCard};
use oscar_core::Secret;
use serde::{Deserialize, Serialize};
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

/// An external password manager a login's secret can come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BackendKind {
    OnePassword,
    Bitwarden,
    /// Bitwarden Secrets Manager (`bws`): secrets by id, no login list.
    BitwardenSecrets,
    Command,
}

impl BackendKind {
    /// Short id, used in handles (`op:…`, `bw:…`) and in `--from`.
    pub fn id(self) -> &'static str {
        match self {
            Self::OnePassword => "op",
            Self::Bitwarden => "bw",
            Self::BitwardenSecrets => "bws",
            Self::Command => "command",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Self::OnePassword => "1Password",
            Self::Bitwarden => "Bitwarden",
            Self::BitwardenSecrets => "Bitwarden Secrets Manager",
            Self::Command => "command",
        }
    }
}

/// Where a linked login's password lives: an `op://vault/item/field`
/// reference, a Bitwarden item id or name, a Bitwarden Secrets Manager
/// secret id, or an argument for the configured secret command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRef {
    pub backend: BackendKind,
    pub reference: String,
}

impl SecretRef {
    /// `op://Private/GitHub/password`, `bw:<item id or name>`,
    /// `bws:<secret id>` (or `bws://<secret id>`), or `cmd:<argument>`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (backend, reference) = if text.starts_with("op://") {
            (BackendKind::OnePassword, text)
        } else if let Some(rest) = text
            .strip_prefix("bws://")
            .or_else(|| text.strip_prefix("bws:"))
        {
            if !crate::reference::valid_secret_id(rest.trim()) {
                return Err(
                    "a Bitwarden Secrets Manager secret is named by its id: bws:<secret id>".into(),
                );
            }
            (BackendKind::BitwardenSecrets, rest)
        } else if let Some(rest) = text.strip_prefix("bw:") {
            (BackendKind::Bitwarden, rest)
        } else if let Some(rest) = text
            .strip_prefix("cmd:")
            .or_else(|| text.strip_prefix("command:"))
        {
            (BackendKind::Command, rest)
        } else {
            return Err(format!(
                "'{text}' is not a secret reference; use op://vault/item/field, bw:<item>, \
                 bws:<secret id> or cmd:<argument>"
            ));
        };
        let reference = reference.trim();
        if reference.is_empty() || reference.chars().any(char::is_control) {
            return Err("the secret reference is empty or has control characters".into());
        }
        Ok(Self {
            backend,
            reference: reference.to_string(),
        })
    }

    pub fn describe(&self) -> String {
        match self.backend {
            BackendKind::OnePassword => self.reference.clone(),
            BackendKind::Bitwarden => format!("bw:{}", self.reference),
            BackendKind::BitwardenSecrets => format!("bws:{}", self.reference),
            BackendKind::Command => format!("cmd:{}", self.reference),
        }
    }
}

/// One saved login. `Debug` shows metadata only.
pub struct Login {
    pub handle: String,
    pub binding: Binding,
    /// Empty when the site signs in with the password alone.
    pub username: String,
    /// Empty for a linked login (see `linked`).
    pub password: Secret,
    pub totp: Option<Totp>,
    /// Never shown to the model.
    pub notes: Option<Secret>,
    /// The password lives in an external manager.
    pub linked: Option<SecretRef>,
    /// RFC 3339.
    pub created: String,
    pub updated: String,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("handle", &self.handle)
            .field("origin", &self.binding.describe())
            .field("username", &self.username)
            .field("password", &"***")
            .field("totp", &self.totp.is_some())
            .field("notes", &self.notes.is_some())
            .field("linked", &self.linked)
            .finish()
    }
}

/// What a new login is made of.
pub struct NewLogin {
    pub binding: Binding,
    pub username: String,
    pub password: Secret,
    pub totp: Option<Totp>,
    pub notes: Option<Secret>,
    pub linked: Option<SecretRef>,
    /// Chosen by the user; generated from the host otherwise.
    pub handle: Option<String>,
}

impl fmt::Debug for NewLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewLogin")
            .field("origin", &self.binding.describe())
            .field("username", &self.username)
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

/// Handles name logins to the model and on the command line. `op:` and
/// `bw:` belong to items listed from a password manager.
pub fn check_handle(handle: &str) -> Result<(), String> {
    let ok_first = handle
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    let ok_rest = handle
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-'));
    if handle.is_empty() || handle.len() > 64 || !ok_first || !ok_rest {
        return Err(format!(
            "'{handle}' is not a valid handle: 1-64 characters, letters, digits and . _ @ + -, \
             starting with a letter or digit"
        ));
    }
    Ok(())
}

/// The everyday handle for a site: its host, plus the port when it is not
/// the default (`github.com`, `localhost-3000`).
fn base_handle(origin: &Origin) -> String {
    let mut base: String = origin
        .host()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    base = base.trim_matches('-').to_string();
    let port = origin.port_text();
    if !port.is_empty() {
        base.push('-');
        base.push_str(&port);
    }
    if base.is_empty() || !base.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        base.insert_str(0, "site");
    }
    base.chars().take(56).collect()
}

/// The decrypted contents of the vault.
#[derive(Default, Debug)]
pub struct Contents {
    pub logins: Vec<Login>,
    pub cards: Vec<Card>,
    pub addresses: Vec<Address>,
}

/// Something removed from the vault, for the message.
#[derive(Debug)]
pub enum Removed {
    Login(Login),
    Card(Card),
    Address(Address),
}

impl Removed {
    /// `<handle>: <what>` for people.
    pub fn describe(&self) -> String {
        match self {
            Self::Login(l) => format!("{}: {}", l.handle, l.binding.describe()),
            Self::Card(c) => format!("{}: {} card ending {}", c.handle, c.brand(), c.last4()),
            Self::Address(a) => format!("{}: address", a.handle),
        }
    }
}

impl Contents {
    pub fn get(&self, handle: &str) -> Option<&Login> {
        self.logins.iter().find(|l| l.handle == handle)
    }

    pub fn card(&self, handle: &str) -> Option<&Card> {
        self.cards.iter().find(|c| c.handle == handle)
    }

    pub fn address(&self, handle: &str) -> Option<&Address> {
        self.addresses.iter().find(|a| a.handle == handle)
    }

    /// Whether any item (login, card, address) has this handle.
    pub fn taken(&self, handle: &str) -> bool {
        self.get(handle).is_some() || self.card(handle).is_some() || self.address(handle).is_some()
    }

    pub fn remove(&mut self, handle: &str) -> Option<Login> {
        let at = self.logins.iter().position(|l| l.handle == handle)?;
        Some(self.logins.remove(at))
    }

    /// Remove a login, card or address by handle.
    pub fn remove_any(&mut self, handle: &str) -> Option<Removed> {
        if let Some(login) = self.remove(handle) {
            return Some(Removed::Login(login));
        }
        if let Some(at) = self.cards.iter().position(|c| c.handle == handle) {
            return Some(Removed::Card(self.cards.remove(at)));
        }
        let at = self.addresses.iter().position(|a| a.handle == handle)?;
        Some(Removed::Address(self.addresses.remove(at)))
    }

    /// A handle for a new item: the chosen one (checked, free), else
    /// `base`, `base-2`, ….
    fn new_handle(&self, chosen: Option<&String>, base: &str) -> Result<String, VaultError> {
        match chosen {
            Some(h) => {
                check_handle(h).map_err(VaultError::Invalid)?;
                if self.taken(h) {
                    return Err(VaultError::Invalid(format!(
                        "the handle '{h}' is already taken"
                    )));
                }
                Ok(h.clone())
            }
            None => {
                let mut candidate = base.to_string();
                let mut n = 2;
                while self.taken(&candidate) {
                    candidate = format!("{base}-{n}");
                    n += 1;
                }
                Ok(candidate)
            }
        }
    }

    fn check_sites(bindings: &[Binding]) -> Result<(), VaultError> {
        if bindings.is_empty() {
            return Err(VaultError::Invalid(
                "name at least one site it may be filled on (--site https://shop.example)".into(),
            ));
        }
        for binding in bindings {
            binding
                .origin
                .check_saveable()
                .map_err(VaultError::Invalid)?;
        }
        Ok(())
    }

    /// Add a payment card.
    pub fn add_card(&mut self, new: NewCard) -> Result<&Card, VaultError> {
        Self::check_sites(&new.bindings)?;
        let number =
            crate::wallet::parse_number(new.number.expose()).map_err(VaultError::Invalid)?;
        if new.holder.chars().any(char::is_control)
            || new
                .label
                .as_deref()
                .is_some_and(|l| l.chars().any(char::is_control))
        {
            return Err(VaultError::Invalid(
                "the name or label has control characters".into(),
            ));
        }
        if self
            .cards
            .iter()
            .any(|c| c.number.expose() == number.expose())
        {
            return Err(VaultError::Invalid(
                "this card is already saved; remove it first".into(),
            ));
        }
        let base = format!(
            "{}-{}",
            crate::wallet::brand(number.expose())
                .to_ascii_lowercase()
                .replace(' ', "-"),
            &number.expose()[number.expose().len() - 4..]
        );
        let handle = self.new_handle(new.handle.as_ref(), &base)?;
        let now = chrono::Utc::now().to_rfc3339();
        self.cards.push(Card {
            handle,
            bindings: new.bindings,
            label: new.label,
            holder: new.holder,
            number,
            exp_month: new.exp_month,
            exp_year: new.exp_year,
            cvc: new.cvc,
            created: now.clone(),
            updated: now,
        });
        Ok(self.cards.last().expect("just pushed"))
    }

    /// Add an address.
    pub fn add_address(&mut self, new: NewAddress) -> Result<&Address, VaultError> {
        Self::check_sites(&new.bindings)?;
        new.fields.check().map_err(VaultError::Invalid)?;
        let handle = self.new_handle(new.handle.as_ref(), "address")?;
        let now = chrono::Utc::now().to_rfc3339();
        self.addresses.push(Address {
            handle,
            bindings: new.bindings,
            label: new.label,
            fields: new.fields,
            created: now.clone(),
            updated: now,
        });
        Ok(self.addresses.last().expect("just pushed"))
    }

    /// Logins that may be filled on a page at `page`.
    pub fn for_page<'a>(&'a self, page: &'a Origin) -> impl Iterator<Item = &'a Login> + 'a {
        self.logins.iter().filter(move |l| l.binding.allows(page))
    }

    /// Add a login. Refuses a taken handle and a second login with the same
    /// username on the same origin.
    pub fn add(&mut self, new: NewLogin) -> Result<&Login, VaultError> {
        new.binding
            .origin
            .check_saveable()
            .map_err(VaultError::Invalid)?;
        if new.linked.is_none() && new.password.is_empty() {
            return Err(VaultError::Invalid("the password is empty".into()));
        }
        if new.username.chars().any(char::is_control) {
            return Err(VaultError::Invalid(
                "the username has control characters".into(),
            ));
        }
        if let Some(existing) = self
            .logins
            .iter()
            .find(|l| l.binding.origin == new.binding.origin && l.username == new.username)
        {
            return Err(VaultError::Invalid(format!(
                "a login for {} on {} is already saved as '{}'; remove it first (`oscar vault \
                 remove {}`)",
                if new.username.is_empty() {
                    "(no username)"
                } else {
                    new.username.as_str()
                },
                new.binding.origin,
                existing.handle,
                existing.handle
            )));
        }
        let handle = self.new_handle(new.handle.as_ref(), &base_handle(&new.binding.origin))?;
        let now = chrono::Utc::now().to_rfc3339();
        self.logins.push(Login {
            handle,
            binding: new.binding,
            username: new.username,
            password: new.password,
            totp: new.totp,
            notes: new.notes,
            linked: new.linked,
            created: now.clone(),
            updated: now,
        });
        Ok(self.logins.last().expect("just pushed"))
    }

    pub(crate) fn to_json(&self) -> Zeroizing<Vec<u8>> {
        let stored = StoredContents {
            // Version 2 holds cards and addresses; a vault without them stays
            // at 1, readable by an older Oscar (which would drop them).
            version: if self.cards.is_empty() && self.addresses.is_empty() {
                1
            } else {
                2
            },
            logins: self.logins.iter().map(StoredLogin::from_login).collect(),
            cards: self.cards.iter().map(StoredCard::from_card).collect(),
            addresses: self
                .addresses
                .iter()
                .map(StoredAddress::from_address)
                .collect(),
        };
        Zeroizing::new(serde_json::to_vec(&stored).expect("vault contents serialize"))
    }

    pub(crate) fn from_json(bytes: &[u8]) -> Result<Self, VaultError> {
        let stored: StoredContents = serde_json::from_slice(bytes)
            .map_err(|e| VaultError::Format(format!("the decrypted vault is not valid: {e}")))?;
        if !(1..=2).contains(&stored.version) {
            return Err(VaultError::Format(format!(
                "vault contents version {} is newer than this Oscar understands",
                stored.version
            )));
        }
        let mut logins = Vec::with_capacity(stored.logins.len());
        for item in stored.logins {
            logins.push(item.into_login()?);
        }
        let mut cards = Vec::with_capacity(stored.cards.len());
        for item in stored.cards {
            cards.push(item.into_card()?);
        }
        let mut addresses = Vec::with_capacity(stored.addresses.len());
        for item in stored.addresses {
            addresses.push(item.into_address()?);
        }
        Ok(Self {
            logins,
            cards,
            addresses,
        })
    }
}

/// A string wiped on drop, for the serialised form.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct Wiped(String);

impl Drop for Wiped {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
struct StoredContents {
    version: u32,
    logins: Vec<StoredLogin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cards: Vec<StoredCard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    addresses: Vec<StoredAddress>,
}

#[derive(Serialize, Deserialize)]
struct StoredSite {
    origin: String,
    #[serde(default)]
    subdomains: bool,
}

fn store_sites(bindings: &[Binding]) -> Vec<StoredSite> {
    bindings
        .iter()
        .map(|b| StoredSite {
            origin: b.origin.as_str().to_string(),
            subdomains: b.subdomains,
        })
        .collect()
}

fn load_sites(handle: &str, sites: Vec<StoredSite>) -> Result<Vec<Binding>, VaultError> {
    sites
        .into_iter()
        .map(|s| {
            let origin = Origin::of_page(&s.origin)
                .ok_or_else(|| VaultError::Format(format!("item '{handle}': bad origin")))?;
            if s.subdomains {
                Binding::with_subdomains(origin)
                    .map_err(|e| VaultError::Format(format!("item '{handle}': {e}")))
            } else {
                Ok(Binding::exact(origin))
            }
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
struct StoredCard {
    handle: String,
    sites: Vec<StoredSite>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    holder: String,
    number: Wiped,
    exp_month: u8,
    exp_year: u16,
    #[serde(default)]
    cvc: Option<Wiped>,
    created: String,
    updated: String,
}

impl StoredCard {
    fn from_card(card: &Card) -> Self {
        Self {
            handle: card.handle.clone(),
            sites: store_sites(&card.bindings),
            label: card.label.clone(),
            holder: card.holder.clone(),
            number: Wiped(card.number.expose().to_string()),
            exp_month: card.exp_month,
            exp_year: card.exp_year,
            cvc: card.cvc.as_ref().map(|c| Wiped(c.expose().to_string())),
            created: card.created.clone(),
            updated: card.updated.clone(),
        }
    }

    fn into_card(mut self) -> Result<Card, VaultError> {
        let bindings = load_sites(&self.handle, std::mem::take(&mut self.sites))?;
        Ok(Card {
            handle: std::mem::take(&mut self.handle),
            bindings,
            label: self.label.take(),
            holder: std::mem::take(&mut self.holder),
            number: Secret::new(std::mem::take(&mut self.number.0)),
            exp_month: self.exp_month,
            exp_year: self.exp_year,
            cvc: self
                .cvc
                .take()
                .map(|mut c| Secret::new(std::mem::take(&mut c.0))),
            created: std::mem::take(&mut self.created),
            updated: std::mem::take(&mut self.updated),
        })
    }
}

#[derive(Serialize, Deserialize, Default)]
struct StoredAddress {
    handle: String,
    sites: Vec<StoredSite>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    organization: String,
    #[serde(default)]
    street1: String,
    #[serde(default)]
    street2: String,
    #[serde(default)]
    city: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    postal_code: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    phone: String,
    #[serde(default)]
    email: String,
    created: String,
    updated: String,
}

impl StoredAddress {
    fn from_address(a: &Address) -> Self {
        let f = &a.fields;
        Self {
            handle: a.handle.clone(),
            sites: store_sites(&a.bindings),
            label: a.label.clone(),
            name: f.name.clone(),
            organization: f.organization.clone(),
            street1: f.street1.clone(),
            street2: f.street2.clone(),
            city: f.city.clone(),
            region: f.region.clone(),
            postal_code: f.postal_code.clone(),
            country: f.country.clone(),
            phone: f.phone.clone(),
            email: f.email.clone(),
            created: a.created.clone(),
            updated: a.updated.clone(),
        }
    }

    fn into_address(self) -> Result<Address, VaultError> {
        let bindings = load_sites(&self.handle, self.sites)?;
        Ok(Address {
            handle: self.handle,
            bindings,
            label: self.label,
            fields: AddressFields {
                name: self.name,
                organization: self.organization,
                street1: self.street1,
                street2: self.street2,
                city: self.city,
                region: self.region,
                postal_code: self.postal_code,
                country: self.country,
                phone: self.phone,
                email: self.email,
            },
            created: self.created,
            updated: self.updated,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct StoredTotp {
    secret: Wiped,
    algorithm: String,
    digits: u32,
    period: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredRef {
    backend: String,
    reference: String,
}

#[derive(Serialize, Deserialize)]
struct StoredLogin {
    handle: String,
    origin: String,
    #[serde(default)]
    subdomains: bool,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: Wiped,
    #[serde(default)]
    totp: Option<StoredTotp>,
    #[serde(default)]
    notes: Option<Wiped>,
    #[serde(default)]
    linked: Option<StoredRef>,
    created: String,
    updated: String,
}

impl StoredLogin {
    fn from_login(login: &Login) -> Self {
        Self {
            handle: login.handle.clone(),
            origin: login.binding.origin.as_str().to_string(),
            subdomains: login.binding.subdomains,
            username: login.username.clone(),
            password: Wiped(login.password.expose().to_string()),
            totp: login.totp.as_ref().map(|t| StoredTotp {
                secret: Wiped(t.key_base32().expose().to_string()),
                algorithm: t.algorithm.name().to_string(),
                digits: t.digits,
                period: t.period,
            }),
            notes: login.notes.as_ref().map(|n| Wiped(n.expose().to_string())),
            linked: login.linked.as_ref().map(|r| StoredRef {
                backend: r.backend.id().to_string(),
                reference: r.reference.clone(),
            }),
            created: login.created.clone(),
            updated: login.updated.clone(),
        }
    }

    fn into_login(mut self) -> Result<Login, VaultError> {
        let bad = |what: String| VaultError::Format(format!("login '{}': {what}", self.handle));
        let origin = Origin::of_page(&self.origin).ok_or_else(|| bad("bad origin".into()))?;
        let binding = if self.subdomains {
            Binding::with_subdomains(origin).map_err(bad)?
        } else {
            Binding::exact(origin)
        };
        let totp = match self.totp.take() {
            None => None,
            Some(t) => {
                let algorithm = Algorithm::parse(&t.algorithm)
                    .ok_or_else(|| bad(format!("unknown algorithm {}", t.algorithm)))?;
                let key = base32_decode(&t.secret.0).map_err(bad)?;
                Some(Totp::new(key, algorithm, t.digits, t.period).map_err(bad)?)
            }
        };
        let linked = match self.linked.take() {
            None => None,
            Some(r) => Some(SecretRef {
                backend: match r.backend.as_str() {
                    "op" => BackendKind::OnePassword,
                    "bw" => BackendKind::Bitwarden,
                    "bws" => BackendKind::BitwardenSecrets,
                    "command" => BackendKind::Command,
                    other => return Err(bad(format!("unknown backend {other}"))),
                },
                reference: r.reference,
            }),
        };
        Ok(Login {
            handle: std::mem::take(&mut self.handle),
            binding,
            username: std::mem::take(&mut self.username),
            password: Secret::new(std::mem::take(&mut self.password.0)),
            totp,
            notes: self
                .notes
                .take()
                .map(|mut n| Secret::new(std::mem::take(&mut n.0))),
            linked,
            created: std::mem::take(&mut self.created),
            updated: std::mem::take(&mut self.updated),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(origin: &str, user: &str) -> NewLogin {
        NewLogin {
            binding: Binding::exact(Origin::parse(origin).unwrap()),
            username: user.into(),
            password: Secret::new("pw-123456"),
            totp: None,
            notes: None,
            linked: None,
            handle: None,
        }
    }

    #[test]
    fn handles_are_generated_and_unique() {
        let mut c = Contents::default();
        assert_eq!(
            c.add(login("https://github.com", "a")).unwrap().handle,
            "github.com"
        );
        assert_eq!(
            c.add(login("https://github.com", "b")).unwrap().handle,
            "github.com-2"
        );
        assert_eq!(
            c.add(login("http://127.0.0.1:8080", "a")).unwrap().handle,
            "127.0.0.1-8080"
        );
        assert_eq!(c.add(login("http://[::1]:9", "a")).unwrap().handle, "1-9");
        assert!(
            c.add(login("https://github.com", "a")).is_err(),
            "duplicate login"
        );
        let mut explicit = login("https://gitlab.com", "a");
        explicit.handle = Some("github.com".into());
        assert!(c.add(explicit).is_err(), "taken handle");
        for bad in ["", "op:x", "-x", "a b", &"x".repeat(65)] {
            assert!(check_handle(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cards_and_addresses_round_trip_and_share_handles() {
        let mut c = Contents::default();
        c.add(login("https://shop.example", "a")).unwrap();
        let site = || {
            vec![Binding::exact(
                Origin::parse("https://shop.example").unwrap(),
            )]
        };
        let card = c
            .add_card(NewCard {
                bindings: site(),
                label: Some("work".into()),
                holder: "Ada L".into(),
                number: Secret::new("4242 4242 4242 4242"),
                exp_month: 4,
                exp_year: 2030,
                cvc: Some(Secret::new("123")),
                handle: None,
            })
            .unwrap();
        assert_eq!(card.handle, "visa-4242");
        assert!(
            c.add_card(NewCard {
                bindings: site(),
                label: None,
                holder: String::new(),
                number: Secret::new("4242424242424242"),
                exp_month: 1,
                exp_year: 2031,
                cvc: None,
                handle: None,
            })
            .is_err(),
            "the same card twice"
        );
        assert!(
            c.add_card(NewCard {
                bindings: Vec::new(),
                label: None,
                holder: String::new(),
                number: Secret::new("5555555555554444"),
                exp_month: 1,
                exp_year: 2031,
                cvc: None,
                handle: None,
            })
            .is_err(),
            "a card needs a site"
        );
        let mut fields = AddressFields {
            name: "Ada L".into(),
            street1: "1 Main St".into(),
            country: "GB".into(),
            ..Default::default()
        };
        let address = c.add_address(NewAddress {
            bindings: site(),
            label: None,
            fields: fields.clone(),
            handle: Some("shop.example".into()),
        });
        assert!(address.is_err(), "the handle is a login's");
        fields.city = "London".into();
        c.add_address(NewAddress {
            bindings: site(),
            label: Some("home".into()),
            fields,
            handle: None,
        })
        .unwrap();
        let json = c.to_json();
        assert!(String::from_utf8_lossy(&json).contains("\"version\":2"));
        let back = Contents::from_json(&json).unwrap();
        assert_eq!(back.cards.len(), 1);
        assert_eq!(back.cards[0].number.expose(), "4242424242424242");
        assert_eq!(back.cards[0].cvc.as_ref().unwrap().expose(), "123");
        assert_eq!(back.addresses[0].fields.city, "London");
        assert_eq!(back.addresses[0].handle, "address");
        let mut back = back;
        assert!(matches!(
            back.remove_any("visa-4242"),
            Some(Removed::Card(_))
        ));
        assert!(matches!(
            back.remove_any("address"),
            Some(Removed::Address(_))
        ));
        assert!(matches!(
            back.remove_any("shop.example"),
            Some(Removed::Login(_))
        ));
        // Logins only: still version 1.
        let mut only_logins = Contents::default();
        only_logins.add(login("https://a.example", "x")).unwrap();
        assert!(String::from_utf8_lossy(&only_logins.to_json()).contains("\"version\":1"));
    }

    #[test]
    fn debug_shows_no_secret() {
        let mut c = Contents::default();
        let mut new = login("https://github.com", "alice");
        new.password = Secret::new("hunter2-very-secret");
        new.notes = Some(Secret::new("recovery codes 1234"));
        c.add(new).unwrap();
        let shown = format!("{c:?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("recovery"),
            "{shown}"
        );
        assert!(shown.contains("alice"));
    }

    #[test]
    fn contents_round_trip_through_json() {
        let mut c = Contents::default();
        let mut new = login("https://example.com", "bob");
        new.totp = Some(Totp::parse("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap());
        new.binding =
            Binding::with_subdomains(Origin::parse("https://example.com").unwrap()).unwrap();
        c.add(new).unwrap();
        let mut linked = login("https://intranet.example", "carol");
        linked.password = Secret::new("");
        linked.linked = Some(SecretRef::parse("cmd:intranet").unwrap());
        c.add(linked).unwrap();
        let back = Contents::from_json(&c.to_json()).unwrap();
        assert_eq!(back.logins.len(), 2);
        let first = &back.logins[0];
        assert!(first.binding.subdomains);
        assert_eq!(first.password.expose(), "pw-123456");
        assert_eq!(
            first.totp.as_ref().unwrap().code_at(59).expose(),
            c.logins[0].totp.as_ref().unwrap().code_at(59).expose()
        );
        assert_eq!(
            back.logins[1].linked,
            Some(SecretRef {
                backend: BackendKind::Command,
                reference: "intranet".into()
            })
        );
    }
}
