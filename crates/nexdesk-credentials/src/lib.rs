// NexDesk, ZNDX Software
//! Saved logins in Windows Credential Manager, and the Windows sign-in dialog.
mod prompt;
mod windows_store;

pub use prompt::{Prompted, prompt};
use std::collections::BTreeSet;
use thiserror::Error;
pub use windows_store::WindowsStore;
use zeroize::Zeroizing;

/// Deliberately has no `Debug`, so a password cannot end up in a log by accident.
pub struct Credential {
    pub username: String,
    /// UTF-16, the form both Credential Manager and the RDP control use.
    pub password: Zeroizing<Vec<u16>>,
}

#[derive(Debug, Error)]
pub enum CredentialError {
    #[error("Windows credentials: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("the password is too long to save")]
    TooLong,
}

/// Logins by connection id. Calls block, so use a worker thread.
pub trait CredentialStore {
    fn save(&self, id: i64, credential: &Credential) -> Result<(), CredentialError>;
    fn read(&self, id: i64) -> Result<Option<Credential>, CredentialError>;
    /// Succeeds when nothing was saved.
    fn delete(&self, id: i64) -> Result<(), CredentialError>;
    /// The connections that have a saved login.
    fn saved(&self) -> Result<BTreeSet<i64>, CredentialError>;
    fn delete_all(&self) -> Result<(), CredentialError>;
}
