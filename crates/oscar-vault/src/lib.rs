//! Oscar's credential vault: logins, payment cards and addresses the agent
//! can fill into a web page without ever seeing a password or a card number.
//!
//! - [`Store`]: the encrypted local vault at `$OSCAR_HOME/vault/`
//!   (directory 0700, files 0600). ChaCha20-Poly1305 under a random 256-bit
//!   key, kept in `vault/key` or wrapped under `OSCAR_VAULT_PASSPHRASE`
//!   (PBKDF2-HMAC-SHA256, at least 600,000 rounds). See [`store`].
//! - [`Origin`] / [`Binding`]: a login is bound to one exact origin.
//! - [`Totp`]: authenticator codes (RFC 6238), from a base32 key or an
//!   `otpauth://` URI.
//! - [`Vault`]: the local store plus the optional 1Password, Bitwarden,
//!   Bitwarden Secrets Manager and command backends (see [`backend`]);
//!   what the browser tool and the CLI use.
//! - [`Reference`]: `op://`, `bw://`, `bws://` and `cmd:` values in place of
//!   an API key, resolved through the same programs.
//!
//! Nothing here prints or logs a secret; secrets are
//! [`oscar_core::Secret`]s (hidden `Debug`, wiped on drop).

#![forbid(unsafe_code)]

pub mod backend;
mod crypto;
mod error;
mod item;
mod origin;
mod reference;
pub mod store;
pub mod totp;
pub mod wallet;

pub use backend::{
    BitwardenConfig, CONFIG_KEYS, CommandConfig, Listing, LoginMeta, OnePasswordConfig, Source,
    TwoFactor, Vault, VaultConfig, split_command,
};
pub use crypto::PBKDF2_ITERATIONS;
pub use error::VaultError;
pub use item::{BackendKind, Contents, Login, NewLogin, Removed, SecretRef, check_handle};
pub use origin::{Binding, Origin};
pub use reference::{
    AccessToken, Programs, RESOLVE_LIMIT, Reference, resolve as resolve_reference, valid_secret_id,
};
pub use store::{Protection, Store};
pub use totp::Totp;
pub use wallet::{
    Address, AddressFields, AddressMeta, Card, CardMeta, NewAddress, NewCard, parse_cvc,
    parse_expiry, parse_number,
};
