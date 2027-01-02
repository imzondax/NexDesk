// NexDesk, ZNDX Software
//! Telnet, Rlogin, raw network connections and serial ports. NexDesk talks to these itself.
use crate::mstscax::{Session, Shared, lock};
use crate::terminal::{self, Input, Screen, Source};
use crate::{Bounds, Event, Failure, PortProblem, RdpSession};
use alacritty_terminal::event::WindowSize;
use alacritty_terminal::event_loop::Msg;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, AsRawSocket, FromRawSocket};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use windows::Win32::Devices::Communication::*;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE};
use windows::Win32::Networking::WinSock::{self, *};
use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows::Win32::System::IO::CancelIoEx;
use windows::core::Owned;

/// How long each address of a server gets to answer.
const PATIENCE: Duration = Duration::from_secs(15);

pub enum Line {
    Telnet {
        host: String,
        port: u16,
    },
    Rlogin {
        host: String,
        port: u16,
        username: String,
    },
    Raw {
        host: String,
        port: u16,
    },
    Serial {
        /// Such as COM3.
        port: String,
        speed: u32,
        data_bits: u8,
        /// These three have the numbers of `nexdesk_core::Serial`.
        parity: u8,
        stop_bits: u8,
        flow: u8,
    },
}

enum Open {
    Network(TcpStream),
    Port(File),
}

/// Starts connecting and returns at once. Events arrive on another thread. `ended` is shown when the
/// other side has closed the connection and there still is something to read. What the terminal shows
/// also goes to `log`.
pub fn open_line(
    parent: isize,
    bounds: Bounds,
    line: Line,
    ended: String,
    log: Option<File>,
    on_event: Box<dyn Fn(Event) + Send>,
) -> Box<dyn RdpSession> {
    let (session, shared) = Session::new(bounds);
    std::thread::spawn(move || {
        let on_event: Rc<dyn Fn(Event)> = Rc::from(on_event as Box<dyn Fn(Event)>);
        let outcome = run(parent, line, ended, log, &shared, &on_event);
        on_event(Event::Closed(outcome));
    });
    Box::new(session)
}

fn run(
    parent: isize,
    line: Line,
    ended: String,
    log: Option<File>,
    shared: &Shared,
    on_event: &Rc<dyn Fn(Event)>,
) -> Option<Failure> {
    let kind = match &line {
        Line::Telnet { .. } => Kind::Telnet,
        Line::Rlogin { .. } => Kind::Rlogin,
        Line::Raw { .. } => Kind::Raw,
        Line::Serial { .. } => Kind::Serial,
    };
    // Opening can take long, also for a Bluetooth port, and the user may close the tab meanwhile.
    let (done, opened) = channel();
    std::thread::spawn(move || done.send(open(&line)));
    let open = loop {
        match opened.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(open)) => break open,
            Ok(Err(failure)) => return Some(failure),
            Err(RecvTimeoutError::Timeout) if lock(shared).close => return None,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Some(Failure::default()),
        }
    };
    let source = match open {
        Open::Network(stream) => network(stream, Protocol::new(kind), ended),
        Open::Port(port) => serial(port, Protocol::new(kind)),
    };
    let events = on_event.clone();
    let tick = move || {
        // Only a cable is safe from others on the network.
        let verified = kind == Kind::Serial;
        events(Event::Connected { verified });
        false
    };
    match terminal::run(parent, shared, source, log, Box::new(tick)) {
        Err(e) => Some(Failure {
            text: e.to_string(),
            ..Default::default()
        }),
        Ok(None | Some(0)) => None,
        Ok(Some(_)) => Some(Failure::default()),
    }
}

