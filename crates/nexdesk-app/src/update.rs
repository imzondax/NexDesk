// NexDesk, ZNDX Software
//! Finds newer versions on GitHub, and downloads and starts their installer.
use std::path::{Path, PathBuf};
use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
use windows::core::{HSTRING, Result};

const REPOSITORY: &str = "imzondax/NexDesk";

pub type Version = [u32; 3];

/// Only plain "1.2.3", because the version becomes part of an address.
fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.').map(|part| part.parse().ok());
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// The newest version in GitHub's list of releases (JSON). Quotes inside the release notes are
/// escaped there, so they cannot look like a tag.
fn newest(releases: &str) -> Option<Version> {
    let tags = releases.split("\"tag_name\":").skip(1);
    tags.filter_map(|rest| version(rest.trim_start().strip_prefix("\"v")?.split('"').next()?))
        .max()
}

/// Windows' own download, over HTTPS and with the user's proxy settings.
fn download(address: &str, to: &Path) -> Result<()> {
    // SAFETY: the strings live through the call, and it needs no caller or progress object.
    unsafe { URLDownloadToFileW(None, &HSTRING::from(address), &HSTRING::from(to), 0, None) }
}

/// Asks GitHub for a version newer than this one. Takes a while, so not for the UI thread.
pub fn check() -> std::result::Result<Option<Version>, Box<dyn std::error::Error>> {
    let file = std::env::temp_dir().join("NexDesk-releases.json");
    let address = format!("https://api.github.com/repos/{REPOSITORY}/releases");
    download(&address, &file)?;
    let releases = std::fs::read_to_string(&file)?;
    let _ = std::fs::remove_file(&file);
    let newest = newest(&releases).ok_or("no releases in the answer")?;
    Ok(Some(newest).filter(|v| Some(*v) > version(env!("CARGO_PKG_VERSION"))))
}

pub fn show([major, minor, patch]: Version) -> String {
    format!("{major}.{minor}.{patch}")
}

/// Downloads the installer of a version. Takes a while, so not for the UI thread.
pub fn fetch(version: Version) -> Result<PathBuf> {
    let version = show(version);
    let file = std::env::temp_dir().join("NexDesk-setup.exe");
    let address = format!(
        "https://github.com/{REPOSITORY}/releases/download/v{version}/NexDesk-{version}-setup.exe"
    );
    download(&address, &file)?;
    Ok(file)
}

/// Starts the installer, which waits for NexDesk to close and opens the new version.
pub fn install(installer: &Path) -> std::io::Result<()> {
    std::process::Command::new(installer)
        .args(["/SILENT", "/reopen=1"])
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_newest_release() {
        let releases = r#"[{"tag_name": "v0.1.9", "body": "\"tag_name\": \"v9.0.0\""},
            {"tag_name":"v0.1.10"}, {"tag_name":"v2.0.0-beta"}, {"tag_name":"v3.0/../x"}]"#;
        assert_eq!(newest(releases), Some([0, 1, 10]));
        assert_eq!(newest(r#"{"message":"API rate limit exceeded"}"#), None);
        assert!(version(env!("CARGO_PKG_VERSION")).is_some());
    }
}
