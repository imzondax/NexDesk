// NexDesk, KG Tech
//! SSH through Windows' own ssh.exe. Its questions come back to NexDesk through SSH_ASKPASS: ssh.exe
//! starts nexdesk.exe with the question, and that copy passes it on through a named pipe.
use crate::mstscax::{Session, Shared, WM_SYNC, lock, post};
use crate::terminal::{self, Source};
use crate::{Bounds, Event, Failure, RdpSession};
use alacritty_terminal::tty;
use std::collections::hash_map::RandomState;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::HSTRING;
use zeroize::{Zeroize, Zeroizing};

const PIPE: &str = "NEXDESK_ASKPASS";

/// Deliberately has no `Debug`, so a password cannot end up in a log by accident.
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// UTF-16. Wiped as soon as ssh.exe has asked for it, or at the end if it never does.
    pub password: Zeroizing<Vec<u16>>,
    /// The file with the private key. Empty signs in with the password.
    pub key_file: String,
    /// The servers' keys that the user trusts.
    pub known_hosts: PathBuf,
}

/// What only the user can answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Nobody has trusted this server's key yet. Any answer trusts it.
    NewServer { kind: String, fingerprint: String },
    /// The server has another key than the trusted one. Any answer replaces it.
    ChangedKey {
        kind: String,
        old: String,
        new: String,
    },
    /// The password of the key file.
    Passphrase,
    /// Something the server asks, such as a one-time code.
    Text(String),
}

/// Runs on a thread of its own and may wait for the user. `None` cancels the connection.
pub type Ask = Arc<dyn Fn(Question) -> Option<Zeroizing<Vec<u16>>> + Send + Sync>;

/// Starts connecting and returns at once. Events arrive on another thread.
pub fn open_ssh(
    parent: isize,
    bounds: Bounds,
    target: SshTarget,
    ask: Ask,
    on_event: Box<dyn Fn(Event) + Send>,
) -> Box<dyn RdpSession> {
    let (session, shared) = Session::new(bounds);
    std::thread::spawn(move || {
        let on_event: Rc<dyn Fn(Event)> = Rc::from(on_event as Box<dyn Fn(Event)>);
        let outcome = run(parent, target, &shared, &ask, &on_event);
        on_event(Event::Closed(outcome));
    });
    Box::new(session)
}

fn run(
    parent: isize,
    mut target: SshTarget,
    shared: &Shared,
    ask: &Ask,
    on_event: &Rc<dyn Fn(Event)>,
) -> Option<Failure> {
    let Some(ssh) = installed() else {
        return Some(Failure {
            no_ssh: true,
            ..Default::default()
        });
    };
    // Shared, because a changed key ends the first attempt before anyone asks for the password.
    let password = Arc::new(Password {
        saved: Mutex::new(std::mem::take(&mut target.password)),
        ..Default::default()
    });
    let failed = |log: &str| {
        let mut failure = failure(log, !target.key_file.is_empty());
        // ssh.exe asks for a key's password only after the server has accepted the key.
        failure.wrong_password = failure.bad_login && password.used.load(Relaxed);
        failure
    };
    let mut trusted = None;
    loop {
        let log = std::env::temp_dir().join(format!("nexdesk-{}.log", unguessable()));
        // ssh.exe makes this file when it is signed in. Nobody can read its log until it ends.
        let marker = log.with_extension("in");
        let ended = connect(
            parent, &target, &password, shared, ask, on_event, &ssh, &log, &marker, &trusted,
        );
        let text =
            std::fs::read(&log).map_or(String::new(), |b| String::from_utf8_lossy(&b).into());
        let _ = std::fs::remove_file(&log);
        let _ = std::fs::remove_file(&marker);
        let exit = match ended {
            Err(e) => {
                return Some(Failure {
                    text: e.to_string(),
                    ..Default::default()
                });
            }
            Ok(None) => return None, // Closed by the user.
            Ok(Some(exit)) => exit,
        };
        // The program on the server may end with any code below 255.
        if signed_in(&text) && (0..255).contains(&exit) {
            return None;
        }
        let Some((kind, new)) = changed_key(&text) else {
            return Some(failed(&text));
        };
        let name = server_name(&target);
        let old = trusted_key(&target.known_hosts, &name, &kind);
        let new_key = new.clone();
        ask(Question::ChangedKey { kind, old, new })?;
        let removed = keygen()
            .args(["-R", &name, "-f"])
            .arg(&target.known_hosts)
            .status();
        if lock(shared).close || !removed.is_ok_and(|s| s.success()) {
            return Some(failed(&text));
        }
        trusted = Some(new_key);
    }
}

