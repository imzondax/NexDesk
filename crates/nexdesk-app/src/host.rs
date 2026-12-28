// NexDesk, KG Tech
//! The native side of the main window: its handle, and the messages Slint does not expose.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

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

pub fn activate() {
    // SAFETY: activating our own window; failure is harmless.
    let _ = unsafe { SetForegroundWindow(hwnd()) };
}

/// Whether Windows has (transparency effects, animation effects) turned on.
pub fn effects() -> (bool, bool) {
    let (mut glass, mut size) = (1u32, 4u32);
    let mut motion = BOOL(1);
    // SAFETY: the buffers match the sizes and types asked for. A failure keeps the defaults.
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut glass).cast()),
            Some(&mut size),
        );
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut motion).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    (glass != 0, motion.as_bool())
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