fn open(line: &Line) -> Result<Open, Failure> {
    match line {
        Line::Telnet { host, port } | Line::Raw { host, port } => {
            connect(host, *port, |a| TcpStream::connect_timeout(a, PATIENCE))
        }
        Line::Rlogin {
            host,
            port,
            username,
        } => connect(host, *port, |a| {
            let mut stream = from_low_port(a)?;
            stream.write_all(&rlogin_start(username))?;
            Ok(stream)
        }),
        Line::Serial { port, .. } => {
            let failed = |e: io::Error, port| Failure {
                port,
                text: e.to_string(),
                ..Default::default()
            };
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(format!(r"\\.\{port}"))
                .map_err(|e| {
                    let problem = match e.kind() {
                        ErrorKind::NotFound => Some(PortProblem::Missing),
                        ErrorKind::PermissionDenied => Some(PortProblem::InUse),
                        ErrorKind::TimedOut => Some(PortProblem::Silent),
                        _ => None,
                    };
                    failed(e, problem)
                })?;
            set_up(&file, line).map_err(|e| {
                let refused = e.code() == ERROR_INVALID_PARAMETER.to_hresult();
                failed(e.into(), refused.then_some(PortProblem::Settings))
            })?;
            Ok(Open::Port(file))
        }
    }
}