#[allow(clippy::too_many_arguments)]
fn connect(
    parent: isize,
    target: &SshTarget,
    password: &Arc<Password>,
    shared: &Shared,
    ask: &Ask,
    on_event: &Rc<dyn Fn(Event)>,
    ssh: &Path,
    log: &Path,
    marker: &Path,
    trusted: &Option<String>,
) -> io::Result<Option<i32>> {
    if let Some(folder) = target.known_hosts.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let helper = Helper {
        user: target.username.clone(),
        host: target.host.clone(),
        password: password.clone(),
        trusted: trusted.clone(),
        ask: ask.clone(),
        shared: shared.clone(),
        done: Arc::default(),
    };
    let done = helper.done.clone();
    let pipe = format!(r"\\.\pipe\nexdesk-{}", unguessable());
    let server = create_pipe(&pipe)?;
    std::thread::spawn(move || helper.listen(server));

    let text = |path: &Path| path.to_string_lossy().into_owned();
    let env = [
        ("SSH_ASKPASS", text(&std::env::current_exe()?)),
        ("SSH_ASKPASS_REQUIRE", "force".into()),
        (PIPE, pipe.clone()),
    ];
    let options = tty::Options {
        shell: Some(tty::Shell::new(text(ssh), arguments(target, log, marker))),
        env: env.map(|(k, v)| (k.to_owned(), v)).into(),
        escape_args: true,
        ..Default::default()
    };
    let (events, marker) = (on_event.clone(), marker.to_owned());
    let tick = move || {
        let waiting = !marker.exists();
        if !waiting {
            events(Event::Connected { verified: true });
        }
        waiting
    };
    let result = terminal::run(parent, shared, Source::Program(&options), Box::new(tick));
    done.store(true, Relaxed);
    let _ = OpenOptions::new().read(true).write(true).open(pipe); // Wakes the helper, so it ends.
    result
}

fn arguments(target: &SshTarget, log: &Path, marker: &Path) -> Vec<String> {
    // ssh.exe replaces %-codes in paths, and a backslash means something else inside quotes.
    let path = |p: &str| p.replace('\\', "/").replace('%', "%%");
    let mut list: Vec<String> = ["-F", "none", "-E"].map(Into::into).into();
    list.push(log.to_string_lossy().into_owned());
    let known = path(&target.known_hosts.to_string_lossy());
    let mut option = |text: String| list.extend(["-o".into(), text]);
    option(format!("UserKnownHostsFile=\"{known}\""));
    option("PermitLocalCommand=yes".into());
    let marker = path(&marker.to_string_lossy());
    option(format!("LocalCommand=echo >\"{marker}\""));
    // No ConnectTimeout: with it, ssh.exe never tries the second address of a server.
    for text in [
        "LogLevel=VERBOSE",
        "NumberOfPasswordPrompts=1",
        "ServerAliveInterval=30",
        "EscapeChar=none",
    ] {
        option(text.into());
    }
    if target.key_file.is_empty() {
        option("PubkeyAuthentication=no".into());
        option("PreferredAuthentications=password,keyboard-interactive".into());
    } else {
        option(format!("IdentityFile=\"{}\"", path(&target.key_file)));
        option("IdentitiesOnly=yes".into());
        // shortcut: no password or code after the key, add it when a server asks for both.
        option("PreferredAuthentications=publickey".into());
    }
    let port = target.port.to_string();
    list.extend(["-p", &port, "-l", &target.username, "--", &target.host].map(Into::into));
    list
}

fn system_tool(name: &str) -> PathBuf {
    let mut folder = [0; 260];
    // SAFETY: fills a buffer of our own and returns how much of it was used.
    let length = unsafe { GetSystemDirectoryW(Some(&mut folder)) } as usize;
    let folder = String::from_utf16_lossy(&folder[..length.min(260)]);
    Path::new(&folder).join("OpenSSH").join(name)
}

/// Windows' ssh.exe, if it is installed and new enough to ask NexDesk its questions.
fn installed() -> Option<PathBuf> {
    let ssh = system_tool("ssh.exe");
    let version = Command::new(&ssh)
        .arg("-V")
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .ok()?;
    new_enough(&String::from_utf8_lossy(&version.stderr)).then_some(ssh)
}

/// SSH_ASKPASS_REQUIRE came in 8.4. "OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2"
fn new_enough(version: &str) -> bool {
    let number = version.split(',').next().and_then(|v| v.rsplit('_').next());
    let mut parts = number.unwrap_or_default().split(['.', 'p']);
    let mut next = || parts.next()?.trim().parse::<u32>().ok();
    next().zip(next()).is_some_and(|v| v >= (8, 4))
}

