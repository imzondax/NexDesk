// NexDesk, ZNDX Software
//! The native side of the main window: its handle, and the messages Slint does not expose.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OPEN_FILENAME_FLAGS, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, s, w};

#[derive(Default)]
struct Host {
    window: Cell<isize>,
    /// A session had the keyboard when the user left the app.
    session_had_focus: Cell<bool>,
    on_layout: RefCell<Option<Box<dyn Fn()>>>,
    on_activate: Cell<Option<fn()>>,
    on_look: Cell<Option<fn()>>,
}

thread_local! {
    static HOST: Host = Host::default();
}

fn native(window: &slint::Window) -> Option<HWND> {
    match window.window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Returns false while the native window does not exist yet.
pub fn attach(window: &slint::Window) -> bool {
    let Some(handle) = native(window) else {
        return false;
    };
    HOST.with(|h| h.window.set(handle.0 as isize));
    round_corners(handle);
    set_icon(handle);
    // SAFETY: the window belongs to this thread and `messages` is a static function.
    unsafe { SetWindowSubclass(hwnd(), Some(messages), 1, 0) }.as_bool()
}

pub fn on_layout(callback: impl Fn() + 'static) {
    HOST.with(|h| *h.on_layout.borrow_mut() = Some(Box::new(callback)));
}

pub fn on_activate(callback: fn()) {
    HOST.with(|h| h.on_activate.set(Some(callback)));
}

/// Windows' colours, transparency or animations changed.
pub fn on_look(callback: fn()) {
    HOST.with(|h| h.on_look.set(Some(callback)));
}

/// Uses the icon in the exe, which has a sharp version for each size.
fn set_icon(window: HWND) {
    let sizes = [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)];
    // SAFETY: icon 1 is in this exe, and Windows owns shared icons. Without it, the default stays.
    unsafe {
        let Ok(exe) = GetModuleHandleW(None) else {
            return;
        };
        for (kind, metric) in sizes {
            let size = GetSystemMetricsForDpi(metric, GetDpiForWindow(window));
            let name = PCWSTR(std::ptr::without_provenance(1));
            if let Ok(icon) = LoadImageW(Some(exe.into()), name, IMAGE_ICON, size, size, LR_SHARED)
            {
                let (kind, icon) = (WPARAM(kind as usize), LPARAM(icon.0 as isize));
                SendMessageW(window, WM_SETICON, Some(kind), Some(icon));
            }
        }
    }
}

/// Gives the memory that only starting needed back to Windows. What is still in use returns when
/// it is touched, without reading the disk.
pub fn release_startup_memory() {
    // SAFETY: the pseudo handle is always valid, and these sizes ask Windows to trim. Failure is harmless.
    let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

/// Whether the windows behind show, blurred, where the main window is not fully painted.
pub fn see_through(on: bool) {
    // SAFETY: passes a valid structure, and the region is deleted after use. Failure only leaves
    // the window as it was.
    unsafe {
        // An empty region: nothing is blurred.
        let region = CreateRectRgn(0, 0, -1, -1);
        // With a region, turning it off leaves remote desktops see-through.
        let flags = if on {
            DWM_BB_ENABLE | DWM_BB_BLURREGION
        } else {
            DWM_BB_ENABLE
        };
        let blur = DWM_BLURBEHIND {
            dwFlags: flags,
            fEnable: on.into(),
            hRgnBlur: region,
            ..Default::default()
        };
        let _ = DwmEnableBlurBehindWindow(hwnd(), &blur);
        let _ = DeleteObject(region.into());
    }
    blur(on);
}

/// Blurs what is behind the window. Windows' documented blur, DWMWA_SYSTEMBACKDROP_TYPE, paints so
/// much grey on top that nothing shows through. Without this function, what is behind is sharp.
fn blur(on: bool) {
    #[repr(C)]
    struct Accent {
        state: u32,
        flags: u32,
        color: u32,
        animation: u32,
    }
    #[repr(C)]
    struct Attribute {
        id: u32,
        data: *mut Accent,
        size: usize,
    }
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
    type SetAttribute = unsafe extern "system" fn(HWND, *mut Attribute) -> BOOL;

    let mut accent = Accent {
        state: if on { ACCENT_ENABLE_BLURBEHIND } else { 0 },
        flags: 0,
        color: 0,
        animation: 0,
    };
    let mut attribute = Attribute {
        id: WCA_ACCENT_POLICY,
        data: &raw mut accent,
        size: size_of::<Accent>(),
    };
    // SAFETY: user32.dll stays loaded, and the function has had this form since Windows 10. It reads
    // the structures before it returns.
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return;
        };
        if let Some(set) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) {
            let set: SetAttribute = std::mem::transmute(set);
            let _ = set(hwnd(), &raw mut attribute);
        }
    }
}

