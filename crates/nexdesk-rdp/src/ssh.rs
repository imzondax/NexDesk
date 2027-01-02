// NexDesk, ZNDX Software
//! SSH through Windows' own ssh.exe. Its questions come back to NexDesk through SSH_ASKPASS: ssh.exe
//! starts nexdesk.exe with the question, and that copy passes it on through a named pipe.
use crate::mstscax::{Session, Shared, WM_SYNC, lock, post};
use crate::remote::{Trouble, talk};
use crate::terminal::{self, Source};
use crate::{Bounds, Event, Failure, Gateway, RdpSession};
use alacritty_terminal::tty;
use std::collections::hash_map::RandomState;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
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
    /// A server to go through. Takes the same kind of login: the key file, or a password.
    pub jump: Option<Gateway>,
    /// What the terminal shows also goes here.
    pub log: Option<File>,
}

/// What only the user can answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Nobody has trusted this server's key yet. Any answer trusts it.
    NewServer {
        host: String,
        kind: String,
        fingerprint: String,
    },
    /// The server has another key than the trusted one. Any answer replaces it.
    ChangedKey {
        host: String,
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
    let hops = hops(&mut target);
    let failed = |log: &str, hop: &Hop| failed(&target, &hops, log, hop);
    let mut trusted = None;
    loop {
        let log = std::env::temp_dir().join(format!("nexdesk-{}.log", unguessable()));
        // ssh.exe makes this file when it is signed in. Nobody can read its log until it ends.
        let marker = log.with_extension("in");
        let ended = connect(
            parent, &target, &hops, shared, ask, on_event, &ssh, &log, &marker, &trusted,
        );
        let (text, jump_text) = (take_log(&log), take_log(&jump_log(&log)));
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
        // The jump host says more than the connection through it, which only sees a closed door.
        let (text, hop) = match hops.get(1) {
            Some(jump) if !signed_in(&jump_text) => (jump_text, jump),
            Some(_) if let Some(refused) = not_forwarded(&jump_text) => return Some(refused),
            _ => (text, &hops[0]),
        };
        match replaced_key(&target, hop, &text, shared, ask) {
            Replaced::Yes(key) => trusted = Some(key),
            Replaced::Cancelled => return None,
            Replaced::No => return Some(failed(&text, hop)),
        }
    }
}

enum Replaced {
    /// The server and the fingerprint that the user accepts from now on.
    Yes((String, String)),
    /// The key was not the problem, or the old one is still there.
    No,
    Cancelled,
}

/// Asks the user about a server that came with another key than the trusted one.
fn replaced_key(target: &SshTarget, hop: &Hop, log: &str, shared: &Shared, ask: &Ask) -> Replaced {
    let Some((kind, new)) = changed_key(log) else {
        return Replaced::No;
    };
    let name = hop.name.clone();
    let question = Question::ChangedKey {
        host: name.clone(),
        old: trusted_key(&target.known_hosts, &name, &kind),
        kind,
        new: new.clone(),
    };
    if ask(question).is_none() {
        return Replaced::Cancelled;
    }
    let removed = keygen()
        .args(["-R", &name, "-f"])
        .arg(&target.known_hosts)
        .status();
    if lock(shared).close || !removed.is_ok_and(|s| s.success()) {
        return Replaced::No;
    }
    Replaced::Yes((name, new))
}

/// Windows stops the program when NexDesk ends, also after a crash. Otherwise the port stays open.
fn end_with_this_process(program: &Child) -> io::Result<()> {
    static JOB: OnceLock<Option<usize>> = OnceLock::new();
    let job = *JOB.get_or_init(|| {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the limits are a live local variable of the size given. The handle is never
        // closed here, because that would stop the programs.
        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let size = size_of_val(&limits) as u32;
            let limits = (&raw const limits).cast();
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, limits, size).ok()?;
            Some(job.0 as usize)
        }
    });
    let job = HANDLE(job.ok_or_else(io::Error::last_os_error)? as *mut _);
    // SAFETY: both handles are open.
    Ok(unsafe { AssignProcessToJobObject(job, HANDLE(program.as_raw_handle())) }?)
}

