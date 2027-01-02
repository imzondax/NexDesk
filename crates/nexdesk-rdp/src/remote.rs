// NexDesk, ZNDX Software
//! Maintains servers without installing anything on them: Windows with PowerShell remoting, and
//! Ubuntu and Proxmox with commands over SSH.
use crate::ssh::{self, SshTarget};
use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use zeroize::{Zeroize, Zeroizing};

/// The ports of PowerShell remoting, without and with HTTPS.
pub const REMOTING: [u16; 2] = [5985, 5986];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Task {
    Check,
    /// Ubuntu and Proxmox only. Microsoft does not let anyone do this from another computer.
    Install,
    Restart,
    ShutDown,
}

impl Task {
    fn name(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Install => "install",
            Self::Restart => "restart",
            Self::ShutDown => "shutdown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// The server accepted the user name and password.
    SignedIn,
    Percent(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Done {
    State {
        updates: u32,
        restart: bool,
        proxmox: bool,
    },
    /// The server is about to restart or shut down.
    Sent,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    Unreachable,
    /// The server, or the jump host on the way to it, rejected the login. A wrong password must not
    /// be sent again.
    Refused {
        gateway: bool,
        wrong_password: bool,
    },
    NotAdministrator,
    /// This computer does not send a password to a server that cannot prove who it is.
    NotTrusted,
    /// Nobody has approved the server's SSH key yet.
    NewKey,
    ChangedKey,
    /// The user may not use `sudo`, with what it said.
    NoSudo(String),
    /// Proxmox' own source of updates needs a subscription.
    Subscription,
    NoApt,
    NoSsh,
    Other(String),
}

/// What the lines from a server say so far.
#[derive(Default)]
struct Reader {
    started: bool,
    done: Option<Result<Done, Trouble>>,
    /// The last line with an error, or the last of all.
    error: String,
    last: String,
    subscription: bool,
}

impl Reader {
    fn line(&mut self, line: &str, on_progress: &dyn Fn(Progress)) {
        let line = line.trim();
        let Some(said) = line.strip_prefix("nexdesk:") else {
            // "pmstatus:libc6:amd64:45.5:Installing libc6"
            if let Some(status) = line.strip_prefix("pmstatus:") {
                let number =
                    |t: &&str| t.contains('.') && !t.contains(|c| !"0123456789.".contains(c));
                let percent = status.split(':').find(number).and_then(|t| t.parse().ok());
                if let Some(percent) = percent {
                    on_progress(Progress::Percent(f32::min(percent, 100.0) as u8));
                }
            } else if !line.is_empty() && !line.starts_with("dlstatus:") {
                self.subscription |=
                    line.contains("enterprise.proxmox.com") && line.contains("401");
                if line.starts_with("E: ") {
                    line.clone_into(&mut self.error);
                }
                line.clone_into(&mut self.last);
            }
            return;
        };
        let mut words = said.split(' ');
        match words.next().unwrap_or_default() {
            "start" => {
                self.started = true;
                on_progress(Progress::SignedIn);
            }
            "sent" => self.done = Some(Ok(Done::Sent)),
            "state" => {
                let mut next = || words.next()?.parse::<u32>().ok();
                if let (Some(updates), Some(restart), Some(proxmox)) = (next(), next(), next()) {
                    self.done = Some(Ok(Done::State {
                        updates,
                        restart: restart == 1,
                        proxmox: proxmox == 1,
                    }));
                }
            }
            "no-apt" => self.done = Some(Err(Trouble::NoApt)),
            "failed" if self.subscription => self.done = Some(Err(Trouble::Subscription)),
            "failed" => self.done = Some(Err(Trouble::Other(self.text()))),
            "problem" => {
                let (id, rest) = said["problem ".len()..]
                    .split_once(". ")
                    .unwrap_or_default();
                let (code, text) = rest.split_once(' ').unwrap_or_default();
                self.done = Some(Err(match (id, code) {
                    ("LogonFailure", _) | (_, "1326") => Trouble::Refused {
                        gateway: false,
                        wrong_password: true,
                    },
                    ("AccessDenied", _) | (_, "5") => Trouble::NotAdministrator,
                    ("ServerNotTrusted", _) => Trouble::NotTrusted,
                    _ => Trouble::Other(text.trim().to_owned()),
                }));
            }
            _ => {}
        }
    }

    fn text(&self) -> String {
        match self.error.as_str() {
            "" => self.last.clone(),
            error => error.to_owned(),
        }
    }
}

/// Runs a program without a window, and stops it if `talk` fails.
pub(crate) fn talk(
    command: &mut Command,
    talk: impl FnOnce(ChildStdin, &mut dyn BufRead) -> io::Result<()>,
) -> io::Result<Option<i32>> {
    let mut program = command
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let talked = match (program.stdin.take(), program.stdout.take()) {
        (Some(stdin), Some(stdout)) => talk(stdin, &mut BufReader::new(stdout)),
        _ => Ok(()),
    };
    if talked.is_err() {
        let _ = program.kill();
    }
    let ended = program.wait()?;
    talked.map(|()| ended.code())
}

/// Gives a program the input, and passes on each line it writes.
pub(crate) fn lines(
    input: &[u8],
    mut on_line: impl FnMut(&str),
) -> impl FnOnce(ChildStdin, &mut dyn BufRead) -> io::Result<()> {
    move |mut stdin, stdout| {
        // Fails when the program has already ended, and then its answer tells why.
        let _ = stdin.write_all(input);
        drop(stdin);
        let mut line = Vec::new();
        while stdout.read_until(b'\n', &mut line)? > 0 {
            on_line(&String::from_utf8_lossy(&line));
            line.clear();
        }
        Ok(())
    }
}

/// One line with UTF-16 as base64, which survives every code page.
fn encoded(text: &[u16], out: &mut Zeroizing<Vec<u8>>) {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Zeroizing<Vec<u8>> =
        Zeroizing::new(text.iter().flat_map(|u| u.to_le_bytes()).collect());
    for three in bytes.chunks(3) {
        let byte = |i: usize| u32::from(three.get(i).copied().unwrap_or(0));
        let mut number = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            let digit = DIGITS[(number >> (18 - 6 * i) & 63) as usize];
            out.push(if i <= three.len() { digit } else { b'=' });
        }
        number.zeroize();
    }
    out.push(b'\n');
}

/// Maintains a Windows server through those of its remoting ports that answer. Blocks.
pub fn windows(
    host: &str,
    ports: &[u16],
    username: &str,
    password: &Zeroizing<Vec<u16>>,
    task: Task,
    on_progress: &dyn Fn(Progress),
) -> Result<Done, Trouble> {
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    // Large enough that the password is never moved and left behind.
    let mut input = Zeroizing::new(Vec::with_capacity(16 * 1024));
    for text in [task.name(), &ports.join(" "), host, username] {
        encoded(&text.encode_utf16().collect::<Vec<_>>(), &mut input);
    }
    encoded(password, &mut input);
    let mut reader = Reader::default();
    let program = ssh::system_folder().join(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(program);
    // The path from a newer PowerShell would load modules that this one cannot use.
    command.env_remove("PSModulePath");
    command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]);
    command.arg(include_str!("windows.ps1"));
    talk(
        &mut command,
        lines(&input, |line| reader.line(line, on_progress)),
    )
    .map_err(|e| Trouble::Other(e.to_string()))?;
    let silent = || Err(Trouble::Other(reader.last.clone()));
    reader.done.clone().unwrap_or_else(silent)
}

/// The command for the server, which becomes root first. The password comes on standard input.
fn shell(task: Task) -> String {
    let root =
        r#"if [ "$(id -u)" = 0 ]; then exec sh -c "$1"; fi; exec sudo -S -p "" -- sh -c "$1""#;
    let script = include_str!("linux.sh").replace('\r', "");
    format!("sh -c '{root}' sh 'job={}\n{script}' 2>&1", task.name())
}

/// Maintains a server with `apt` over SSH. `passphrase` opens the key file. Blocks.
pub fn linux(
    target: SshTarget,
    passphrase: Option<Zeroizing<Vec<u16>>>,
    task: Task,
    on_progress: &dyn Fn(Progress),
) -> Result<Done, Trouble> {
    let mut input = ssh::utf8(&target.password);
    input.push(b'\n');
    let mut reader = Reader::default();
    let on_line = |line: &str| reader.line(line, on_progress);
    let talk = lines(&input[1..], on_line);
    let ended = ssh::command(target, passphrase, &shell(task), talk);
    if let Some(done) = reader.done {
        return done;
    }
    // The server may close the connection before it has said that it is on its way down.
    if reader.started && matches!(task, Task::Restart | Task::ShutDown) && ended.is_err() {
        return Ok(Done::Sent);
    }
    ended?;
    Err(match reader.started {
        true => Trouble::Other(reader.text()),
        false => Trouble::NoSudo(reader.last),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn read(text: &str) -> (Option<Result<Done, Trouble>>, Vec<Progress>) {
        let mut reader = Reader::default();
        let seen: RefCell<Vec<Progress>> = RefCell::default();
        for line in text.lines() {
            reader.line(line, &|p| seen.borrow_mut().push(p));
        }
        (reader.done, seen.into_inner())
    }

    #[test]
    fn an_installation_shows_how_far_it_is_and_what_is_left() {
        let (done, seen) = read(
            "nexdesk:start\nHit:1 http://archive.ubuntu.com noble InRelease\ndlstatus:1:20.5:Retrieving\n\
             pmstatus:libc6:amd64:45.4545:Installing\npmstatus:7zip:100.0000:Done\nnexdesk:state 2 1 0",
        );
        let state = Done::State {
            updates: 2,
            restart: true,
            proxmox: false,
        };
        assert_eq!(done, Some(Ok(state)));
        assert_eq!(
            seen,
            [
                Progress::SignedIn,
                Progress::Percent(45),
                Progress::Percent(100)
            ]
        );
    }

    #[test]
    fn a_server_that_could_not_look_for_updates_is_never_up_to_date() {
        let other = |text: &str| Some(Err(Trouble::Other(text.into())));
        let (done, _) = read("nexdesk:start\nE: Could not get lock\nW: more\nnexdesk:failed");
        assert_eq!(done, other("E: Could not get lock"));
        let (done, _) = read(
            "nexdesk:start\nErr:5 https://enterprise.proxmox.com/debian/pve trixie InRelease\n  401  Unauthorized [IP: 1.2.3.4 443]\n\
             E: Failed to fetch https://enterprise.proxmox.com/debian/pve/InRelease  401  Unauthorized\nnexdesk:failed",
        );
        assert_eq!(done, Some(Err(Trouble::Subscription)));
        assert_eq!(read("nexdesk:start\nnexdesk:state x 0 0").0, None);
    }

    #[test]
    fn windows_problems_are_told_apart() {
        let problem = |line: &str| read(line).0.unwrap().unwrap_err();
        let refused = Trouble::Refused {
            gateway: false,
            wrong_password: true,
        };
        assert_eq!(problem("nexdesk:problem LogonFailure. 1326 No"), refused);
        assert_eq!(
            problem("nexdesk:problem AccessDenied. 5 No"),
            Trouble::NotAdministrator
        );
        assert_eq!(
            problem("nexdesk:problem ServerNotTrusted. -2144108316 No"),
            Trouble::NotTrusted
        );
        let text = Trouble::Other("The certificate. It is old".into());
        assert_eq!(
            problem("nexdesk:problem X. 0 The certificate. It is old"),
            text
        );
    }

    #[test]
    fn the_command_keeps_its_quotes() {
        let script = include_str!("linux.sh");
        assert!(!script.contains('\''), "it is sent inside single quotes");
        let mut out = Zeroizing::default();
        for text in ["a", "ab", "å"] {
            encoded(&text.encode_utf16().collect::<Vec<_>>(), &mut out);
        }
        assert_eq!(*out, b"YQA=\nYQBiAA==\n5QA=\n");
    }
}
