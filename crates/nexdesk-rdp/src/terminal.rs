// NexDesk, ZNDX Software
//! A terminal window, drawn with GDI: one thread per terminal, like the RDP control.
//! `alacritty_terminal` keeps the screen and talks to a program through Windows' pseudoconsole.
use crate::log::Log;
use crate::mstscax::{Shared, WM_FOCUS_SESSION, WM_SYNC, lock, post};
use alacritty_terminal::event::{Event as TermEvent, EventListener, OnResize, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::tty::{self, EventedPty, EventedReadWrite};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Timeout};
use polling::{Event as PollEvent, PollMode, Poller};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Owned, PCWSTR, w};

/// The screen changed.
const WM_CHANGED: u32 = WM_APP + 20;
/// The program or the connection ended, with its exit code in WPARAM.
const WM_EXITED: u32 = WM_APP + 21;

/// The usual height of the text, before scaling.
const TEXT_SIZE: i32 = 14;

const TIMER_DRAW: usize = 1;
const TIMER_TICK: usize = 2;

/// The screen is drawn at most this often, however fast text arrives.
const FRAME: Duration = Duration::from_millis(16);

// 0xRRGGBB, the same in the light and the dark theme.
const TEXT: u32 = 0xd5dfe2;
const BACKGROUND: u32 = 0x0f1619;
/// How much of 255 the background covers of the windows behind. As `cover` in tokens.slint.
const COVER: u32 = 230;
const CURSOR: u32 = 0x62cfd4;
const SELECTED: u32 = 0x0b6e77;
const THUMB: u32 = 0x4b565a;
const PALETTE: [u32; 16] = [
    0x2a363b, 0xffa69e, 0x7fd88f, 0xf7bd7a, 0x86b7ff, 0xd7a6f5, 0x62cfd4, 0xd5dfe2, //
    0x8fa0a7, 0xffc4be, 0xa6e8b2, 0xffd7a6, 0xb0d0ff, 0xe8c9ff, 0x93e2e6, 0xffffff,
];

/// Takes what the user types, and also the new size and the end. Must not block.
pub type Input = Arc<dyn Fn(Msg) + Send + Sync>;

/// What a terminal shows.
pub enum Source<'a> {
    Program(&'a tty::Options),
    /// A connection of our own. The thread that `start` returns must end after `Msg::Shutdown`.
    Line {
        input: Input,
        start: Box<dyn FnOnce(Screen, WindowSize) -> JoinHandle<()>>,
    },
}

/// Where a connection of our own puts the text that arrives.
pub struct Screen {
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    parser: Processor<AtOnce>,
    log: Option<Log>,
}

impl Screen {
    pub fn show(&mut self, text: &[u8]) {
        self.parser.advance(&mut *self.term.lock(), text);
        if let Some(log) = &mut self.log {
            log.write(text);
        }
        self.listener.send_event(TermEvent::Wakeup);
    }

    /// Closes the terminal. `code` is what `run` returns.
    pub fn end(&self, code: i32) {
        post(self.listener.window, WM_EXITED, code as usize);
    }
}

/// A program in the pseudoconsole, which also writes what it shows to the log.
struct Logged {
    pty: tty::Pty,
    log: Log,
}

impl Read for Logged {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = self.pty.reader().read(buffer)?;
        self.log.write(&buffer[..length]);
        Ok(length)
    }
}

impl EventedReadWrite for Logged {
    type Reader = Self;
    type Writer = <tty::Pty as EventedReadWrite>::Writer;

    unsafe fn register(
        &mut self,
        poller: &Arc<Poller>,
        event: PollEvent,
        mode: PollMode,
    ) -> io::Result<()> {
        // SAFETY: the caller keeps the same promise for `self`, which owns the program.
        unsafe { self.pty.register(poller, event, mode) }
    }
    fn reregister(
        &mut self,
        poller: &Arc<Poller>,
        event: PollEvent,
        mode: PollMode,
    ) -> io::Result<()> {
        self.pty.reregister(poller, event, mode)
    }
    fn deregister(&mut self, poller: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poller)
    }
    fn reader(&mut self) -> &mut Self {
        self
    }
    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for Logged {
    fn next_child_event(&mut self) -> Option<tty::ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for Logged {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

/// Never holds text back, because nobody would show it if the rest does not come.
#[derive(Default)]
struct AtOnce;

impl Timeout for AtOnce {
    fn set_timeout(&mut self, _: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

/// Receives what happens on the terminal's own thread.
#[derive(Clone)]
struct Listener {
    window: isize,
    input: Arc<OnceLock<Input>>,
    /// A `WM_CHANGED` is on its way.
    changed: Arc<AtomicBool>,
}

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::Wakeup if !self.changed.swap(true, Relaxed) => {
                post(self.window, WM_CHANGED, 0);
            }
            TermEvent::PtyWrite(text) => {
                if let Some(input) = self.input.get() {
                    input(Msg::Input(text.into_bytes().into()));
                }
            }
            TermEvent::ChildExit(status) => {
                post(self.window, WM_EXITED, status.code().unwrap_or(-1) as usize);
            }
            // The rest is what the server may not do: change the title, or use the clipboard.
            _ => {}
        }
    }
}

/// Regular, bold, italic and bold italic, and the size of one letter.
struct Fonts {
    dpi: u32,
    /// The height of the text, before scaling.
    size: i32,
    all: [Owned<HFONT>; 4],
    width: i32,
    height: i32,
}

enum Drag {
    None,
    Selection,
    /// The scroll bar, and where on its thumb the mouse took it.
    Bar(i32),
}

struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    input: Input,
    /// `None` for a connection of our own.
    process: Option<Owned<HANDLE>>,
    shared: Shared,
    fonts: Fonts,
    size: (usize, usize),
    drawn: Instant,
    drag: Drag,
    /// The last double click, to tell a triple click.
    double_click: Option<Instant>,
    /// Wheel movement that is not a whole step yet.
    wheel: i32,
    /// The first half of a character outside the basic plane.
    surrogate: Option<u16>,
    tick: Option<Box<dyn FnMut() -> bool>>,
    exit: Option<i32>,
}