/// Tries each address of the server.
fn connect(
    host: &str,
    port: u16,
    open: impl Fn(&SocketAddr) -> io::Result<TcpStream>,
) -> Result<Open, Failure> {
    let try_all = || {
        let mut last = ErrorKind::HostUnreachable.into();
        for address in (host, port).to_socket_addrs()? {
            match open(&address) {
                Ok(stream) => {
                    stream.set_nodelay(true)?;
                    return Ok(Open::Network(stream));
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    };
    try_all().map_err(|e: io::Error| {
        let unreachable = matches!(
            e.kind(),
            ErrorKind::TimedOut
                | ErrorKind::ConnectionRefused
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
        );
        Failure {
            unreachable,
            text: e.to_string(),
            ..Default::default()
        }
    })
}

/// Connects from a port below 1024. Rlogin servers refuse all others.
fn from_low_port(address: &SocketAddr) -> io::Result<TcpStream> {
    let server = SOCKADDR_INET::from(*address);
    let size = size_of::<SOCKADDR_INET>() as i32;
    let mut last = ErrorKind::AddrInUse.into();
    for port in (512..1024).rev() {
        let own = SOCKADDR_INET::from(match address {
            SocketAddr::V4(_) => SocketAddr::from(([0; 4], port)),
            SocketAddr::V6(_) => SocketAddr::from(([0; 16], port)),
        });
        // SAFETY: the stream owns the new socket and closes it. Both addresses live through the
        // calls, and the size is that of the whole union, which has room for every kind.
        let bound = unsafe {
            let family = i32::from(own.si_family.0);
            let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
            let socket = WSASocketW(family, SOCK_STREAM.0, IPPROTO_TCP.0, None, 0, flags)?;
            let stream = TcpStream::from_raw_socket(socket.0 as u64);
            let bound = bind(socket, (&raw const own).cast(), size) == 0;
            if bound && WinSock::connect(socket, (&raw const server).cast(), size) == 0 {
                return Ok(stream);
            }
            // Before the socket closes, which would replace the error.
            last = io::Error::last_os_error();
            bound
        };
        // Another program, or an earlier connection to the same server, may have the port.
        if bound && last.kind() != ErrorKind::AddrInUse {
            break;
        }
    }
    Err(last)
}

/// The names of the user here and on the server, and the terminal with its speed. The first is not
/// the name in Windows, because the server has no need for it.
fn rlogin_start(username: &str) -> Vec<u8> {
    format!("\0{username}\0{username}\0xterm-256color/38400\0").into_bytes()
}

/// The byte that a server has sent beside the text, if any. Never waits.
fn urgent(stream: &TcpStream) -> Option<u8> {
    let socket = SOCKET(stream.as_raw_socket() as usize);
    let mut beside = FD_SET {
        fd_count: 1,
        ..Default::default()
    };
    beside.fd_array[0] = socket;
    let mut byte = [0];
    // SAFETY: the socket is open, and the set, the time and the buffer live through the calls.
    let found = unsafe {
        select(0, None, None, Some(&mut beside), Some(&TIMEVAL::default())) == 1
            && recv(socket, &mut byte, MSG_OOB) == 1
    };
    found.then_some(byte[0])
}

/// Fills in what the user chose. DTR and RTS are on unless they control the flow, because much
/// equipment stays silent without them.
fn settings(state: &mut DCB, line: &Line) {
    let Line::Serial {
        speed,
        data_bits,
        parity,
        stop_bits,
        flow,
        ..
    } = *line
    else {
        return;
    };
    const BINARY: u32 = 1;
    const PARITY: u32 = 1 << 1;
    const WAIT_FOR_CTS: u32 = 1 << 2;
    const WAIT_FOR_DSR: u32 = 1 << 3;
    const DTR_ON: u32 = 1 << 4;
    const DTR_FLOW: u32 = 2 << 4;
    const XON_OUT_AND_IN: u32 = 1 << 8 | 1 << 9;
    const RTS_ON: u32 = 1 << 12;
    const RTS_FLOW: u32 = 2 << 12;
    state.BaudRate = speed;
    state.ByteSize = data_bits;
    state.Parity = DCB_PARITY(parity);
    state.StopBits = DCB_STOP_BITS(stop_bits);
    state._bitfield = BINARY
        | if parity == 0 { 0 } else { PARITY }
        | match flow {
            1 => DTR_ON | RTS_ON | XON_OUT_AND_IN,
            2 => DTR_ON | WAIT_FOR_CTS | RTS_FLOW,
            3 => RTS_ON | WAIT_FOR_DSR | DTR_FLOW,
            _ => DTR_ON | RTS_ON,
        };
    (state.XonChar, state.XoffChar) = (0x11, 0x13);
}

fn set_up(port: &File, line: &Line) -> windows::core::Result<()> {
    let handle = HANDLE(port.as_raw_handle());
    let mut state = DCB {
        DCBlength: size_of::<DCB>() as u32,
        ..Default::default()
    };
    // A read returns what is there, or waits a moment for the first byte.
    let times = COMMTIMEOUTS {
        ReadIntervalTimeout: u32::MAX,
        ReadTotalTimeoutMultiplier: u32::MAX,
        ReadTotalTimeoutConstant: 20,
        WriteTotalTimeoutMultiplier: 0,
        WriteTotalTimeoutConstant: 200,
    };
    // SAFETY: the port is open, and both structs live through the calls.
    unsafe {
        GetCommState(handle, &mut state)?;
        settings(&mut state, line);
        SetCommState(handle, &state)?;
        SetCommTimeouts(handle, &times)
    }
}

fn network(stream: TcpStream, protocol: Protocol, ended: String) -> Source<'static> {
    let stream = Arc::new(stream);
    let (sender, messages) = channel();
    let socket = stream.clone();
    let input: Input = Arc::new(move |message| {
        if matches!(message, Msg::Shutdown) {
            // Here, because the thread that writes may be stuck in a server that does not read.
            hang_up(&socket);
        }
        let _ = sender.send(message);
    });
    let start = |screen, size| {
        std::thread::spawn(move || {
            let state = Mutex::new((protocol, screen));
            lock_state(&state).0.resize(size);
            std::thread::scope(|scope| {
                scope.spawn(|| write_network(&stream, &state, messages));
                read_network(&stream, &state, ended);
            });
        })
    };
    Source::Line {
        input,
        start: Box::new(start),
    }
}

fn hang_up(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
    // A read that has already begun would otherwise wait until the server hangs up too.
    // SAFETY: the socket is open, and this only stops what is under way on it.
    let _ = unsafe { CancelIoEx(HANDLE(stream.as_raw_socket() as *mut c_void), None) };
}

type State = Mutex<(Protocol, Screen)>;

fn lock_state(state: &State) -> MutexGuard<'_, (Protocol, Screen)> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_network(mut stream: &TcpStream, state: &State, messages: Receiver<Msg>) {
    for message in messages {
        let send = {
            let (protocol, screen) = &mut *lock_state(state);
            match message {
                Msg::Input(text) => protocol.typed(&text, screen),
                Msg::Resize(size) => protocol.resize(size),
                Msg::Shutdown => return,
            }
        };
        // The thread that reads finds out when the connection is gone.
        let _ = stream.write_all(&send);
    }
}

fn read_network(mut stream: &TcpStream, state: &State, ended: String) {
    let mut buffer = vec![0; 0x1_0000];
    let failed = loop {
        match stream.read(&mut buffer) {
            Ok(0) => break false,
            Ok(length) => {
                let reply = {
                    let (protocol, screen) = &mut *lock_state(state);
                    let (text, mut reply) = protocol.received(&buffer[..length]);
                    screen.show(&text);
                    if protocol.kind == Kind::Rlogin
                        && let Some(byte) = urgent(stream)
                    {
                        reply.extend(protocol.urgent(byte));
                    }
                    reply
                };
                let _ = stream.write_all(&reply);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break true,
        }
    };
    let (protocol, screen) = &mut *lock_state(state);
    protocol.closed = true;
    // Stays open when the answer may be all the user came for, or tells why they were not let in.
    if protocol.kind == Kind::Raw || !protocol.entered && protocol.wrote {
        screen.show(format!("\x1b[0m\r\n\x1b[2m{ended}\x1b[0m\r\n").as_bytes());
    } else {
        // A server that hangs up before the user has entered anything did not let them in.
        screen.end(if failed || !protocol.entered { -1 } else { 0 });
    }
}

fn serial(mut port: File, mut protocol: Protocol) -> Source<'static> {
    let (sender, messages) = channel();
    let input: Input = Arc::new(move |message| _ = sender.send(message));
    let start = move |mut screen: Screen, _: WindowSize| {
        std::thread::spawn(move || {
            let result = pump(&mut port, &mut protocol, &mut screen, &messages);
            // SAFETY: the port is open. Without this, closing it can wait for a device that does
            // not take the rest.
            let _ =
                unsafe { PurgeComm(HANDLE(port.as_raw_handle()), PURGE_TXABORT | PURGE_TXCLEAR) };
            if result.is_err() {
                screen.end(-1);
            }
        })
    };
    Source::Line {
        input,
        start: Box::new(start),
    }
}

/// Reads and writes in turn, because Windows does only one of them at a time on such a port.
fn pump(
    port: &mut (impl Read + Write),
    protocol: &mut Protocol,
    screen: &mut impl Echo,
    messages: &Receiver<Msg>,
) -> io::Result<()> {
    let mut buffer = [0; 4096];
    let mut waiting = Vec::new();
    loop {
        loop {
            match messages.try_recv() {
                Ok(Msg::Input(text)) => waiting.extend(protocol.typed(&text, screen)),
                Ok(Msg::Resize(_)) => {}
                Err(TryRecvError::Empty) => break,
                Ok(Msg::Shutdown) | Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if !waiting.is_empty() {
            // Less than everything when the device is not ready for more.
            let written = port.write(&waiting)?;
            waiting.drain(..written);
        }
        let length = port.read(&mut buffer)?;
        if length > 0 {
            screen.show(&buffer[..length]);
        }
    }
}

const SE: u8 = 240;
const SB: u8 = 250;
const WILL: u8 = 251;
const WONT: u8 = 252;
const DO: u8 = 253;
const DONT: u8 = 254;
const IAC: u8 = 255;

const ECHO: u8 = 1;
const NO_GO_AHEAD: u8 = 3;
const TERMINAL_TYPE: u8 = 24;
const WINDOW_SIZE: u8 = 31;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Serial,
    Telnet,
    Rlogin,
    Raw,
}

/// Where the user's own text is shown while the server does not send it back.
trait Echo {
    fn show(&mut self, text: &[u8]);
}

impl Echo for Screen {
    fn show(&mut self, text: &[u8]) {
        Screen::show(self, text);
    }
}

/// What goes over the line, apart from the text itself.
struct Protocol {
    kind: Kind,
    size: (u16, u16),
    /// The line that the user is typing, when nobody but NexDesk shows it.
    line: String,
    /// The user has pressed Enter.
    entered: bool,
    /// The other side has written something.
    wrote: bool,
    /// The other side is gone.
    closed: bool,
    /// The Rlogin server wants to know the size of the window.
    wants_size: bool,
    /// The start of a telnet command whose end has not arrived.
    command: Vec<u8>,
    /// Options that the server uses, and those that NexDesk uses.
    theirs: Vec<u8>,
    ours: Vec<u8>,
}

impl Protocol {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            size: (80, 24),
            line: String::new(),
            entered: false,
            wrote: false,
            closed: false,
            wants_size: false,
            command: Vec::new(),
            theirs: Vec::new(),
            ours: Vec::new(),
        }
    }

    /// Takes out the telnet commands. Returns the text to show and the answers to send.
    fn received(&mut self, data: &[u8]) -> (Vec<u8>, Vec<u8>) {
        if self.kind != Kind::Telnet {
            self.wrote |= data.iter().any(|b| *b > b' ');
            return (data.to_vec(), Vec::new());
        }
        let (mut text, mut reply) = (Vec::with_capacity(data.len()), Vec::new());
        for &byte in data {
            if self.command.is_empty() && byte != IAC {
                text.push(byte);
                continue;
            }
            self.command.push(byte);
            match self.command[..] {
                [_] | [_, WILL | WONT | DO | DONT | SB] => continue,
                [_, IAC] => text.push(IAC),
                [_, verb @ (WILL | WONT | DO | DONT), option] => {
                    self.negotiate(verb, option, &mut reply);
                }
                // 1 asks for the name of the terminal, and 0 is the answer.
                [_, SB, TERMINAL_TYPE, 1, IAC, SE] => {
                    reply.extend([IAC, SB, TERMINAL_TYPE, 0]);
                    reply.extend(b"xterm-256color");
                    reply.extend([IAC, SE]);
                }
                [_, SB, .., IAC, SE] => {}
                [_, SB, ..] => {
                    // Nothing that NexDesk understands is this long.
                    if self.command.len() > 1000 {
                        self.command.drain(2..999);
                    }
                    continue;
                }
                _ => {}
            }
            self.command.clear();
        }
        self.wrote |= text.iter().any(|b| *b > b' ');
        (text, reply)
    }

    /// Answers only what changes something. Otherwise both sides could go on for ever.
    fn negotiate(&mut self, verb: u8, option: u8, reply: &mut Vec<u8>) {
        let theirs = matches!(verb, WILL | WONT);
        let known: &[u8] = if theirs {
            &[ECHO, NO_GO_AHEAD]
        } else {
            &[NO_GO_AHEAD, TERMINAL_TYPE, WINDOW_SIZE]
        };
        let (yes, no) = if theirs { (DO, DONT) } else { (WILL, WONT) };
        let used = if theirs {
            &mut self.theirs
        } else {
            &mut self.ours
        };
        let on = used.contains(&option);
        match verb {
            WILL | DO if !known.contains(&option) => reply.extend([IAC, no, option]),
            WILL | DO if !on => {
                used.push(option);
                reply.extend([IAC, yes, option]);
                if !theirs && option == WINDOW_SIZE {
                    reply.extend(self.window_size());
                }
            }
            WONT | DONT if on => {
                used.retain(|&o| o != option);
                reply.extend([IAC, no, option]);
            }
            _ => {}
        }
    }

    /// What an Rlogin server sends beside the text. Only one of these needs an answer.
    fn urgent(&mut self, byte: u8) -> Vec<u8> {
        if byte != 0x80 {
            return Vec::new();
        }
        self.wants_size = true;
        self.rlogin_size()
    }

    fn rlogin_size(&self) -> Vec<u8> {
        let (columns, lines) = self.size;
        let numbers = [lines, columns, 0, 0].map(u16::to_be_bytes).concat();
        [b"\xff\xffss", &numbers[..]].concat()
    }

    fn window_size(&self) -> Vec<u8> {
        let mut command = vec![IAC, SB, WINDOW_SIZE];
        for byte in [self.size.0.to_be_bytes(), self.size.1.to_be_bytes()].concat() {
            command.push(byte);
            if byte == IAC {
                command.push(IAC);
            }
        }
        command.extend([IAC, SE]);
        command
    }

    /// Returns what to send.
    fn resize(&mut self, size: WindowSize) -> Vec<u8> {
        self.size = (size.num_cols, size.num_lines);
        if self.ours.contains(&WINDOW_SIZE) {
            self.window_size()
        } else if self.wants_size {
            self.rlogin_size()
        } else {
            Vec::new()
        }
    }

    /// Returns what to send. The text is UTF-8, which never contains the byte IAC.
    fn typed(&mut self, text: &[u8], echo: &mut impl Echo) -> Vec<u8> {
        if self.kind == Kind::Serial {
            return text.to_vec();
        }
        if self.closed {
            return Vec::new();
        }
        self.entered |= text.contains(&b'\r');
        if self.kind == Kind::Rlogin {
            return text.to_vec();
        }
        let text = String::from_utf8_lossy(text);
        if self.theirs.contains(&ECHO) {
            // The user may have begun this line before the server took over.
            let line = std::mem::take(&mut self.line);
            return (line + &text.replace('\r', "\r\n")).into_bytes();
        }
        // Arrow keys and the like mean nothing to a server that reads whole lines.
        if text.starts_with('\x1b') {
            return Vec::new();
        }
        let (mut send, mut shown) = (String::new(), String::new());
        for c in text.chars() {
            match c {
                '\r' => {
                    send += &std::mem::take(&mut self.line);
                    send += "\r\n";
                    shown += "\r\n";
                }
                // shortcut: rubs out one column, so half of a wide character stays on screen.
                '\x7f' | '\x08' => {
                    if self.line.pop().is_some() {
                        shown += "\x08 \x08";
                    }
                }
                _ if c.is_control() && c != '\t' => {
                    send += &std::mem::take(&mut self.line);
                    send.push(c);
                }
                _ => {
                    self.line.push(c);
                    shown.push(c);
                }
            }
        }
        echo.show(shown.as_bytes());
        send.into_bytes()
    }
}