fn round_corners(window: HWND) {
    let round = DWMWCP_ROUND;
    // SAFETY: passes a valid value with its size. Windows 10 refuses it, which is fine.
    let _ = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const round).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
}

/// Keeps a small window above the main window and its sessions. `keyboard`: give it the keyboard
/// now; otherwise it never takes it. Returns false while the native window does not exist yet.
pub fn float(window: &slint::Window, keyboard: bool) -> bool {
    let Some(small) = native(window) else {
        return false;
    };
    round_corners(small);
    let style = if keyboard {
        WS_EX_TOOLWINDOW
    } else {
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    };
    // SAFETY: both windows belong to this thread.
    unsafe {
        let old = GetWindowLongPtrW(small, GWL_EXSTYLE);
        SetWindowLongPtrW(small, GWL_EXSTYLE, old | style.0 as isize);
        SetWindowLongPtrW(small, GWLP_HWNDPARENT, handle());
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE;
        let _ = SetWindowPos(small, Some(HWND_TOP), 0, 0, 0, 0, flags);
        if keyboard {
            let _ = SetForegroundWindow(small);
        } else {
            let _ = SetWindowSubclass(small, Some(never_active), 1, 0);
            activate();
        }
    }
    true
}

/// Windows activates even a WS_EX_NOACTIVATE window when it is first shown.
extern "system" fn never_active(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if message == WM_ACTIVATE && w.0 & 0xffff != 0 {
        let _ = slint::invoke_from_event_loop(activate);
    }
    // SAFETY: passes the message on to winit's window procedure.
    unsafe { DefSubclassProc(window, message, w, l) }
}

/// True when NexDesk already runs for this user, and then shows its window.
pub fn already_running() -> bool {
    // SAFETY: static names. The handle stays open on purpose, until this process ends.
    unsafe {
        let Ok(_only) = CreateMutexW(None, false, w!("no.kgtech.nexdesk")) else {
            return false;
        };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return false;
        }
        if let Ok(window) = FindWindowW(w!("Window Class"), w!("NexDesk")) {
            if IsIconic(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            let _ = SetForegroundWindow(window);
        }
    }
    true
}

/// Lets the user choose a private key. Blocks until the dialog closes.
pub fn pick_key_file(owner: isize) -> Option<String> {
    let folder = std::env::home_dir().map(|h| h.join(".ssh"));
    let file = open_files(owner, folder.unwrap_or_default(), "*.*", false).pop()?;
    Some(file.to_string_lossy().into_owned())
}

/// Lets the user choose files such as "*.rdp;*.csv". Blocks until the dialog closes.
pub fn open_files(owner: isize, folder: PathBuf, filter: &str, many: bool) -> Vec<PathBuf> {
    let many = if many {
        OFN_ALLOWMULTISELECT
    } else {
        Default::default()
    };
    let flags = OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_EXPLORER | many;
    file_dialog(owner, folder, filter, "", flags, GetOpenFileNameW)
}

/// Lets the user choose where to save a file. Blocks until the dialog closes.
pub fn save_file(owner: isize, name: &str) -> Option<PathBuf> {
    // Only with an ending of its own, or Windows would add one.
    let filter = match name.rsplit_once('.') {
        Some((_, ending)) => format!("*.{ending}"),
        None => "*.*".into(),
    };
    let folder = PathBuf::new();
    file_dialog(
        owner,
        folder,
        &filter,
        name,
        OFN_OVERWRITEPROMPT,
        GetSaveFileNameW,
    )
    .pop()
}