thread_local! {
    // Never hold this borrow across a window call: it can re-enter wndproc.
    static TERMINAL: RefCell<Option<Terminal>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Terminal) -> T) -> Option<T> {
    TERMINAL.with_borrow_mut(|t| t.as_mut().map(f))
}

/// Shows a program or connection until it ends or the app closes the session, and returns its exit
/// code, or `None` when the app closed it. What it shows also goes to `log`. `tick` runs every 50 ms until it returns false.
pub fn run(
    parent: isize,
    shared: &Shared,
    source: Source,
    log: Option<File>,
    tick: Box<dyn FnMut() -> bool>,
) -> io::Result<Option<i32>> {
    let window = create(parent, shared)?;
    let result = start(window, shared, source, log.map(Log::new), tick);
    let reader = match result {
        Ok(reader) => reader,
        Err(e) => {
            // SAFETY: created above on this thread.
            let _ = unsafe { DestroyWindow(window) };
            return Err(e);
        }
    };
    lock(shared).window = window.0 as isize;
    post(window.0 as isize, WM_SYNC, 0);
    message_loop(window);
    lock(shared).window = 0;
    let exit = TERMINAL.take().and_then(|t| {
        (t.input)(Msg::Shutdown);
        t.exit
    });
    let _ = reader.join();
    Ok(exit)
}

fn create(parent: isize, shared: &Shared) -> windows::core::Result<HWND> {
    let bounds = lock(shared).bounds;
    // SAFETY: plain window creation; the class name is static and wndproc has the required signature.
    unsafe {
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hCursor: LoadCursorW(None, IDC_IBEAM)?,
            lpszClassName: w!("NexDeskTerminal"),
            ..Default::default()
        };
        RegisterClassW(&class); // Fails harmlessly when another terminal registered it first.
        CreateWindowExW(
            WS_EX_NOPARENTNOTIFY,
            w!("NexDeskTerminal"),
            w!("Terminal"),
            WS_CHILD | WS_CLIPSIBLINGS,
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            Some(HWND(parent as *mut c_void)),
            None,
            None,
            None,
        )
    }
}

fn start(
    window: HWND,
    shared: &Shared,
    source: Source,
    log: Option<Log>,
    tick: Box<dyn FnMut() -> bool>,
) -> io::Result<JoinHandle<()>> {
    let listener = Listener {
        window: window.0 as isize,
        input: Arc::default(),
        changed: Arc::default(),
    };
    let fonts = Fonts::new(window, TEXT_SIZE)?;
    let (width, height) = client_size(window);
    let size = fonts.grid(width, height);
    let config = Config {
        // Otherwise the server could replace what the user has copied.
        osc52: Osc52::Disabled,
        ..Default::default()
    };
    let term = Term::new(config, &TermSize::new(size.0, size.1), listener.clone());
    let term = Arc::new(FairMutex::new(term));
    let (input, process, reader) = match source {
        Source::Program(options) => {
            program(options, &term, &listener, fonts.window_size(size), log)?
        }
        Source::Line { input, start } => {
            let _ = listener.input.set(input.clone());
            let screen = Screen {
                term: term.clone(),
                listener: listener.clone(),
                parser: Processor::new(),
                log,
            };
            (input, None, start(screen, fonts.window_size(size)))
        }
    };
    TERMINAL.set(Some(Terminal {
        term,
        listener,
        input,
        process,
        shared: shared.clone(),
        fonts,
        size,
        drawn: Instant::now(),
        drag: Drag::None,
        double_click: None,
        wheel: 0,
        surrogate: None,
        tick: Some(tick),
        exit: None,
    }));
    // SAFETY: a timer on our own window.
    unsafe { SetTimer(Some(window), TIMER_TICK, 50, None) };
    Ok(reader)
}

/// Starts a program. Returns its input, its process and the thread that ends with it.
fn program(
    options: &tty::Options,
    term: &Arc<FairMutex<Term<Listener>>>,
    listener: &Listener,
    size: WindowSize,
    log: Option<Log>,
) -> io::Result<(Input, Option<Owned<HANDLE>>, JoinHandle<()>)> {
    let pty = tty::new(options, size, 0)?;
    let mut process = HANDLE::default();
    // SAFETY: the library keeps the original handle open while `pty` lives. This copy is our own.
    let process = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(pty.child_watcher().raw_handle()),
            GetCurrentProcess(),
            &mut process,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )?;
        Owned::new(process)
    };
    let (program, ended) = match log {
        Some(log) => read(Logged { pty, log }, term, listener)?,
        None => read(pty, term, listener)?,
    };
    let input: Input = Arc::new(move |message| _ = program.send(message));
    let _ = listener.input.set(input.clone());
    Ok((input, Some(process), ended))
}

fn read<T: EventedPty + OnResize + Send + 'static>(
    pty: T,
    term: &Arc<FairMutex<Term<Listener>>>,
    listener: &Listener,
) -> io::Result<(EventLoopSender, JoinHandle<()>)> {
    let reader = EventLoop::new(term.clone(), listener.clone(), pty, true, false)?;
    let program = reader.channel();
    let reader = reader.spawn();
    // Closing the pseudoconsole waits for the program, so that happens on its own thread too.
    Ok((program, std::thread::spawn(move || drop(reader.join()))))
}