/// The serial ports of this computer: the name, such as COM3, and what Windows calls the device.
pub fn serial_ports() -> Vec<(String, String)> {
    let mut names = vec![0; 0x4_0000];
    // SAFETY: fills a buffer of our own with names that each end with 0.
    let length = unsafe { QueryDosDeviceW(None, Some(&mut names)) } as usize;
    let names = String::from_utf16_lossy(&names[..length]);
    let mut numbers: Vec<u16> = names
        .split('\0')
        .filter_map(|n| n.strip_prefix("COM")?.parse().ok())
        .collect();
    numbers.sort_unstable();
    let mut devices = devices().unwrap_or_default();
    numbers
        .into_iter()
        .map(|n| {
            let name = format!("COM{n}");
            let device = devices.remove(&name).unwrap_or_default();
            (name, device)
        })
        .collect()
}

fn devices() -> windows::core::Result<HashMap<String, String>> {
    let mut found = HashMap::new();
    // SAFETY: `Owned` closes the list. The struct and the buffer live through each call.
    unsafe {
        let ports = Some(&GUID_DEVCLASS_PORTS as *const _);
        let list = Owned::new(SetupDiGetClassDevsW(ports, None, None, DIGCF_PRESENT)?);
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        for index in 0.. {
            if SetupDiEnumDeviceInfo(*list, index, &mut device).is_err() {
                break;
            }
            let mut text = [0; 512];
            let property = SPDRP_FRIENDLYNAME;
            let buffer = Some(&mut text[..]);
            if SetupDiGetDeviceRegistryPropertyW(*list, &device, property, None, buffer, None)
                .is_ok()
            {
                let (units, _) = text.as_chunks::<2>();
                let units: Vec<u16> = units.iter().map(|u| u16::from_le_bytes(*u)).collect();
                found.extend(name_and_device(&String::from_utf16_lossy(&units)));
            }
        }
    }
    Ok(found)
}