fn file_dialog(
    owner: isize,
    folder: PathBuf,
    filter: &str,
    name: &str,
    flags: OPEN_FILENAME_FLAGS,
    show: unsafe fn(*mut OPENFILENAMEW) -> BOOL,
) -> Vec<PathBuf> {
    let mut path: Vec<u16> = name.encode_utf16().collect();
    // Room for many files.
    path.resize(0x8000, 0);
    let folder = HSTRING::from(folder.as_path());
    let extension = HSTRING::from(filter.trim_start_matches("*.").trim_matches('*'));
    // What the user sees, and what Windows looks for.
    let filter = HSTRING::from(format!("{filter}\0{filter}\0"));
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(owner as *mut _),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        lpstrInitialDir: PCWSTR(folder.as_ptr()),
        lpstrDefExt: PCWSTR(extension.as_ptr()),
        Flags: flags | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: every pointer is to a local that outlives the call, and the size is the buffer's own.
    if !unsafe { show(&mut dialog) }.as_bool() {
        return Vec::new();
    }
    let parts = path.split(|c| *c == 0).take_while(|part| !part.is_empty());
    let mut parts: Vec<PathBuf> = parts.map(|p| OsString::from_wide(p).into()).collect();
    // Several files come as their folder and then their names.
    if parts.len() > 1 {
        let folder = parts.remove(0);
        parts.iter_mut().for_each(|name| *name = folder.join(&name));
    }
    parts
}

pub fn activate() {
    // SAFETY: activating our own window; failure is harmless.
    let _ = unsafe { SetForegroundWindow(hwnd()) };
}

/// One of Windows' choices under Personalisation, Colours. They are on until the user turns them off.
fn personalised(name: PCWSTR) -> bool {
    let (mut on, mut size) = (1u32, 4u32);
    // SAFETY: the buffer matches the size and type asked for. A failure keeps the default.
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut on).cast()),
            Some(&mut size),
        );
    }
    on != 0
}

/// Whether Windows shows apps in dark colours.
pub fn dark() -> bool {
    !personalised(w!("AppsUseLightTheme"))
}

/// Whether Windows has (transparency effects, animation effects) turned on.
pub fn effects() -> (bool, bool) {
    let mut motion = BOOL(1);
    // SAFETY: the buffer matches the type asked for. A failure keeps the default.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut motion).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    (personalised(w!("EnableTransparency")), motion.as_bool())
}

pub fn handle() -> isize {
    HOST.with(|h| h.window.get())
}

fn hwnd() -> HWND {
    HWND(handle() as *mut _)
}

pub fn is_active(window: &slint::Window) -> bool {
    // SAFETY: only reads which window of this thread is active.
    native(window) == Some(unsafe { GetActiveWindow() })
}

/// Whether the session gets the keyboard the next time the main window is activated.
pub fn focus_session_later(session: bool) {
    HOST.with(|h| h.session_had_focus.set(session));
}

/// Gives the keyboard back to the Slint window. Waits for the session that has it now.
pub fn take_focus() {
    // SAFETY: the window belongs to this thread.
    unsafe {
        if GetActiveWindow() == hwnd() && GetFocus() != hwnd() {
            let _ = SetFocus(Some(hwnd()));
        }
    }
}

extern "system" fn messages(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let activated = message == WM_ACTIVATE && w.0 & 0xffff != 0;
    if message == WM_ACTIVATE && !activated {
        // SAFETY: only reads focus state.
        let session = unsafe { IsChild(window, GetFocus()) }.as_bool();
        HOST.with(|h| h.session_had_focus.set(session));
    }
    // In full screen the window has no frame, and Windows paints an old-style title bar on top.
    // SAFETY: only reads the window's style.
    let frame = unsafe { GetWindowLongPtrW(window, GWL_STYLE) } as u32 & WS_CAPTION.0 != 0;
    let l = match message {
        WM_NCPAINT if !frame => return LRESULT(0),
        WM_NCACTIVATE if !frame => LPARAM(-1), // Documented as: do not paint the frame.
        _ => l,
    };
    // SAFETY: passes the message on to winit's window procedure.
    let result = unsafe { DefSubclassProc(window, message, w, l) };
    match message {
        WM_SIZE | WM_DPICHANGED => HOST.with(|h| {
            if let Some(callback) = &*h.on_layout.borrow() {
                callback();
            }
        }),
        WM_ACTIVATE if activated => HOST.with(|h| {
            if h.session_had_focus.take()
                && let Some(callback) = h.on_activate.get()
            {
                callback();
            }
        }),
        WM_SETTINGCHANGE => {
            if let Some(callback) = HOST.with(|h| h.on_look.get()) {
                callback();
            }
        }
        // A click outside the session does not move the keyboard by itself.
        WM_LBUTTONDOWN => take_focus(),
        _ => {}
    }
    result
}
