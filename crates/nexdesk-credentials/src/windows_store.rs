// NexDesk, ZNDX Software
use crate::{Credential, CredentialError, CredentialStore};
use std::collections::BTreeSet;
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::*;
use windows::core::{HSTRING, PWSTR, Result};
use zeroize::{Zeroize, Zeroizing};

/// Generic credentials that stay on this PC, named `<prefix><connection-id>`.
pub struct WindowsStore {
    prefix: &'static str,
}

impl Default for WindowsStore {
    fn default() -> Self {
        Self { prefix: "NexDesk/" }
    }
}

fn found<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
        other => other.map(Some),
    }
}

/// Wipes the password Windows returned.
///
/// # Safety
/// `credential` must point to a valid entry from CredReadW or CredEnumerateW that is not yet freed.
unsafe fn wipe(credential: *mut CREDENTIALW) {
    // SAFETY: the caller guarantees the entry, and Windows sets the blob pointer and size together.
    unsafe {
        let c = &*credential;
        if !c.CredentialBlob.is_null() {
            std::slice::from_raw_parts_mut(c.CredentialBlob, c.CredentialBlobSize as usize)
                .zeroize();
        }
    }
}

impl CredentialStore for WindowsStore {
    fn save(&self, id: i64, credential: &Credential) -> std::result::Result<(), CredentialError> {
        let size = (credential.password.len() * 2) as u32;
        if size > CRED_MAX_CREDENTIAL_BLOB_SIZE {
            return Err(CredentialError::TooLong);
        }
        let target = HSTRING::from(format!("{}{id}", self.prefix));
        let username = HSTRING::from(&credential.username);
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_ptr().cast_mut()),
            UserName: PWSTR(username.as_ptr().cast_mut()),
            CredentialBlob: credential.password.as_ptr().cast_mut().cast(),
            CredentialBlobSize: size,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: CredWriteW only reads the entry, and every pointer outlives the call.
        Ok(unsafe { CredWriteW(&entry, 0) }?)
    }

    fn read(&self, id: i64) -> std::result::Result<Option<Credential>, CredentialError> {
        let target = HSTRING::from(format!("{}{id}", self.prefix));
        let mut entry = std::ptr::null_mut();
        // SAFETY: on success Windows returns one valid entry, which is copied, wiped and freed once.
        unsafe {
            if found(CredReadW(&target, CRED_TYPE_GENERIC, None, &mut entry))?.is_none() {
                return Ok(None);
            }
            let c = &*entry;
            let username = if c.UserName.is_null() {
                String::new()
            } else {
                c.UserName.to_string().unwrap_or_default()
            };
            let mut password =
                Zeroizing::new(Vec::with_capacity(c.CredentialBlobSize as usize / 2));
            if !c.CredentialBlob.is_null() {
                let blob =
                    std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
                password.extend(blob.as_chunks().0.iter().copied().map(u16::from_le_bytes));
            }
            wipe(entry);
            CredFree(entry.cast());
            Ok(Some(Credential { username, password }))
        }
    }

    fn delete(&self, id: i64) -> std::result::Result<(), CredentialError> {
        let target = HSTRING::from(format!("{}{id}", self.prefix));
        // SAFETY: the target string outlives the call.
        found(unsafe { CredDeleteW(&target, CRED_TYPE_GENERIC, None) })?;
        Ok(())
    }

    fn saved(&self) -> std::result::Result<BTreeSet<i64>, CredentialError> {
        let mut ids = BTreeSet::new();
        self.each(|name| {
            ids.extend(
                name.strip_prefix(self.prefix)
                    .and_then(|id| id.parse::<i64>().ok()),
            )
        })?;
        Ok(ids)
    }

    fn delete_all(&self) -> std::result::Result<(), CredentialError> {
        let mut result = Ok(());
        self.each(|name| {
            // SAFETY: the target string outlives the call.
            let deleted = unsafe { CredDeleteW(&HSTRING::from(name), CRED_TYPE_GENERIC, None) };
            // Keep going after a failure, so as many passwords as possible are removed.
            if let Err(e) = found(deleted) {
                result = Err(e.into());
            }
        })?;
        result
    }
}

impl WindowsStore {
    /// Calls `f` with the name of every entry that has our prefix.
    fn each(&self, mut f: impl FnMut(&str)) -> std::result::Result<(), CredentialError> {
        let filter = HSTRING::from(format!("{}*", self.prefix));
        let (mut count, mut entries) = (0, std::ptr::null_mut());
        // SAFETY: on success Windows returns `count` valid entries in one block, freed once at the end.
        unsafe {
            if found(CredEnumerateW(&filter, None, &mut count, &mut entries))?.is_none() {
                return Ok(());
            }
            for &entry in std::slice::from_raw_parts(entries, count as usize) {
                wipe(entry);
                f(&(*entry).TargetName.to_string().unwrap_or_default());
            }
            CredFree(entries.cast());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses the real Credential Manager under its own prefix, so no NexDesk login is touched.
    #[test]
    fn saves_reads_and_deletes_in_credential_manager() {
        let store = WindowsStore {
            prefix: "NexDesk-selftest/",
        };
        let text: Vec<u16> = "blåbær€🔑".encode_utf16().collect();
        let login = Credential {
            username: r"KG\ola".into(),
            password: Zeroizing::new(text.clone()),
        };
        store.save(1, &login).unwrap();
        store.save(2, &login).unwrap();
        let read = store.read(1).unwrap().unwrap();
        assert_eq!(read.username, r"KG\ola");
        assert!(*read.password == text);
        assert_eq!(store.saved().unwrap(), BTreeSet::from([1, 2]));
        store.delete(1).unwrap();
        store.delete(1).unwrap();
        assert!(store.read(1).unwrap().is_none());
        store.delete_all().unwrap();
        assert!(store.read(2).unwrap().is_none());
        store.delete_all().unwrap();
    }

    #[test]
    fn refuses_a_password_windows_cannot_store() {
        let store = WindowsStore {
            prefix: "NexDesk-selftest/",
        };
        let login = Credential {
            username: "a".into(),
            password: Zeroizing::new(vec![65; 1281]),
        };
        assert!(matches!(
            store.save(3, &login),
            Err(CredentialError::TooLong)
        ));
    }
}