/// "USB Serial Port (COM3)"
fn name_and_device(text: &str) -> Option<(String, String)> {
    let (device, name) = text.split('\0').next()?.rsplit_once(" (")?;
    Some((name.strip_suffix(')')?.to_owned(), device.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Echo for String {
        fn show(&mut self, text: &[u8]) {
            *self += std::str::from_utf8(text).unwrap();
        }
    }

    #[test]
    fn answers_telnet_commands_and_shows_the_rest() {
        let data = [
            b"a" as &[u8],
            &[IAC, WILL, ECHO, IAC, WILL, ECHO, IAC, DO, WINDOW_SIZE],
            &[IAC, DO, TERMINAL_TYPE, IAC, SB, TERMINAL_TYPE, 1, IAC, SE],
            &[IAC, DO, 39, IAC, WILL, 5, IAC, DONT, 39, IAC, IAC, IAC, 241],
            b"b",
        ]
        .concat();
        let reply = [
            &[IAC, DO, ECHO, IAC, WILL, WINDOW_SIZE] as &[u8],
            &[IAC, SB, WINDOW_SIZE, 0, IAC, IAC, 0, 24, IAC, SE],
            &[IAC, WILL, TERMINAL_TYPE, IAC, SB, TERMINAL_TYPE, 0],
            b"xterm-256color",
            &[IAC, SE, IAC, WONT, 39, IAC, DONT, 5],
        ]
        .concat();
        // The same however the network cuts it.
        for size in [1, 2, 3, data.len()] {
            let mut p = Protocol::new(Kind::Telnet);
            p.size = (255, 24);
            let (mut text, mut replies) = (Vec::new(), Vec::new());
            for part in data.chunks(size) {
                let (t, r) = p.received(part);
                text.extend(t);
                replies.extend(r);
            }
            assert_eq!(text, [b'a', IAC, b'b'], "{size}");
            assert_eq!(replies, reply, "{size}");
        }
    }

    #[test]
    fn an_endless_telnet_command_takes_no_memory() {
        let mut p = Protocol::new(Kind::Telnet);
        p.received(&[IAC, SB, 99]);
        p.received(&vec![7; 1_000_000]);
        assert!(p.command.len() <= 1000);
        assert_eq!(p.received(&[IAC, SE, b'x']).0, b"x");
    }

    #[test]
    fn edits_the_line_until_the_server_echoes() {
        let mut p = Protocol::new(Kind::Telnet);
        let mut shown = String::new();
        assert_eq!(p.typed(b"oli\x7f", &mut shown), b"");
        assert_eq!(p.typed(b"\x1b[A", &mut shown), b"");
        assert!(!p.entered);
        assert_eq!(p.typed("å\r".as_bytes(), &mut shown), "olå\r\n".as_bytes());
        assert_eq!(p.typed(b"\x7fx\x03", &mut shown), b"x\x03");
        assert_eq!(shown, "oli\x08 \x08å\r\nx");
        shown.clear();
        p.received(&[IAC, WILL, ECHO]);
        assert_eq!(p.typed(b"secret\r", &mut shown), b"secret\r\n");
        assert!(shown.is_empty() && p.entered);

        let mut p = Protocol::new(Kind::Serial);
        assert_eq!(p.typed(b"\x1b[Aen\r", &mut shown), b"\x1b[Aen\r");
        assert!(shown.is_empty());
    }

    #[test]
    fn rlogin_sends_names_and_the_size_when_asked() {
        assert_eq!(rlogin_start("ola"), b"\0ola\0ola\0xterm-256color/38400\0");
        let mut p = Protocol::new(Kind::Rlogin);
        let size = |columns| WindowSize {
            num_lines: 24,
            num_cols: columns,
            cell_width: 1,
            cell_height: 1,
        };
        assert_eq!(p.resize(size(80)), b"");
        assert_eq!(p.urgent(0x10), b"");
        assert_eq!(p.urgent(0x80), b"\xff\xffss\0\x18\0\x50\0\0\0\0");
        assert_eq!(p.resize(size(300)), b"\xff\xffss\0\x18\x01\x2c\0\0\0\0");
        let mut shown = String::new();
        assert_eq!(p.typed(b"ls\r", &mut shown), b"ls\r");
        assert!(shown.is_empty() && p.entered && !p.wrote);
        p.received(b"\0\r\n");
        assert!(!p.wrote);
        p.received(b"login");
        assert!(p.wrote);
    }

    #[test]
    fn hanging_up_does_not_wait_for_a_silent_server() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = Arc::new(TcpStream::connect(server.local_addr().unwrap()).unwrap());
        let _silent = server.accept().unwrap();
        let (sender, done) = channel();
        let reading = stream.clone();
        std::thread::spawn(move || sender.send((&*reading).read(&mut [0; 9]).is_ok()));
        std::thread::sleep(Duration::from_millis(200));
        hang_up(&stream);
        done.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn rlogin_comes_from_a_low_port() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _stream = from_low_port(&server.local_addr().unwrap()).unwrap();
        let port = server.accept().unwrap().1.port();
        assert!((512..1024).contains(&port), "{port}");
        let closed = SocketAddr::from(([127, 0, 0, 1], 1));
        let error = from_low_port(&closed).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
    }

    /// Takes two bytes at a time, and hangs up when it has nothing more to say.
    struct FakePort {
        says: Vec<&'static [u8]>,
        heard: Vec<u8>,
    }

    impl Read for FakePort {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let text = self.says.pop().ok_or(ErrorKind::BrokenPipe)?;
            buffer[..text.len()].copy_from_slice(text);
            Ok(text.len())
        }
    }

    impl Write for FakePort {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let taken = data.len().min(2);
            self.heard.extend(&data[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_slow_serial_device_gets_everything() {
        let mut port = FakePort {
            says: vec![b"", b"sw1#", b"", b"hi "],
            heard: Vec::new(),
        };
        let (sender, messages) = channel();
        let input = |text: &'static [u8]| sender.send(Msg::Input(text.into())).unwrap();
        input(b"enab");
        input(b"le\r");
        let mut shown = String::new();
        let mut protocol = Protocol::new(Kind::Serial);
        let mut pump = |port: &mut FakePort| pump(port, &mut protocol, &mut shown, &messages);
        assert!(pump(&mut port).is_err());
        assert_eq!(port.heard, b"enable\r");
        sender.send(Msg::Shutdown).unwrap();
        assert!(pump(&mut port).is_ok());
        assert_eq!(shown, "hi sw1#");
    }

    #[test]
    fn sets_up_the_port_as_chosen() {
        let state = |parity, flow| {
            let mut state = DCB::default();
            let line = Line::Serial {
                port: "COM3".into(),
                speed: 115_200,
                data_bits: 7,
                parity,
                stop_bits: 2,
                flow,
            };
            settings(&mut state, &line);
            state
        };
        let s = state(2, 0);
        let numbers = (s.BaudRate, s.ByteSize, s.Parity, s.StopBits);
        assert_eq!(numbers, (115_200, 7, EVENPARITY, TWOSTOPBITS));
        assert_eq!(s._bitfield, 0x1013);
        let bits = [1, 2, 3].map(|flow| state(0, flow)._bitfield);
        assert_eq!(bits, [0x1311, 0x2015, 0x1029]);
    }

    #[test]
    fn finds_the_name_in_what_windows_calls_the_device() {
        let found = name_and_device("USB Serial (v2) (COM12)\0\0").unwrap();
        assert_eq!(found, ("COM12".into(), "USB Serial (v2)".into()));
        assert_eq!(name_and_device("Printer"), None);
    }
}
