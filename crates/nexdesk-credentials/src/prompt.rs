// NexDesk, ZNDX Software
use crate::{Credential, CredentialError};
use std::ffi::c_void;
use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_LOGON_FAILURE, ERROR_SUCCESS, HWND, WIN32_ERROR,
};
use windows::Win32::Security::Credentials::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};
use zeroize::{Zeroize, Zeroizing};

pub struct Prompted {
    pub credential: Credential,
    /// The user ticked "remember me".
    pub remember: bool,
}

/// Shows the Windows sign-in dialog and blocks until it closes. `None` means cancelled.
/// `ask_to_remember` shows the "remember me" box; without it the login is always meant to be saved.
/// `parent` is the owner window handle; `retry` tells the user that the last login failed.
pub fn prompt(
    parent: isize,
    message: &str,
    username: &str,
    retry: bool,
    ask_to_remember: bool,
) -> Result<Option<Prompted>, CredentialError> {
    let message = HSTRING::from(message);
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: HWND(parent as *mut c_void),
        pszMessageText: PCWSTR(message.as_ptr()),
        pszCaptionText: w!("NexDesk"),
        ..Default::default()
    };
    let mut known = vec![0u8; 0];
    if !username.is_empty() {
        let username = HSTRING::from(username);
        let mut size = 0;
        // SAFETY: the first call only reports the size, the second fills a buffer of that size.
        unsafe {
            let _ = CredPackAuthenticationBufferW(
                CRED_PACK_GENERIC_CREDENTIALS,
                &username,
                w!(""),
                None,
                &mut size,
            );
            known.resize(size as usize, 0);
            CredPackAuthenticationBufferW(
                CRED_PACK_GENERIC_CREDENTIALS,
                &username,
                w!(""),
                Some(known.as_mut_ptr()),
                &mut size,
            )?;
        }
    }

    let (mut package, mut out, mut out_size, mut remember) = (0, std::ptr::null_mut(), 0, BOOL(0));
    // SAFETY: all pointers are valid for the call; the returned buffer is wiped and freed below.
    let status = unsafe {
        CredUIPromptForWindowsCredentialsW(
            Some(&info),
            if retry { ERROR_LOGON_FAILURE.0 } else { 0 },
            &mut package,
            (!known.is_empty()).then_some(known.as_ptr().cast()),
            known.len() as u32,
            &mut out,
            &mut out_size,
            Some(&mut remember),
            if ask_to_remember {
                CREDUIWIN_GENERIC | CREDUIWIN_CHECKBOX
            } else {
                CREDUIWIN_GENERIC
            },
        )
    };
    match WIN32_ERROR(status) {
        ERROR_SUCCESS => {}
        ERROR_CANCELLED => return Ok(None),
        error => return Err(windows::core::Error::from(error).into()),
    }

    let mut name = vec![0u16; CREDUI_MAX_USERNAME_LENGTH as usize + 1];
    let mut password = Zeroizing::new(vec![0u16; CRED_MAX_CREDENTIAL_BLOB_SIZE as usize / 2 + 1]);
    let (mut name_len, mut password_len) = (name.len() as u32, password.len() as u32);
    // SAFETY: buffer sizes are passed along; `out` holds out_size bytes from Windows, wiped before the free.
    let unpacked = unsafe {
        let unpacked = CredUnPackAuthenticationBufferW(
            CRED_PACK_FLAGS(0),
            out,
            out_size,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            None,
            None,
            Some(PWSTR(password.as_mut_ptr())),
            &mut password_len,
        );
        if !out.is_null() {
            std::slice::from_raw_parts_mut(out.cast::<u8>(), out_size as usize).zeroize();
            CoTaskMemFree(Some(out));
        }
        unpacked
    };
    unpacked?;
    let end = |text: &[u16]| text.iter().position(|&c| c == 0).unwrap_or(text.len());
    let username = String::from_utf16_lossy(&name[..end(&name)]);
    let length = end(&password);
    // Shrinks in place; the rest of the buffer is zero already.
    password.truncate(length);
    Ok(Some(Prompted {
        credential: Credential { username, password },
        remember: !ask_to_remember || remember.as_bool(),
    }))
}