/// A port on this computer that leads to a server through an SSH jump host. Closes when dropped.
pub(crate) struct Tunnel {
    program: Child,
    log: PathBuf,
    _questions: Questions,
}

impl Tunnel {
    /// Connects to the jump host, and returns when the port is open. The error is `None` when the
    /// user cancelled. Blocks.
    pub fn open(
        mut jump: SshTarget,
        local: &str,
        server: (&str, u16),
        shared: &Shared,
        ask: &Ask,
    ) -> Result<(Self, u16), Option<Failure>> {
        let other = |e: io::Error| {
            Some(Failure {
                text: e.to_string(),
                ..Default::default()
            })
        };
        let Some(ssh) = installed() else {
            return Err(Some(Failure {
                no_ssh: true,
                ..Default::default()
            }));
        };
        let hops = hops(&mut jump);
        let mut trusted = None;
        loop {
            let free = std::net::TcpListener::bind((local, 0)).map_err(other)?;
            let port = free.local_addr().map_err(other)?.port();
            drop(free);
            let log = std::env::temp_dir().join(format!("nexdesk-{}.log", unguessable()));
            // ssh.exe makes this file when it is signed in and has opened the port.
            let marker = log.with_extension("in");
            let questions = questions(&jump, &hops, shared, ask, &trusted).map_err(other)?;
            let mut program = Command::new(&ssh);
            program
                .args(["-N", "-o", "ExitOnForwardFailure=yes", "-L"])
                .arg(format!("{local}:{port}:[{}]:{}", server.0, server.1))
                .args(arguments(&ssh, &jump, &log, Some(&marker)))
                .envs(questions.env.iter().map(|(k, v)| (*k, v)))
                .creation_flags(CREATE_NO_WINDOW.0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut tunnel = Self {
                program: program.spawn().map_err(other)?,
                log,
                _questions: questions,
            };
            end_with_this_process(&tunnel.program).map_err(other)?;
            let ended = loop {
                if marker.exists() {
                    break false;
                }
                if lock(shared).close {
                    return Err(None);
                }
                if tunnel.program.try_wait().map_err(other)?.is_some() {
                    break true;
                }
                std::thread::sleep(Duration::from_millis(30));
            };
            let _ = std::fs::remove_file(&marker);
            if !ended {
                return Ok((tunnel, port));
            }
            let text = take_log(&tunnel.log);
            match replaced_key(&jump, &hops[0], &text, shared, ask) {
                Replaced::Yes(key) => trusted = Some(key),
                Replaced::Cancelled => return Err(None),
                Replaced::No => {
                    return Err(Some(Failure {
                        gateway: true,
                        ..failed(&jump, &hops, &text, &hops[0])
                    }));
                }
            }
        }
    }

    /// Closes the tunnel, and tells why the jump host could not reach the server, if that happened.
    pub fn close(mut self) -> Option<Failure> {
        self.stop();
        not_forwarded(&take_log(&self.log))
    }

    fn stop(&mut self) {
        // Fails when it has already ended.
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_file(&self.log);
    }
}

/// The server and the jump host, with the passwords from the target.
fn hops(target: &mut SshTarget) -> Vec<Hop> {
    // Shared, because a changed key ends the first attempt before anyone asks for the password.
    let hop = |host: &str, port, user: &str, password| Hop {
        user: user.to_owned(),
        host: host.to_owned(),
        name: server_name(host, port),
        password: Arc::new(Password {
            saved: Mutex::new(password),
            ..Default::default()
        }),
    };
    let password = std::mem::take(&mut target.password);
    let mut hops = vec![hop(&target.host, target.port, &target.username, password)];
    if let Some(jump) = &mut target.jump {
        let password = std::mem::take(&mut jump.password);
        hops.push(hop(&jump.host, jump.port, &jump.username, password));
    }
    hops
}

fn failed(target: &SshTarget, hops: &[Hop], log: &str, hop: &Hop) -> Failure {
    let mut failure = failure(log, !target.key_file.is_empty());
    // ssh.exe asks for a key's password only after the server has accepted the key.
    failure.wrong_password = failure.bad_login && hop.password.used.load(Relaxed);
    failure.gateway = hop.name != hops[0].name;
    failure
}

/// What ssh.exe wrote in its log, which is deleted.
fn take_log(log: &Path) -> String {
    let text = std::fs::read(log);
    let _ = std::fs::remove_file(log);
    text.map_or(String::new(), |b| String::from_utf8_lossy(&b).into_owned())
}

/// Runs a command on the server without a terminal. Asks the user nothing: a server whose key is not approved yet is refused. Blocks.
pub(crate) fn command(
    mut target: SshTarget,
    passphrase: Option<Zeroizing<Vec<u16>>>,
    command: &str,
    conversation: impl FnOnce(ChildStdin, &mut dyn BufRead) -> io::Result<()>,
) -> Result<(), Trouble> {
    let ssh = installed().ok_or(Trouble::NoSsh)?;
    let other = |e: io::Error| Trouble::Other(e.to_string());
    let hops = hops(&mut target);
    let new_key = Arc::new(AtomicBool::new(false));
    let asked = new_key.clone();
    let ask: Ask = Arc::new(move |question| match question {
        Question::Passphrase => passphrase.clone(),
        question => {
            asked.fetch_or(matches!(question, Question::NewServer { .. }), Relaxed);
            None
        }
    });
    let log = std::env::temp_dir().join(format!("nexdesk-{}.log", unguessable()));
    let exit = {
        let questions =
            questions(&target, &hops, &Shared::default(), &ask, &None).map_err(other)?;
        let mut program = Command::new(&ssh);
        program
            .args(arguments(&ssh, &target, &log, None))
            .arg(command);
        program.envs(questions.env.iter().map(|(k, v)| (*k, v)));
        talk(&mut program, conversation)
    };
    let (text, jump_text) = (take_log(&log), take_log(&jump_log(&log)));
    if signed_in(&text) && exit.map_err(other)? != Some(255) {
        return Ok(());
    }
    if new_key.load(Relaxed) {
        return Err(Trouble::NewKey);
    }
    let failure = match hops.get(1) {
        Some(jump) if !signed_in(&jump_text) => match changed_key(&jump_text) {
            Some(_) => return Err(Trouble::ChangedKey),
            None => failed(&target, &hops, &jump_text, jump),
        },
        Some(_) if let Some(refused) = not_forwarded(&jump_text) => refused,
        _ if changed_key(&text).is_some() => return Err(Trouble::ChangedKey),
        _ => failed(&target, &hops, &text, &hops[0]),
    };
    Err(match failure {
        f if f.bad_login => Trouble::Refused {
            gateway: f.gateway,
            wrong_password: f.wrong_password,
        },
        f if f.unreachable => Trouble::Unreachable,
        f => Trouble::Other(f.text),
    })
}

/// Answers what ssh.exe asks, until it is dropped.
struct Questions {
    env: [(&'static str, String); 3],
    done: Arc<AtomicBool>,
}

impl Drop for Questions {
    fn drop(&mut self) {
        self.done.store(true, Relaxed);
        // Wakes the helper, so it ends.
        let _ = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.env[2].1);
    }
}

fn questions(
    target: &SshTarget,
    hops: &[Hop],
    shared: &Shared,
    ask: &Ask,
    trusted: &Option<(String, String)>,
) -> io::Result<Questions> {
    if let Some(folder) = target.known_hosts.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let helper = Helper {
        hops: hops.to_vec(),
        trusted: trusted.clone(),
        ask: ask.clone(),
        shared: shared.clone(),
        done: Arc::default(),
    };
    let done = helper.done.clone();
    let pipe = format!(r"\\.\pipe\nexdesk-{}", unguessable());
    let program = std::env::current_exe()?;
    let server = create_pipe(&pipe)?;
    std::thread::spawn(move || helper.listen(server));
    let env = [
        ("SSH_ASKPASS", program.to_string_lossy().into_owned()),
        ("SSH_ASKPASS_REQUIRE", "force".into()),
        (PIPE, pipe),
    ];
    Ok(Questions { env, done })
}

#[allow(clippy::too_many_arguments)]
fn connect(
    parent: isize,
    target: &SshTarget,
    hops: &[Hop],
    shared: &Shared,
    ask: &Ask,
    on_event: &Rc<dyn Fn(Event)>,
    ssh: &Path,
    log: &Path,
    marker: &Path,
    trusted: &Option<(String, String)>,
) -> io::Result<Option<i32>> {
    let questions = questions(target, hops, shared, ask, trusted)?;
    let env = questions
        .env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()));
    let options = tty::Options {
        shell: Some(tty::Shell::new(
            ssh.to_string_lossy().into_owned(),
            arguments(ssh, target, log, Some(marker)),
        )),
        env: env.collect(),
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
    let copy = target.log.as_ref().map(File::try_clone).transpose()?;
    terminal::run(
        parent,
        shared,
        Source::Program(&options),
        copy,
        Box::new(tick),
    )
}

/// ssh.exe replaces %-codes in paths, and a backslash means something else inside quotes.
fn for_ssh(path: &str) -> String {
    path.replace('\\', "/").replace('%', "%%")
}

fn jump_log(log: &Path) -> PathBuf {
    log.with_extension("jump")
}

fn arguments(ssh: &Path, target: &SshTarget, log: &Path, marker: Option<&Path>) -> Vec<String> {
    let mut list = options(target, log);
    let mut option = |text: String| list.extend(["-o".into(), text]);
    if let Some(marker) = marker {
        option("PermitLocalCommand=yes".into());
        let marker = for_ssh(&marker.to_string_lossy());
        option(format!("LocalCommand=echo >\"{marker}\""));
    }
    if let Some(jump) = &target.jump {
        // Not ssh.exe's own -J: that one reads and trusts another list of known servers.
        let mut command = vec![ssh.to_string_lossy().replace('\\', "/")];
        command.extend(options(target, &jump_log(log)));
        command.extend(["-W".into(), format!("[{}]:{}", target.host, target.port)]);
        command.extend(destination(&jump.host, jump.port, &jump.username));
        let command: Vec<String> = command.iter().map(|a| quoted(a)).collect();
        option(format!(
            "ProxyCommand={}",
            command.join(" ").replace('%', "%%")
        ));
    }
    list.extend(destination(&target.host, target.port, &target.username));
    list
}

fn destination(host: &str, port: u16, username: &str) -> [String; 6] {
    ["-p", &port.to_string(), "-l", username, "--", host].map(Into::into)
}

/// One argument in a command line, by the rules that Windows programs read it with.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in text.chars() {
        if c == '"' {
            out.extend(std::iter::repeat_n('\\', backslashes + 1));
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', backslashes));
    out.push('"');
    out
}

/// What the connections to the server and to the jump host have in common.
fn options(target: &SshTarget, log: &Path) -> Vec<String> {
    let mut list: Vec<String> = ["-F", "none", "-E"].map(Into::into).into();
    list.push(log.to_string_lossy().into_owned());
    let known = for_ssh(&target.known_hosts.to_string_lossy());
    let mut option = |text: String| list.extend(["-o".into(), text]);
    option(format!("UserKnownHostsFile=\"{known}\""));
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
        option(format!("IdentityFile=\"{}\"", for_ssh(&target.key_file)));
        option("IdentitiesOnly=yes".into());
        // shortcut: no password or code after the key, add it when a server asks for both.
        option("PreferredAuthentications=publickey".into());
    }
    list
}