fn keygen() -> Command {
    let mut command = Command::new(system_tool("ssh-keygen.exe"));
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
}

/// The server as ssh.exe writes it in the list of known servers.
fn server_name(target: &SshTarget) -> String {
    let host = target.host.to_lowercase();
    if target.port == 22 {
        host
    } else {
        format!("[{host}]:{}", target.port)
    }
}

/// The fingerprint of the key that the user trusted before.
fn trusted_key(known_hosts: &Path, name: &str, kind: &str) -> String {
    let found = keygen()
        .args(["-l", "-F", name, "-f"])
        .arg(known_hosts)
        .output();
    let text = found.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let text = text.unwrap_or_default();
    let line = text.lines().find(|l| l.contains(&format!(" {kind} ")));
    fingerprint(line.unwrap_or_default()).unwrap_or_default()
}

fn unguessable() -> String {
    let random = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}

fn signed_in(log: &str) -> bool {
    log.lines().any(|l| l.starts_with("Authenticated to "))
}

fn fingerprint(text: &str) -> Option<String> {
    let word = text.split_whitespace().find(|w| w.starts_with("SHA256:"))?;
    Some(word.trim_end_matches('.').to_owned())
}

/// Kind and fingerprint of the server's new key.
fn changed_key(log: &str) -> Option<(String, String)> {
    let (_, warning) = log.split_once("REMOTE HOST IDENTIFICATION HAS CHANGED")?;
    let (_, rest) = warning.split_once("The fingerprint for the ")?;
    Some((
        rest.split_whitespace().next()?.to_owned(),
        fingerprint(rest)?,
    ))
}

fn failure(log: &str, with_key: bool) -> Failure {
    let usual = [
        "Authenticated ",
        "Transferred: ",
        "Bytes per second: ",
        "Warning: Permanently added ",
    ];
    let mut lines = log.lines().map(str::trim).filter(|l| !l.is_empty());
    let lines = lines
        .by_ref()
        .filter(|l| !usual.iter().any(|u| l.starts_with(u)));
    let lines: Vec<&str> = lines.collect();
    let last = lines.last().copied().unwrap_or_default();
    // An unreadable key file is the reason, and the refusal after it only the result.
    let key = lines.iter().find(|l| {
        l.contains("not accessible: ")
            || l.starts_with("Load key ") && !l.contains("incorrect passphrase")
    });
    // "Permission denied (publickey)." names what the server accepts.
    let (_, accepted) = last.split_once("Permission denied").unwrap_or_default();
    let no_password = !with_key
        && accepted.contains('(')
        && !["password", "keyboard-interactive"]
            .iter()
            .any(|m| accepted.contains(m));
    let bad_login = key.is_none() && !no_password && last.contains("Permission denied");
    let silent = ["timed out", "refused", "unreachable", "No route to host"];
    Failure {
        bad_login,
        wrong_password: false,
        no_password,
        unreachable: !signed_in(log) && silent.iter().any(|s| last.ends_with(s)),
        no_ssh: false,
        port: None,
        // What it says when the server gave up while the user was answering a question.
        text: match last {
            _ if last.ends_with("Unknown error") => String::new(),
            _ => (*key.unwrap_or(&last)).to_owned(),
        },
    }
}

fn create_pipe(name: &str) -> io::Result<File> {
    // Windows' default rights: only this user, and not from a sandbox. Never from another computer.
    // SAFETY: plain values. The returned handle is new and belongs to the File from here on.
    unsafe {
        let handle = CreateNamedPipeW(
            &HSTRING::from(name),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            None,
        );
        if handle.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle.0))
    }
}

/// The saved password, and whether ssh.exe got any password at all.
#[derive(Default)]
struct Password {
    saved: Mutex<Zeroizing<Vec<u16>>>,
    used: AtomicBool,
}

#[derive(Debug, PartialEq)]
enum Answer {
    Yes,
    Text(Zeroizing<Vec<u16>>),
    /// ssh.exe goes on without.
    Refuse,
    /// The user cancelled.
    Cancel,
}

/// Answers the questions of one connection.
struct Helper {
    user: String,
    host: String,
    password: Arc<Password>,
    /// The fingerprint that the user just accepted instead of the old one.
    trusted: Option<String>,
    ask: Ask,
    shared: Shared,
    done: Arc<AtomicBool>,
}

