// NexDesk, ZNDX Software
//! Copies files to and from a server over SSH, with the tools that every Linux server has.
use crate::remote::{Trouble, lines};
use crate::ssh::{self, SshTarget};
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
}

/// The login of a server. Every copy is a connection of its own.
pub struct Files<'a> {
    pub target: &'a dyn Fn() -> SshTarget,
    /// Opens the key file.
    pub passphrase: Option<Zeroizing<Vec<u16>>>,
    /// Told how many percent are done. Answering no stops the copy.
    pub go_on: &'a dyn Fn(u8) -> bool,
}

/// Says "nexdesk:ok" first, because a server may have a greeting of its own.
const LIST: &str = r#"exec 2>&1
cd -- "$1" || exit
[ -r . ] || { echo "$1: Permission denied"; exit; }
echo nexdesk:ok
pwd
ls -1ApL 2>/dev/null"#;
const FETCH: &str = r#"exec 2>&1
n=$(wc -c <"$1") || exit
echo nexdesk:ok
echo $((n))
head -c "$n" <"$1" 2>/dev/null"#;
// The old file stays until all of the new one is there. It keeps its owner and rights.
const SEND: &str = r#"exec 2>&1
[ "$3" = 1 ] || [ ! -e "$1" ] || { echo "$1: File exists"; exit; }
part=$1.nexdesk-part
rm -f "$part"
set -C
cat >"$part" || exit
set +C
n=$(wc -c <"$part")
[ "$((n))" = "$2" ] || { rm -f "$part"; echo "$1: Incomplete"; exit; }
if [ -e "$1" ]; then cat "$part" >"$1" && rm -f "$part"; else mv "$part" "$1"; fi || exit
echo nexdesk:ok"#;

fn shell(script: &str, words: &[&str]) -> Result<String, Trouble> {
    let mut command = format!("sh -c '{script}' sh");
    for word in words {
        if word.contains(char::is_control) {
            return Err(Trouble::Other(word.escape_debug().to_string()));
        }
        command.push_str(&format!(" '{}'", word.replace('\'', r"'\''")));
    }
    Ok(command)
}

/// A file with this name in the folder.
pub fn inside(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

impl Files<'_> {
    fn run(
        &self,
        command: &str,
        talk: impl FnOnce(std::process::ChildStdin, &mut dyn BufRead) -> io::Result<()>,
    ) -> Result<(), Trouble> {
        ssh::command((self.target)(), self.passphrase.clone(), command, talk)
    }

    fn step(&self, done: u64, all: u64) -> io::Result<()> {
        let percent = (done * 100).checked_div(all).unwrap_or(100);
        match (self.go_on)(percent.min(100) as u8) {
            true => Ok(()),
            false => Err(io::ErrorKind::Interrupted.into()),
        }
    }

    /// Copies exactly `all` bytes.
    fn copy(&self, from: &mut dyn Read, to: &mut dyn Write, all: u64) -> io::Result<()> {
        let (mut buffer, mut done) = (vec![0; 64 * 1024], 0);
        while done < all {
            let most = buffer.len().min((all - done) as usize);
            let count = from.read(&mut buffer[..most])?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            to.write_all(&buffer[..count])?;
            done += count as u64;
            self.step(done, all)?;
        }
        Ok(())
    }

    /// The full path of a folder, and what is in it: folders first. "." is the user's own. Blocks.
    pub fn list(&self, folder: &str) -> Result<(String, Vec<Entry>), Trouble> {
        let (mut ok, mut said, mut found) = (false, String::new(), Vec::new());
        let on_line = |line: &str| {
            let line = line.trim_end_matches(['\r', '\n']);
            match ok {
                true => found.push(line.to_owned()),
                false if line == "nexdesk:ok" => ok = true,
                false => line.clone_into(&mut said),
            }
        };
        self.run(&shell(LIST, &[folder])?, lines(&[], on_line))?;
        if !ok || found.is_empty() {
            return Err(Trouble::Other(said));
        }
        let path = found.remove(0);
        let mut entries: Vec<Entry> = (found.iter())
            .map(|line| Entry {
                name: line.trim_end_matches('/').to_owned(),
                folder: line.ends_with('/'),
            })
            .collect();
        entries.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
        Ok((path, entries))
    }

    /// Copies a file from the server. An old file at `to` stays until all of the new one is here.
    pub fn fetch(&self, from: &str, to: &Path) -> Result<(), Trouble> {
        let part = part(to);
        let mut said = String::new();
        let mut complete = false;
        let result = self.run(&shell(FETCH, &[from])?, |_stdin, out| {
            let mut next = || {
                let mut line = Vec::new();
                out.read_until(b'\n', &mut line)?;
                let text = String::from_utf8_lossy(&line).trim().to_owned();
                Ok::<_, io::Error>((!line.is_empty()).then_some(text))
            };
            while let Some(line) = next()? {
                if line == "nexdesk:ok" {
                    let size = next()?.and_then(|size| size.parse().ok());
                    let size = size.ok_or(io::ErrorKind::InvalidData)?;
                    let mut file = File::create(&part)?;
                    self.copy(out, &mut file, size)?;
                    file.sync_all()?;
                    complete = true;
                    return Ok(());
                }
                said = line;
            }
            Ok(())
        });
        let result = match result {
            Ok(()) if !complete => Err(Trouble::Other(said)),
            Ok(()) => std::fs::rename(&part, to).map_err(|e| Trouble::Other(e.to_string())),
            e => e,
        };
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result
    }

    /// Copies a file to the server. Only replaces an old one if `replace`.
    pub fn send(&self, from: &Path, to: &str, replace: bool) -> Result<(), Trouble> {
        let other = |e: io::Error| Trouble::Other(e.to_string());
        let mut file = File::open(from).map_err(other)?;
        let size = file.metadata().map_err(other)?.len();
        let words = [to, &size.to_string(), if replace { "1" } else { "0" }];
        let (mut ok, mut said) = (false, String::new());
        self.run(&shell(SEND, &words)?, |mut stdin, out| {
            let sent = self.copy(&mut file, &mut stdin, size);
            drop(stdin);
            // The server stops listening when it refuses, and then says why.
            if let Err(e) = sent
                && e.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(e);
            }
            for line in out.lines() {
                let line = line?;
                match line.as_str() {
                    "nexdesk:ok" => ok = true,
                    _ => said = line,
                }
            }
            Ok(())
        })?;
        ok.then_some(()).ok_or(Trouble::Other(said))
    }
}

fn part(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".nexdesk-part");
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_become_a_command() {
        assert!(![LIST, FETCH, SEND].iter().any(|s| s.contains('\'')));
        let command = shell("x", &["a'; rm -rf $HOME #", "b"]).unwrap();
        assert_eq!(command, r"sh -c 'x' sh 'a'\''; rm -rf $HOME #' 'b'");
        assert!(shell("x", &["a\nb"]).is_err());
        assert_eq!(inside("/", "a"), "/a");
        assert_eq!(inside("/var/log", "a"), "/var/log/a");
    }
}
