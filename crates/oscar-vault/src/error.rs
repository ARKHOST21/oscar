use std::path::PathBuf;

/// Everything that can go wrong. Messages never contain a secret.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error(
        "the vault is protected by a passphrase; set OSCAR_VAULT_PASSPHRASE (in the environment \
         or credentials.env)"
    )]
    PassphraseRequired,
    #[error("wrong vault passphrase (or the vault header was modified); the vault was not opened")]
    WrongPassphrase,
    #[error(
        "vault integrity check failed: {0} was modified or does not match its key; it was not \
         opened"
    )]
    Tampered(PathBuf),
    #[error(
        "the vault key file {0} is missing, so the vault cannot be decrypted (if the vault uses a \
         passphrase, set OSCAR_VAULT_PASSPHRASE)"
    )]
    KeyMissing(PathBuf),
    #[error("{0}")]
    Permissions(String),
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Format(String),
    #[error("no saved login with handle '{0}' (action list shows the handles)")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{backend}: {message}")]
    Backend {
        backend: &'static str,
        message: String,
    },
}

impl VaultError {
    pub(crate) fn io(path: &std::path::Path, e: std::io::Error) -> Self {
        Self::Io(format!("{}: {e}", path.display()))
    }
}