impl Helper {
    fn listen(mut self, mut pipe: File) {
        while !self.done.load(Relaxed) {
            let handle = HANDLE(pipe.as_raw_handle());
            // SAFETY: a pipe of our own. An error means that the other side is already there or gone.
            let _ = unsafe { ConnectNamedPipe(handle, None) };
            if self.done.load(Relaxed) {
                return;
            }
            let mut question = Vec::new();
            let _ = BufReader::new(&pipe).read_until(0, &mut question);
            if question.pop() == Some(0) {
                let question = String::from_utf8_lossy(&question).into_owned();
                // An empty reply refuses.
                let mut reply = Zeroizing::new(Vec::new());
                match self.answer(&question) {
                    Answer::Yes => reply.extend(b"+yes"),
                    Answer::Text(text) => {
                        self.password.used.store(true, Relaxed);
                        reply = utf8(&text);
                    }
                    Answer::Refuse => {}
                    Answer::Cancel => {
                        let mut wanted = lock(&self.shared);
                        wanted.close = true;
                        post(wanted.window, WM_SYNC, 0);
                    }
                }
                reply.push(0);
                let _ = pipe.write_all(&reply);
                let _ = pipe.flush();
                // Waits until the other side has read everything.
                let _ = pipe.sync_all();
            }
            // SAFETY: as above.
            let _ = unsafe { DisconnectNamedPipe(handle) };
        }
    }

    /// The password goes only to questions that ssh.exe itself asks for this user and server, and
    /// only once. A server can write the text after "(user@host) ", but nothing before it.
    fn answer(&mut self, question: &str) -> Answer {
        let from_user = |answer: Option<Zeroizing<Vec<u16>>>| match answer {
            Some(text) => Answer::Text(text),
            None => Answer::Cancel,
        };
        if question.starts_with("The authenticity of host ") {
            let Some(fingerprint) = fingerprint(question) else {
                return Answer::Refuse;
            };
            if self.trusted.as_ref() == Some(&fingerprint) {
                return Answer::Yes;
            }
            let kind = question.split(" key fingerprint is").next();
            let kind = kind.and_then(|t| t.split_whitespace().last());
            let kind = kind.unwrap_or_default().to_owned();
            let answer = (self.ask)(Question::NewServer { kind, fingerprint });
            return answer.map_or(Answer::Cancel, |_| Answer::Yes);
        }
        if question.starts_with("Enter passphrase for key ") {
            return from_user((self.ask)(Question::Passphrase));
        }
        // ssh.exe writes the host in small letters, and shortens both the same way.
        let (user, host) = (&self.user, self.host.to_ascii_lowercase());
        let password = question == format!("{user:.30}@{host:.128}'s password: ");
        let Some(text) = (password.then_some("Password"))
            .or_else(|| question.strip_prefix(&format!("({user}@{host}) ")))
        else {
            return Answer::Refuse;
        };
        let asks_password = ["passw", "passord"]
            .iter()
            .any(|w| text.to_lowercase().contains(w));
        if asks_password {
            let mut saved = self
                .password
                .saved
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let password = std::mem::take(&mut *saved);
            if !password.is_empty() {
                return Answer::Text(password);
            }
        }
        from_user((self.ask)(Question::Text(text.trim().to_owned())))
    }
}

/// "+" and the text, without leaving a copy behind.
fn utf8(text: &[u16]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(3 * text.len() + 2));
    out.push(b'+');
    for c in char::decode_utf16(text.iter().copied()) {
        let mut buffer = [0; 4];
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
        buffer.zeroize();
    }
    out
}