fn message_loop(window: HWND) {
    let mut message = MSG::default();
    // SAFETY: standard message loop for the window created on this thread.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                && key_down(window, VIRTUAL_KEY(message.wParam.0 as u16))
            {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn client_size(window: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    // SAFETY: reads the size of our own window.
    let _ = unsafe { GetClientRect(window, &mut r) };
    (r.right, r.bottom)
}

impl Fonts {
    fn new(window: HWND, size: i32) -> windows::core::Result<Self> {
        // SAFETY: the DC is released below, and the fonts are deleted by `Owned`.
        unsafe {
            let dpi = GetDpiForWindow(window);
            let font = |face: PCWSTR, bold: bool, italic: bool| {
                let weight = if bold { FW_BOLD } else { FW_NORMAL };
                Owned::new(CreateFontW(
                    -(size * dpi as i32 / 96),
                    0,
                    0,
                    0,
                    weight.0 as i32,
                    italic.into(),
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    FIXED_PITCH.0.into(),
                    face,
                ))
            };
            let dc = GetDC(Some(window));
            // Windows 10 may not have Cascadia Mono, and then picks something of its own.
            let mut face = w!("Cascadia Mono");
            let mut name = [0; 32];
            let test = font(face, false, false);
            let old = SelectObject(dc, (*test).into());
            let length = GetTextFaceW(dc, Some(&mut name)).max(1) as usize;
            if name[..length - 1] != *face.as_wide() {
                face = w!("Consolas");
            }
            let all = [
                font(face, false, false),
                font(face, true, false),
                font(face, false, true),
                font(face, true, true),
            ];
            SelectObject(dc, (*all[0]).into());
            let mut cell = SIZE::default();
            let measured = GetTextExtentPoint32W(dc, &[u16::from(b'0')], &mut cell).ok();
            SelectObject(dc, old);
            ReleaseDC(Some(window), dc);
            measured?;
            Ok(Self {
                dpi,
                size,
                all,
                width: cell.cx.max(1),
                height: cell.cy.max(1),
            })
        }
    }

    fn scaled(&self, pixels: i32) -> i32 {
        pixels * self.dpi as i32 / 96
    }

    /// The space around the text.
    fn margin(&self) -> (i32, i32) {
        (self.scaled(18), self.scaled(14))
    }

    /// Columns and lines in a window. A pseudoconsole cannot be empty.
    fn grid(&self, width: i32, height: i32) -> (usize, usize) {
        let (x, y) = self.margin();
        let columns = (width - 2 * x) / self.width;
        let lines = (height - 2 * y) / self.height;
        (
            columns.clamp(2, 1000) as usize,
            lines.clamp(1, 1000) as usize,
        )
    }

    fn window_size(&self, (columns, lines): (usize, usize)) -> WindowSize {
        WindowSize {
            num_lines: lines as u16,
            num_cols: columns as u16,
            cell_width: self.width as u16,
            cell_height: self.height as u16,
        }
    }
}

/// What a key sends when it does not type a character. `application`: the program on the server asked
/// for the other form of the arrow keys.
fn key_text(
    key: VIRTUAL_KEY,
    shift: bool,
    ctrl: bool,
    alt: bool,
    application: bool,
) -> Option<String> {
    let (number, letter) = match key {
        VK_UP => (1, 'A'),
        VK_DOWN => (1, 'B'),
        VK_RIGHT => (1, 'C'),
        VK_LEFT => (1, 'D'),
        VK_END => (1, 'F'),
        VK_HOME => (1, 'H'),
        VK_F1 => (1, 'P'),
        VK_F2 => (1, 'Q'),
        VK_F3 => (1, 'R'),
        VK_F4 => (1, 'S'),
        VK_INSERT => (2, '~'),
        VK_DELETE => (3, '~'),
        VK_PRIOR => (5, '~'),
        VK_NEXT => (6, '~'),
        VK_F5 => (15, '~'),
        VK_F6 => (17, '~'),
        VK_F7 => (18, '~'),
        VK_F8 => (19, '~'),
        VK_F9 => (20, '~'),
        VK_F10 => (21, '~'),
        VK_F11 => (23, '~'),
        VK_F12 => (24, '~'),
        VK_TAB if shift => return Some("\x1b[Z".into()),
        VK_BACK if ctrl => return Some("\x08".into()),
        VK_BACK if alt => return Some("\x1b\x7f".into()),
        VK_BACK => return Some("\x7f".into()),
        VK_SPACE if ctrl && !alt => return Some("\0".into()),
        _ => return None,
    };
    let modifiers = 1 + i32::from(shift) + 2 * i32::from(alt) + 4 * i32::from(ctrl);
    Some(match (number, modifiers) {
        (1, 1) if application || matches!(letter, 'P'..='S') => format!("\x1bO{letter}"),
        (1, 1) => format!("\x1b[{letter}"),
        (_, 1) => format!("\x1b[{number}{letter}"),
        _ => format!("\x1b[{number};{modifiers}{letter}"),
    })
}

/// Handles a key that does not type a character. Returns false for all others.
fn key_down(window: HWND, key: VIRTUAL_KEY) -> bool {
    // SAFETY: only reads the keyboard state.
    let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0.into()) } < 0;
    let (shift, ctrl, alt) = (down(VK_SHIFT), down(VK_CONTROL), down(VK_MENU));
    if alt && key == VK_F4 {
        return false;
    }
    let plain_ctrl = ctrl && !alt;
    let both = plain_ctrl && shift;
    // The usual keys of Windows Terminal, and of xterm for Shift with Page Up and Page Down.
    match key {
        // Without a selection Ctrl+C stops the program, as everywhere.
        VK_C if plain_ctrl && (copy(window) || shift) => {}
        VK_V if plain_ctrl => paste(window),
        VK_INSERT if plain_ctrl && !shift && copy(window) => {}
        VK_INSERT if shift && !ctrl && !alt => paste(window),
        VK_A if both => {
            with(|t| select_all(&mut *t.term.lock()));
            redraw(window);
        }
        VK_K if both => {
            with(|t| t.term.lock().grid_mut().clear_history());
            redraw(window);
        }
        VK_UP if both => scroll(window, Scroll::Delta(1)),
        VK_DOWN if both => scroll(window, Scroll::Delta(-1)),
        VK_PRIOR if both => scroll(window, Scroll::PageUp),
        VK_NEXT if both => scroll(window, Scroll::PageDown),
        VK_HOME if both => scroll(window, Scroll::Top),
        VK_END if both => scroll(window, Scroll::Bottom),
        // With Shift too, because + needs it on some keyboards.
        VK_OEM_PLUS | VK_ADD if plain_ctrl => zoom(window, 1),
        // Ctrl+Shift+- is undo in many shells.
        VK_OEM_MINUS | VK_SUBTRACT if plain_ctrl && !shift => zoom(window, -1),
        VK_0 | VK_NUMPAD0 if plain_ctrl && !shift => set_text_size(window, TEXT_SIZE),
        VK_PRIOR if shift && !ctrl && !alt => scroll(window, Scroll::PageUp),
        VK_NEXT if shift && !ctrl && !alt => scroll(window, Scroll::PageDown),
        _ => match key_text(
            key,
            shift,
            ctrl,
            alt,
            with(|t| t.application()) == Some(true),
        ) {
            Some(text) => write(window, text),
            None => return false,
        },
    }
    true
}