pub(crate) fn system_folder() -> PathBuf {
    let mut folder = [0; 260];
    // SAFETY: fills a buffer of our own and returns how much of it was used.
    let length = unsafe { GetSystemDirectoryW(Some(&mut folder)) } as usize;
    let folder = String::from_utf16_lossy(&folder[..length.min(260)]);
    folder.into()
}

fn system_tool(name: &str) -> PathBuf {
    system_folder().join("OpenSSH").join(name)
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
fn server_name(host: &str, port: u16) -> String {
    let host = host.to_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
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

/// Why the jump host, which let the user in, did not open the way to the server.
fn not_forwarded(jump_log: &str) -> Option<Failure> {
    let (_, reason) = jump_log.split_once("open failed: ")?;
    Some(Failure {
        unreachable: reason.starts_with("connect failed"),
        text: reason.lines().next().unwrap_or_default().trim().to_owned(),
        ..Default::default()
    })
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
        gateway: false,
        bad_login,
        wrong_password: false,
        no_password,
        ended: false,
        dropped: false,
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

/// The server, or the jump host on the way to it.
#[derive(Clone)]
struct Hop {
    user: String,
    host: String,
    /// As ssh.exe writes it in the list of known servers.
    name: String,
    password: Arc<Password>,
}

/// Answers the questions of one connection.
struct Helper {
    /// The server comes first.
    hops: Vec<Hop>,
    /// The server and the fingerprint that the user just accepted instead of the old one.
    trusted: Option<(String, String)>,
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
                    Answer::Text(text) => reply = utf8(&text),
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
        if let Some(rest) = question.strip_prefix("The authenticity of host '") {
            let Some(fingerprint) = fingerprint(question) else {
                return Answer::Refuse;
            };
            // "srv (10.0.0.1)' can't be established."
            let host = rest
                .split([' ', '\''])
                .next()
                .unwrap_or_default()
                .to_owned();
            let asked = (host, fingerprint);
            if self.trusted.as_ref() == Some(&asked) {
                return Answer::Yes;
            }
            let (host, fingerprint) = asked;
            let kind = question.split(" key fingerprint is").next();
            let kind = kind.and_then(|t| t.split_whitespace().last());
            let kind = kind.unwrap_or_default().to_owned();
            let answer = (self.ask)(Question::NewServer {
                host,
                kind,
                fingerprint,
            });
            return answer.map_or(Answer::Cancel, |_| Answer::Yes);
        }
        if question.starts_with("Enter passphrase for key ") {
            let answer = from_user((self.ask)(Question::Passphrase));
            if matches!(answer, Answer::Text(_)) {
                // The same key opens both.
                let used = self.hops.iter().map(|hop| &hop.password.used);
                used.for_each(|used| used.store(true, Relaxed));
            }
            return answer;
        }
        // ssh.exe writes the host in small letters, and shortens both the same way.
        let asked_by = self.hops.iter().find_map(|hop| {
            let (user, host) = (&hop.user, hop.host.to_ascii_lowercase());
            let password = question == format!("{user:.30}@{host:.128}'s password: ");
            let text = (password.then_some("Password"))
                .or_else(|| question.strip_prefix(&format!("({user}@{host}) ")))?;
            Some((hop, text))
        });
        let Some((hop, text)) = asked_by else {
            return Answer::Refuse;
        };
        let asks_password = ["passw", "passord"]
            .iter()
            .any(|w| text.to_lowercase().contains(w));
        if asks_password {
            let mut saved = hop
                .password
                .saved
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let password = std::mem::take(&mut *saved);
            if !password.is_empty() {
                hop.password.used.store(true, Relaxed);
                return Answer::Text(password);
            }
        }
        let text = match self.hops.len() {
            1 => text.trim().to_owned(),
            // Tells the user which of the two asks.
            _ => format!("{}: {}", hop.name, text.trim()),
        };
        let answer = from_user((self.ask)(Question::Text(text)));
        if matches!(answer, Answer::Text(_)) {
            hop.password.used.store(true, Relaxed);
        }
        answer
    }
}

/// "+" and the text, without leaving a copy behind.
pub(crate) fn utf8(text: &[u16]) -> Zeroizing<Vec<u8>> {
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
        let hop = |user: &str, host: &str, password| Hop {
            user: user.into(),
            host: host.into(),
            name: server_name(host, 22),
            password: Arc::new(Password {
                saved: Mutex::new(wide(password)),
                ..Default::default()
            }),
        };
        let helper = Helper {
            hops: vec![hop("ola", "Srv", "secret"), hop("kari", "jump", "other")],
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
        assert_eq!(
            *asked.lock().unwrap(),
            [text("srv: Code:"), text("srv: Password")]
        );
        // The jump host has its own password, and never gets that of the server.
        assert_eq!(h.answer("ola@jump's password: "), Answer::Refuse);
        assert_eq!(h.answer("kari@srv's password: "), Answer::Refuse);
        assert_eq!(
            h.answer("kari@jump's password: "),
            Answer::Text(wide("other"))
        );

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
            host: "srv".into(),
            kind: "ED25519".into(),
            fingerprint: "SHA256:abc+/9".into(),
        };
        assert_eq!(*asked.lock().unwrap(), [expected]);
        h.ask = Arc::new(|_| None);
        assert_eq!(h.answer(question), Answer::Cancel);
        h.trusted = Some(("srv".into(), "SHA256:other".into()));
        assert_eq!(h.answer(question), Answer::Cancel);
        h.trusted = Some(("jump".into(), "SHA256:abc+/9".into()));
        assert_eq!(h.answer(question), Answer::Cancel);
        h.trusted = Some(("srv".into(), "SHA256:abc+/9".into()));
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
        let f = not_forwarded(
            "channel 0: open failed: connect failed: Connection refused\r\nstdio forwarding failed\r\n",
        );
        assert!(f.is_some_and(|f| f.unreachable && f.text == "connect failed: Connection refused"));
    }

    #[test]
    fn the_way_through_a_jump_host_survives_odd_names() {
        assert_eq!(quoted(r#"a\b "c\" d\"#), r#""a\b \"c\\\" d\\""#);
        let target = SshTarget {
            host: "srv".into(),
            port: 22,
            username: r"KG\ola".into(),
            password: Zeroizing::default(),
            key_file: String::new(),
            known_hosts: r"C:\100% æ\known".into(),
            jump: Some(Gateway {
                host: "jump".into(),
                port: 2222,
                username: "kari".into(),
                password: Zeroizing::default(),
            }),
            log: None,
        };
        let list = arguments(
            Path::new(r"C:\ssh.exe"),
            &target,
            Path::new("l.log"),
            Some(Path::new("m")),
        );
        let proxy = list.iter().find_map(|a| a.strip_prefix("ProxyCommand="));
        let proxy = proxy.unwrap();
        assert!(proxy.starts_with(r#""C:/ssh.exe" "-F" "none" "-E" "l.jump" "#));
        assert!(proxy.contains(r#""UserKnownHostsFile=\"C:/100%%%% æ/known\"""#));
        assert!(proxy.ends_with(r#""-W" "[srv]:22" "-p" "2222" "-l" "kari" "--" "jump""#));
        // Only the connection to the server itself tells that the user is signed in.
        assert!(!proxy.contains("LocalCommand"));
    }

    #[test]
    fn a_tunnel_tells_that_the_jump_host_does_not_answer() {
        let folder = std::env::temp_dir().join(format!("nexdesk-tunnel-{}", std::process::id()));
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let jump = SshTarget {
            host: "127.0.0.1".into(),
            port,
            username: "nobody".into(),
            password: wide("x"),
            key_file: String::new(),
            known_hosts: folder.join("known_hosts"),
            jump: None,
            log: None,
        };
        let ask: Ask = Arc::new(|_| None);
        let result = Tunnel::open(jump, "127.64.0.1", ("srv", 3389), &Shared::default(), &ask);
        let _ = std::fs::remove_dir_all(folder);
        let failure = result.err().unwrap().unwrap();
        assert!(failure.gateway && failure.unreachable, "{failure:?}");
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