/// When ssh.exe started this process to ask a question: passes it on and prints the answer.
/// Returns whether there was one, or `None` in every other process.
pub fn askpass() -> Option<bool> {
    let pipe = std::env::var_os(PIPE)?;
    let ask = || -> io::Result<Zeroizing<Vec<u8>>> {
        let mut pipe = OpenOptions::new().read(true).write(true).open(pipe)?;
        let question = std::env::args_os().nth(1).unwrap_or_default();
        pipe.write_all(question.to_string_lossy().as_bytes())?;
        pipe.write_all(&[0])?;
        let mut answer = Zeroizing::new(Vec::with_capacity(4096));
        let mut byte = [0];
        while pipe.read(&mut byte)? == 1 && byte != [0] {
            answer.push(byte[0]);
        }
        Ok(answer)
    };
    let answer = ask().unwrap_or_default();
    let Some(text) = answer.strip_prefix(b"+") else {
        return Some(false);
    };
    let mut out = io::stdout().lock();
    Some(
        out.write_all(text)
            .and_then(|()| out.write_all(b"\n"))
            .is_ok(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Zeroizing<Vec<u16>> {
        Zeroizing::new(text.encode_utf16().collect())
    }

    /// Answers every question with "typed", and remembers them.
    fn helper() -> (Helper, Arc<Mutex<Vec<Question>>>) {
        let asked: Arc<Mutex<Vec<Question>>> = Arc::default();
        let list = asked.clone();
        let helper = Helper {
            user: "ola".into(),
            host: "Srv".into(),
            password: Arc::new(Password {
                saved: Mutex::new(wide("secret")),
                ..Default::default()
            }),
            trusted: None,
            ask: Arc::new(move |q| {
                list.lock().unwrap().push(q);
                Some(wide("typed"))
            }),
            shared: Shared::default(),
            done: Arc::default(),
        };
        (helper, asked)
    }

    #[test]
    fn the_password_answers_only_its_own_question_and_only_once() {
        let (mut h, asked) = helper();
        for other in [
            "eve@srv's password: ",
            "ola@evil's password: ",
            "ola@srv's password: x",
            "Password: ",
            "(ola@evil) Password: ",
        ] {
            assert_eq!(h.answer(other), Answer::Refuse, "{other}");
        }
        assert_eq!(h.answer("(ola@srv) Code: "), Answer::Text(wide("typed")));
        assert_eq!(
            h.answer("ola@srv's password: "),
            Answer::Text(wide("secret"))
        );
        assert_eq!(
            h.answer("ola@srv's password: "),
            Answer::Text(wide("typed"))
        );
        let text = |t: &str| Question::Text(t.into());
        assert_eq!(*asked.lock().unwrap(), [text("Code:"), text("Password")]);

        let (mut h, _) = helper();
        assert_eq!(
            h.answer("(ola@srv) Password: "),
            Answer::Text(wide("secret"))
        );
    }

    #[test]
    fn an_unknown_server_is_never_trusted_without_asking() {
        let question = "The authenticity of host 'srv (10.0.0.1)' can't be established.\n\
            ED25519 key fingerprint is SHA256:abc+/9.\nThis key is not known by any other names\n\
            Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        let (mut h, asked) = helper();
        assert_eq!(h.answer(question), Answer::Yes);
        let expected = Question::NewServer {
            kind: "ED25519".into(),
            fingerprint: "SHA256:abc+/9".into(),
        };
        assert_eq!(*asked.lock().unwrap(), [expected]);
        h.ask = Arc::new(|_| None);
        assert_eq!(h.answer(question), Answer::Cancel);
        h.trusted = Some("SHA256:other".into());
        assert_eq!(h.answer(question), Answer::Cancel);
        h.trusted = Some("SHA256:abc+/9".into());
        assert_eq!(h.answer(question), Answer::Yes);
    }

    #[test]
    fn reads_why_ssh_failed() {
        let f = failure(
            "ola@srv: Permission denied (publickey,password).\r\n",
            false,
        );
        assert!(f.bad_login && !f.unreachable);
        // The server takes no passwords, so the saved one may be right.
        let refused = "ola@srv: Permission denied (publickey).\r\n";
        let f = failure(refused, false);
        assert!(f.no_password && !f.bad_login);
        let f = failure(refused, true);
        assert!(f.bad_login && !f.no_password);
        let f = failure(
            "banner exchange: Connection to UNKNOWN port -1: Connection refused\r\n",
            false,
        );
        assert!(!f.bad_login && f.unreachable);
        let f = failure(
            "Load key \"C:/k.ppk\": invalid format\r\nola@srv: Permission denied (publickey).\r\n",
            true,
        );
        assert_eq!(
            (f.bad_login, f.text.as_str()),
            (false, "Load key \"C:/k.ppk\": invalid format")
        );
        let f = failure(
            "Authenticated to srv ([1.2.3.4]:22) using \"password\".\nTransferred: sent 1, received 2 bytes\n",
            false,
        );
        assert_eq!(f, Failure::default());
        let f = failure(
            "ssh_dispatch_run_fatal: Connection to 1.2.3.4 port 22: Unknown error\r\n",
            true,
        );
        assert_eq!(f, Failure::default());
        let changed = "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\r\n\
            The fingerprint for the ED25519 key sent by the remote host is\r\nSHA256:new.\r\n";
        assert_eq!(
            changed_key(changed),
            Some(("ED25519".into(), "SHA256:new".into()))
        );
        assert_eq!(changed_key("ola@srv: Permission denied"), None);
    }

    #[test]
    fn needs_ssh_8_4() {
        for (version, enough) in [
            ("OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2", true),
            ("OpenSSH_for_Windows_8.4p1, LibreSSL", true),
            (
                "OpenSSH_for_Windows_10.0p2 Win32-OpenSSH-GitHub, LibreSSL",
                true,
            ),
            ("OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2", false),
            ("", false),
        ] {
            assert_eq!(new_enough(version), enough, "{version}");
        }
    }
}