/// Sends what the user typed.
fn write(window: HWND, text: String) {
    with(|t| {
        let mut term = t.term.lock();
        term.selection = None;
        term.scroll_display(Scroll::Bottom);
        drop(term);
        t.send(text);
    });
    redraw(window);
}

fn scroll(window: HWND, scroll: Scroll) {
    with(|t| t.term.lock().scroll_display(scroll));
    redraw(window);
}

fn set_text_size(window: HWND, size: i32) {
    if let Ok(fonts) = Fonts::new(window, size.clamp(6, 72)) {
        let (width, height) = client_size(window);
        with(|t| {
            t.fonts = fonts;
            t.resize(width, height);
        });
        redraw(window);
    }
}

/// One step changes the height by 2, because 1 often gives the same width.
fn zoom(window: HWND, steps: i32) {
    if let Some(size) = with(|t| t.fonts.size) {
        set_text_size(window, size + 2 * steps);
    }
}

/// Everything from the oldest line to the last one with text.
fn select_all<T: EventListener>(term: &mut Term<T>) {
    let (first, last) = (term.topmost_line(), term.bottommost_line());
    let lines = (first.0..=last.0).rev().map(Line);
    let last = lines
        .into_iter()
        .find(|line| !term.grid()[*line].is_clear());
    term.selection = last.map(|last| {
        let start = Point::new(first, Column(0));
        let mut all = Selection::new(SelectionType::Simple, start, Side::Left);
        all.update(Point::new(last, term.last_column()), Side::Right);
        all
    });
}

fn redraw(window: HWND) {
    // SAFETY: our own window.
    let _ = unsafe { InvalidateRect(Some(window), None, false) };
}

/// Line ends as the Enter key, and nothing that could act as a command to the terminal.
fn pasted(text: &str, bracketed: bool) -> String {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    let text: String = text
        .chars()
        .filter(|c| matches!(c, '\r' | '\t') || !c.is_control())
        .collect();
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~")
    } else {
        text
    }
}

fn paste(window: HWND) {
    let mut text = None;
    // SAFETY: the memory belongs to the clipboard and is only read while it is open and locked.
    // GlobalLock gives a string that ends with 0, which Windows guarantees for this format.
    unsafe {
        if OpenClipboard(Some(window)).is_err() {
            return;
        }
        if let Ok(data) = GetClipboardData(CF_UNICODETEXT.0.into()) {
            let memory = HGLOBAL(data.0);
            let start = GlobalLock(memory);
            if !start.is_null() {
                text = Some(String::from_utf16_lossy(PCWSTR(start.cast()).as_wide()));
                let _ = GlobalUnlock(memory);
            }
        }
        let _ = CloseClipboard();
    }
    if let Some(text) = text {
        let mode = with(|t| t.term.lock().mode().contains(TermMode::BRACKETED_PASTE));
        write(window, pasted(&text, mode == Some(true)));
    }
}

/// Copies the selected text and ends the selection. Returns false when nothing is selected.
fn copy(window: HWND) -> bool {
    let text = with(|t| t.term.lock().selection_to_string()).flatten();
    let Some(text) = text.filter(|t| !t.is_empty()) else {
        return false;
    };
    let text: Vec<u16> = text
        .replace('\n', "\r\n")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the new memory has room for `text`, and the clipboard owns it once it has taken it.
    unsafe {
        if OpenClipboard(Some(window)).is_err() {
            return true; // Another program has the clipboard. The selection stays for a new try.
        }
        if EmptyClipboard().is_ok()
            && let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&text[..]))
        {
            let start = GlobalLock(memory);
            if !start.is_null() {
                std::ptr::copy_nonoverlapping(text.as_ptr(), start.cast(), text.len());
                let _ = GlobalUnlock(memory);
                let _ = SetClipboardData(CF_UNICODETEXT.0.into(), Some(HANDLE(memory.0)));
            }
        }
        let _ = CloseClipboard();
    }
    with(|t| t.term.lock().selection = None);
    redraw(window);
    true
}

fn rgb(color: Color, colors: &Colors) -> u32 {
    let index = match color {
        Color::Spec(c) => return u32::from_be_bytes([0, c.r, c.g, c.b]),
        Color::Indexed(i) => usize::from(i),
        Color::Named(name) => name as usize,
    };
    if let Some(c) = colors[index] {
        return u32::from_be_bytes([0, c.r, c.g, c.b]);
    }
    match index {
        0..=15 => PALETTE[index],
        // A cube of 6 × 6 × 6 colours, and then shades of grey.
        16..=231 => {
            let level = |n: usize| if n == 0 { 0 } else { 55 + 40 * n as u32 };
            let i = index - 16;
            level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
        }
        232..=255 => (8 + 10 * (index as u32 - 232)) * 0x010101,
        _ if index == NamedColor::Background as usize => BACKGROUND,
        _ if index == NamedColor::Cursor as usize => CURSOR,
        _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) => {
            PALETTE[index - NamedColor::DimBlack as usize]
        }
        _ => TEXT,
    }
}

/// Part of the way from one colour to another, in quarters.
fn mix(from: u32, to: u32, quarters: u32) -> u32 {
    let part = |shift: u32| {
        let (a, b) = (from >> shift & 0xff, to >> shift & 0xff);
        ((a * (4 - quarters) + b * quarters) / 4) << shift
    };
    part(16) | part(8) | part(0)
}

/// Roughly how bright a colour looks, 0 to 255.
fn brightness(color: u32) -> i32 {
    ((299 * (color >> 16) + 587 * (color >> 8 & 0xff) + 114 * (color & 0xff)) / 1000) as i32
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    ink: u32,
    paper: u32,
    font: usize,
    underline: bool,
    strikeout: bool,
}

impl Style {
    fn of(cell: &Cell, colors: &Colors) -> Self {
        let has = |flag| cell.flags.intersects(flag);
        let (mut ink, mut paper) = (rgb(cell.fg, colors), rgb(cell.bg, colors));
        if has(Flags::INVERSE) {
            std::mem::swap(&mut ink, &mut paper);
        }
        // Light text on a light colour is common in programs made for a stronger palette, and so is
        // black or dark blue text, which would disappear here.
        if ink != paper && (brightness(ink) - brightness(paper)).abs() < 70 {
            ink = match brightness(paper) {
                _ if paper == BACKGROUND => mix(ink, TEXT, 2),
                121.. => BACKGROUND,
                _ => 0xffffff,
            };
        }
        if has(Flags::DIM) {
            ink = mix(ink, paper, 1);
        }
        if has(Flags::HIDDEN) {
            ink = paper;
        }
        Self {
            ink,
            paper,
            font: usize::from(has(Flags::BOLD)) + 2 * usize::from(has(Flags::ITALIC)),
            underline: has(Flags::ALL_UNDERLINES),
            strikeout: has(Flags::STRIKEOUT),
        }
    }
}

/// Neighbouring cells on one row that look the same.
struct Run {
    row: i32,
    column: i32,
    cells: i32,
    style: Style,
    text: Vec<u16>,
    /// The width of each part of `text`, in cells.
    widths: Vec<i32>,
}

/// What is on screen now. `focused`: the cursor is filled.
fn runs<T: EventListener>(term: &Term<T>, focused: bool) -> Vec<Run> {
    let content = term.renderable_content();
    let mut runs: Vec<Run> = Vec::new();
    for cell in content.display_iter {
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue; // Covered by the wide character before it.
        }
        let cells = if cell.flags.contains(Flags::WIDE_CHAR) {
            2
        } else {
            1
        };
        let mut style = Style::of(cell.cell, content.colors);
        if content.selection.is_some_and(|s| s.contains(cell.point)) {
            (style.ink, style.paper) = (0xffffff, SELECTED);
        }
        if focused
            && content.cursor.shape == CursorShape::Block
            && content.cursor.point == cell.point
        {
            (style.ink, style.paper) = (BACKGROUND, CURSOR);
        }
        let row = cell.point.line.0 + content.display_offset as i32;
        let column = cell.point.column.0 as i32;
        match runs.last() {
            Some(r) if r.row == row && r.style == style && r.column + r.cells == column => {}
            _ => runs.push(Run {
                row,
                column,
                cells: 0,
                style,
                text: Vec::new(),
                widths: Vec::new(),
            }),
        }
        if let Some(run) = runs.last_mut() {
            run.cells += cells;
            let shown = if cell.c.is_control() { ' ' } else { cell.c };
            run.text.extend(shown.encode_utf16(&mut [0; 2]).iter());
            run.widths.push(cells);
            for mark in cell.zerowidth().unwrap_or_default() {
                run.text.extend(mark.encode_utf16(&mut [0; 2]).iter());
            }
            run.widths.resize(run.text.len(), 0);
        }
    }
    runs
}

/// The empty screen that the pseudoconsole starts with is nothing to scroll back to. What the
/// server has written since then is.
fn drop_blank_history<T: EventListener>(term: &mut Term<T>) {
    let lines = term.history_size() as i32;
    let grid = term.grid_mut();
    if (1..=lines).all(|n| grid[Line(-n)].is_clear()) {
        grid.clear_history();
    }
}

/// Windows wants 0xBBGGRR.
fn native(color: u32) -> COLORREF {
    COLORREF(color.swap_bytes() >> 8)
}

fn fill(dc: HDC, area: RECT, color: u32) {
    // SAFETY: draws on the DC the caller has, with the brush that every DC has.
    unsafe {
        SetDCBrushColor(dc, native(color));
        FillRect(dc, &area, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}

/// What Windows needs to let the windows behind show through the background, and through nothing else.
/// Where the main window is solid, this only makes the background a little darker.
fn cover(pixel: u32) -> u32 {
    let color = pixel & 0xffffff;
    if color != BACKGROUND {
        return 0xff000000 | color;
    }
    let part = |shift: u32| ((color >> shift & 0xff) * COVER / 255) << shift;
    COVER << 24 | part(16) | part(8) | part(0)
}

fn paint(window: HWND) {
    let mut info = PAINTSTRUCT::default();
    let (width, height) = client_size(window);
    // SAFETY: the usual painting through a bitmap in memory. Everything made here is deleted here.
    unsafe {
        let screen = BeginPaint(window, &mut info);
        let dc = CreateCompatibleDC(Some(screen));
        let size = (width.max(1), height.max(1));
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0,
                biHeight: -size.1, // The top line first.
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let Ok(picture) =
            CreateDIBSection(Some(screen), &header, DIB_RGB_COLORS, &mut pixels, None, 0)
        else {
            // Out of memory. The next change paints again.
            let _ = DeleteDC(dc);
            let _ = EndPaint(window, &info);
            return;
        };
        let old = SelectObject(dc, picture.into());
        let all = RECT {
            right: width,
            bottom: height,
            ..Default::default()
        };
        fill(dc, all, BACKGROUND);
        let old_font = SelectObject(dc, GetStockObject(SYSTEM_FONT));
        let focused = GetFocus() == window;
        with(|t| t.draw(dc, focused, width, height));
        let _ = GdiFlush(); // Drawing may wait, and the pixels are read directly.
        let pixels =
            std::slice::from_raw_parts_mut(pixels.cast::<u32>(), (size.0 * size.1) as usize);
        for pixel in pixels {
            *pixel = cover(*pixel);
        }
        let _ = BitBlt(screen, 0, 0, width, height, Some(dc), 0, 0, SRCCOPY);
        SelectObject(dc, old_font);
        SelectObject(dc, old);
        let _ = DeleteObject(picture.into());
        let _ = DeleteDC(dc);
        let _ = EndPaint(window, &info);
    }
}

impl Terminal {
    /// Nothing typed later would arrive if an empty text went to the program.
    fn send(&self, text: String) {
        if !text.is_empty() {
            (self.input)(Msg::Input(text.into_bytes().into()));
        }
    }

    /// ssh.exe gets the usual form, because the pseudoconsole changes it for the server.
    fn application(&self) -> bool {
        self.process.is_none() && self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    fn draw(&mut self, dc: HDC, focused: bool, width: i32, height: i32) {
        self.drawn = Instant::now();
        let term = self.term.lock();
        let runs = runs(&term, focused);
        let cursor = term.renderable_content().cursor;
        let offset = term.grid().display_offset() as i32;
        let thumb = self.thumb(&term, height);
        drop(term); // The program can go on while this draws.

        let fonts = &self.fonts;
        let (left, top) = fonts.margin();
        let line = fonts.scaled(1).max(1);
        let place = |row: i32, column: i32, cells: i32| RECT {
            left: left + column * fonts.width,
            top: top + row * fonts.height,
            right: left + (column + cells) * fonts.width,
            bottom: top + (row + 1) * fonts.height,
        };
        for run in &runs {
            let area = place(run.row, run.column, run.cells);
            let widths: Vec<i32> = run.widths.iter().map(|w| w * fonts.width).collect();
            // SAFETY: the DC and the fonts are valid, and `widths` has one entry for each part of the text.
            unsafe {
                SelectObject(dc, (*fonts.all[run.style.font]).into());
                SetTextColor(dc, native(run.style.ink));
                SetBkColor(dc, native(run.style.paper));
                let _ = ExtTextOutW(
                    dc,
                    area.left,
                    area.top,
                    ETO_OPAQUE | ETO_CLIPPED,
                    Some(&area),
                    PCWSTR(run.text.as_ptr()),
                    run.text.len() as u32,
                    Some(widths.as_ptr()),
                );
            }
            let stroke = |bottom: i32| {
                let (top, bottom) = (bottom - line, bottom);
                fill(
                    dc,
                    RECT {
                        top,
                        bottom,
                        ..area
                    },
                    run.style.ink,
                );
            };
            if run.style.underline {
                stroke(area.bottom - line);
            }
            if run.style.strikeout {
                stroke((area.top + area.bottom) / 2 + line);
            }
        }
        let area = place(
            cursor.point.line.0 + offset,
            cursor.point.column.0 as i32,
            1,
        );
        let inside = area.bottom <= height;
        match cursor.shape {
            _ if !inside => {}
            CursorShape::Hidden => {}
            CursorShape::Block if focused => {} // One of the runs.
            CursorShape::Underline if focused => {
                let top = area.bottom - 2 * line;
                fill(dc, RECT { top, ..area }, CURSOR);
            }
            CursorShape::Beam if focused => {
                let right = area.left + 2 * line;
                fill(dc, RECT { right, ..area }, CURSOR);
            }
            _ => {
                for side in [
                    RECT {
                        right: area.left + line,
                        ..area
                    },
                    RECT {
                        left: area.right - line,
                        ..area
                    },
                    RECT {
                        bottom: area.top + line,
                        ..area
                    },
                    RECT {
                        top: area.bottom - line,
                        ..area
                    },
                ] {
                    fill(dc, side, CURSOR);
                }
            }
        }
        if let Some((top, length)) = thumb {
            let right = width - fonts.scaled(4);
            let bar = RECT {
                left: right - fonts.scaled(6),
                top,
                right,
                bottom: top + length,
            };
            fill(dc, bar, THUMB);
        }
    }

    /// Top and length of the scroll bar's thumb, when there is anything to scroll to.
    fn thumb(&self, term: &Term<Listener>, height: i32) -> Option<(i32, i32)> {
        let (above, lines) = (term.history_size() as i32, term.screen_lines() as i32);
        let length = (height * lines / (lines + above)).max(self.fonts.scaled(24));
        let shown = above - term.grid().display_offset() as i32;
        (above > 0 && height > length).then(|| ((height - length) * shown / above, length))
    }

    /// Scrolls to where the user drags the thumb.
    fn drag_bar(&mut self, top: i32, height: i32) {
        let mut term = self.term.lock();
        if let Some((_, length)) = self.thumb(&term, height) {
            let above = term.history_size() as i32;
            let top = top.clamp(0, height - length);
            let offset = above - (above * top + (height - length) / 2) / (height - length);
            let change = offset - term.grid().display_offset() as i32;
            term.scroll_display(Scroll::Delta(change));
        }
    }

    /// The character under the mouse, and which half of it.
    fn point(&self, x: i32, y: i32) -> (Point, Side) {
        let (left, top) = self.fonts.margin();
        let (x, y) = (x - left, y - top);
        let term = self.term.lock();
        let column = (x / self.fonts.width).clamp(0, term.columns() as i32 - 1);
        let row = (y / self.fonts.height).clamp(0, term.screen_lines() as i32 - 1);
        let side = if x - column * self.fonts.width < self.fonts.width / 2 {
            Side::Left
        } else {
            Side::Right
        };
        let line = Line(row - term.grid().display_offset() as i32);
        (Point::new(line, Column(column as usize)), side)
    }

    fn mouse_down(&mut self, x: i32, y: i32, double: bool, (width, height): (i32, i32)) {
        let thumb = self.thumb(&self.term.lock(), height);
        if x >= width - self.fonts.scaled(14)
            && let Some((top, length)) = thumb
        {
            // A click beside the thumb moves its middle there.
            let grip = if (top..top + length).contains(&y) {
                y - top
            } else {
                length / 2
            };
            self.drag = Drag::Bar(grip);
            self.drag_bar(y - grip, height);
            return;
        }
        // SAFETY: only reads a setting.
        let limit = Duration::from_millis(unsafe { GetDoubleClickTime() }.into());
        let triple = self
            .double_click
            .take()
            .is_some_and(|t| t.elapsed() < limit);
        let kind = match (double, triple) {
            (true, _) => SelectionType::Semantic,
            (_, true) => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.double_click = double.then(Instant::now);
        let (point, side) = self.point(x, y);
        self.term.lock().selection = Some(Selection::new(kind, point, side));
        self.drag = Drag::Selection;
    }

    fn mouse_move(&mut self, x: i32, y: i32, height: i32) -> bool {
        match self.drag {
            Drag::None => return false,
            Drag::Bar(grip) => self.drag_bar(y - grip, height),
            Drag::Selection => {
                let (point, side) = self.point(x, y);
                if let Some(selection) = &mut self.term.lock().selection {
                    selection.update(point, side);
                }
            }
        }
        true
    }

    /// Programs that fill the screen, such as less, get the arrow keys instead of scrolling.
    fn wheel(&mut self, delta: i32) {
        self.wheel += 3 * delta;
        let lines = self.wheel / WHEEL_DELTA as i32;
        self.wheel %= WHEEL_DELTA as i32;
        let application = self.application();
        let mut term = self.term.lock();
        if term
            .mode()
            .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        {
            let key = if lines > 0 { VK_UP } else { VK_DOWN };
            let key = key_text(key, false, false, false, application).unwrap_or_default();
            let keys = key.repeat(lines.unsigned_abs() as usize);
            self.send(keys);
        } else {
            term.scroll_display(Scroll::Delta(lines));
        }
    }

    fn resize(&mut self, width: i32, height: i32) {
        let size = self.fonts.grid(width, height);
        if std::mem::replace(&mut self.size, size) != size {
            self.term.lock().resize(TermSize::new(size.0, size.1));
            (self.input)(Msg::Resize(self.fonts.window_size(size)));
        }
    }
}

fn sync(window: HWND) {
    let Some(shared) = with(|t| t.shared.clone()) else {
        return;
    };
    let (b, visible, close) = {
        let w = lock(&shared);
        (w.bounds, w.visible, w.close)
    };
    if close {
        // SAFETY: our own copy of the handle, and our own window.
        unsafe {
            with(|t| t.process.as_ref().map(|p| TerminateProcess(**p, 1)));
            let _ = DestroyWindow(window);
        }
        return;
    }
    let flags = if visible {
        SWP_SHOWWINDOW | SWP_NOACTIVATE
    } else {
        SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOZORDER
    };
    // SAFETY: moves our own window.
    let _ = unsafe { SetWindowPos(window, Some(HWND_TOP), b.x, b.y, b.width, b.height, flags) };
    take_focus(window);
}

fn take_focus(window: HWND) {
    // Hidden windows cannot take focus, so a request may wait for the next sync.
    let wanted = with(|t| {
        let mut wanted = lock(&t.shared);
        wanted.visible && std::mem::take(&mut wanted.focus)
    });
    if wanted == Some(true) {
        // SAFETY: our own window.
        let _ = unsafe { SetFocus(Some(window)) };
    }
}

/// Draws now, or soon when it was drawn a moment ago.
fn changed(window: HWND) {
    let wait = with(|t| {
        t.listener.changed.store(false, Relaxed);
        FRAME.saturating_sub(t.drawn.elapsed()).as_millis() as u32
    });
    match wait {
        None | Some(0) => redraw(window),
        // SAFETY: a timer on our own window.
        Some(wait) => _ = unsafe { SetTimer(Some(window), TIMER_DRAW, wait, None) },
    }
}

fn typed(window: HWND, unit: u16, alt: bool) {
    let text = with(|t| {
        let pair = t.surrogate.take();
        if (0xd800..0xdc00).contains(&unit) {
            t.surrogate = Some(unit);
            return None;
        }
        let units: Vec<u16> = pair.into_iter().chain([unit]).collect();
        let text = String::from_utf16(&units).ok()?;
        Some(if alt { format!("\x1b{text}") } else { text })
    });
    if let Some(Some(text)) = text {
        write(window, text);
    }
}

extern "system" fn wndproc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let (x, y) = (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32);
    match message {
        WM_PAINT => paint(window),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            with(|t| t.resize(x, y));
            redraw(window);
        }
        WM_DPICHANGED_AFTERPARENT => {
            let size = with(|t| t.fonts.size);
            set_text_size(window, size.unwrap_or(TEXT_SIZE));
        }
        WM_CHANGED => changed(window),
        WM_TIMER if w.0 == TIMER_DRAW => {
            // SAFETY: stops a timer on our own window.
            let _ = unsafe { KillTimer(Some(window), TIMER_DRAW) };
            redraw(window);
        }
        WM_TIMER => {
            // Taken out first, because it may do anything.
            let tick = with(|t| t.tick.take()).flatten();
            if let Some(mut tick) = tick
                && tick()
            {
                with(|t| t.tick = Some(tick));
            } else {
                with(|t| drop_blank_history(&mut t.term.lock()));
                // SAFETY: stops a timer on our own window.
                let _ = unsafe { KillTimer(Some(window), TIMER_TICK) };
            }
        }
        WM_SYNC => sync(window),
        WM_FOCUS_SESSION => take_focus(window),
        WM_SETFOCUS | WM_KILLFOCUS => redraw(window),
        WM_CHAR => typed(window, w.0 as u16, false),
        WM_SYSCHAR if w.0 != 0x20 => typed(window, w.0 as u16, true),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let size = client_size(window);
            // SAFETY: our own window.
            unsafe {
                let _ = SetFocus(Some(window));
                SetCapture(window);
            }
            with(|t| t.mouse_down(x, y, message == WM_LBUTTONDBLCLK, size));
            redraw(window);
        }
        WM_MOUSEMOVE => {
            let height = client_size(window).1;
            if with(|t| t.mouse_move(x, y, height)) == Some(true) {
                redraw(window);
            }
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let dragged =
                with(|t| !matches!(std::mem::replace(&mut t.drag, Drag::None), Drag::None));
            if dragged == Some(true) && message == WM_LBUTTONUP {
                // SAFETY: releases what WM_LBUTTONDOWN captured.
                let _ = unsafe { ReleaseCapture() };
            }
        }
        // As in Windows Terminal: copies the selection, or else pastes.
        WM_RBUTTONUP => {
            if !copy(window) {
                paste(window);
            }
        }
        WM_MOUSEWHEEL => {
            let delta = (w.0 >> 16) as i16 as i32;
            if w.0 as u32 & MK_CONTROL.0 != 0 {
                let steps = with(|t| {
                    t.wheel += delta;
                    let steps = t.wheel / WHEEL_DELTA as i32;
                    t.wheel %= WHEEL_DELTA as i32;
                    steps
                });
                zoom(window, steps.unwrap_or(0));
            } else {
                with(|t| t.wheel(delta));
                redraw(window);
            }
        }
        WM_EXITED => {
            with(|t| t.exit = Some(w.0 as i32));
            // SAFETY: our own window.
            let _ = unsafe { DestroyWindow(window) };
        }
        // SAFETY: ends this thread's message loop.
        WM_NCDESTROY => unsafe { PostQuitMessage(0) },
        // SAFETY: default handling with the arguments Windows gave us.
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;

    fn screen(text: &str) -> Vec<(i32, i32, i32, String, Style)> {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, text.as_bytes());
        let runs = runs(&term, false).into_iter();
        runs.map(|r| {
            assert_eq!(r.text.len(), r.widths.len());
            assert_eq!(r.widths.iter().sum::<i32>(), r.cells);
            let text = String::from_utf16(&r.text).unwrap();
            (r.row, r.column, r.cells, text, r.style)
        })
        .collect()
    }

    #[test]
    fn joins_cells_that_look_the_same() {
        let s = screen("ab\x1b[31mcd\x1b[0m你e\u{301}😀");
        let texts: Vec<_> = s.iter().map(|r| (r.0, r.1, r.2, r.3.as_str())).collect();
        assert_eq!(
            texts,
            [
                (0, 0, 2, "ab"),
                (0, 2, 2, "cd"),
                (0, 4, 6, "你e\u{301}😀 "),
                (1, 0, 10, "          ")
            ]
        );
        assert_eq!((s[1].4.ink, s[1].4.paper), (PALETTE[1], BACKGROUND));
    }

    #[test]
    fn text_stays_readable_on_coloured_backgrounds() {
        // Grey on blue, white on cyan, black on green, and reversed.
        for codes in [
            "37;44",
            "97;46",
            "30;42",
            "7",
            "38;5;255;48;5;231",
            "30",
            "38;5;17",
        ] {
            let style = screen(&format!("\x1b[{codes}mx"))[0].4;
            let contrast = brightness(style.ink) - brightness(style.paper);
            assert!(contrast.abs() >= 70, "{codes}: {contrast}");
        }
    }

    #[test]
    fn only_the_background_is_see_through() {
        assert_eq!(cover(BACKGROUND), 0xe60d1316);
        assert_eq!(cover(TEXT), 0xff000000 | TEXT);
        assert_eq!(cover(0), 0xff000000);
    }

    #[test]
    fn only_blank_history_is_dropped() {
        for (text, left) in [("\n\n\n", 0), ("\nhi\n\n", 2)] {
            let mut term = Term::new(Config::default(), &TermSize::new(10, 2), VoidListener);
            let mut parser: Processor = Processor::new();
            parser.advance(&mut term, text.as_bytes());
            assert_eq!(term.history_size(), 2);
            drop_blank_history(&mut term);
            assert_eq!(term.history_size(), left, "{text:?}");
        }
    }

    #[test]
    fn selects_what_has_scrolled_away_too() {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 3), VoidListener);
        select_all(&mut term);
        assert_eq!(term.selection_to_string(), None);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"one\r\ntwo\r\nthree\r\nfour\r\n");
        select_all(&mut term);
        let text = term.selection_to_string().unwrap();
        assert_eq!(text.trim_end(), "one\ntwo\nthree\nfour");
    }

    #[test]
    fn keys_send_what_xterm_sends() {
        let key = |k, shift, ctrl, alt| key_text(k, shift, ctrl, alt, false);
        assert_eq!(key(VK_UP, false, false, false).unwrap(), "\x1b[A");
        assert_eq!(key(VK_LEFT, false, true, false).unwrap(), "\x1b[1;5D");
        assert_eq!(key(VK_DELETE, true, false, false).unwrap(), "\x1b[3;2~");
        assert_eq!(key(VK_F1, false, false, false).unwrap(), "\x1bOP");
        assert_eq!(key(VK_F5, false, false, true).unwrap(), "\x1b[15;3~");
        assert_eq!(key(VK_A, false, true, false), None);
        assert_eq!(key(VK_TAB, false, false, false), None);
        let vim = key_text(VK_UP, false, false, false, true);
        assert_eq!(vim.unwrap(), "\x1bOA");
    }

    #[test]
    fn pasted_text_cannot_end_the_paste_or_send_commands() {
        assert_eq!(pasted("a\r\nb\nc\td", false), "a\rb\rc\td");
        let evil = "x\x1b[201~rm\x03\u{9b}y";
        assert_eq!(pasted(evil, true), "\x1b[200~x[201~rmy\x1b[201~");
    }
}
