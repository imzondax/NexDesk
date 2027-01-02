// NexDesk, ZNDX Software
//! Shortcuts that also work while a remote session has the keyboard.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shortcut {
    /// The n-th tab, counted from 0.
    Tab(usize),
    /// Forward (1) or backward (-1).
    Step(isize),
    QuickSwitch,
    FullScreen,
    CloseTab,
}

const WM_GO_FIRST: u32 = WM_APP;

struct Listener {
    ui_thread: u32,
    on_press: fn(Shortcut),
}

/// The key of the shortcut that is held down, or 0. Only the hook thread uses it.
static HELD: AtomicU32 = AtomicU32::new(0);
/// The hook's thread, once it runs.
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
/// A terminal is on screen. A remote desktop gets its keys itself, and a terminal has no use for them.
pub static TERMINAL: AtomicBool = AtomicBool::new(false);
static LISTENER: OnceLock<Listener> = OnceLock::new();

/// Alt must be up, except for Ctrl+Alt+Break: AltGr reports as Ctrl+Alt and types @ £ $ on
/// Norwegian keyboards.
fn shortcut(
    key: VIRTUAL_KEY,
    ctrl: bool,
    shift: bool,
    alt: bool,
    terminal: bool,
) -> Option<Shortcut> {
    match key {
        VK_F11 if terminal && !ctrl && !shift && !alt => Some(Shortcut::FullScreen),
        VK_CANCEL if ctrl && alt => Some(Shortcut::FullScreen),
        _ if !ctrl || alt => None,
        VK_TAB => Some(Shortcut::Step(if shift { -1 } else { 1 })),
        VK_T if shift && terminal => Some(Shortcut::QuickSwitch),
        VK_W if shift && terminal => Some(Shortcut::CloseTab),
        VK_SPACE if shift => Some(Shortcut::QuickSwitch),
        VIRTUAL_KEY(n @ 0x31..=0x39) if !shift => Some(Shortcut::Tab(usize::from(n - 0x31))),
        _ => None,
    }
}

/// Decides about one key event: the key held from now on, whether to keep the event from everyone
/// else, and what to do. Only the release of a key that was kept is kept too, or it would stay down.
fn react(
    held: u32,
    key: u32,
    down: bool,
    shortcut: Option<Shortcut>,
) -> (u32, bool, Option<Shortcut>) {
    match (down, held == key, shortcut) {
        (false, true, _) => (0, true, None),
        (false, false, _) | (true, false, None) => (held, false, None),
        (true, false, _) => (key, true, shortcut),
        // Windows repeats a held key. Only going through the tabs makes sense more than once.
        (true, true, Some(Shortcut::Step(_))) => (held, true, shortcut),
        (true, true, _) => (held, true, None),
    }
}

extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0
        && let Some(listener) = LISTENER.get()
    {
        // SAFETY: for code >= 0 Windows passes a valid KBDLLHOOKSTRUCT; the other calls only read state.
        let (key, thread, ctrl, shift, alt) = unsafe {
            let down = |key: VIRTUAL_KEY| GetAsyncKeyState(key.0.into()) < 0;
            let info = &*(l.0 as *const KBDLLHOOKSTRUCT);
            (
                VIRTUAL_KEY(info.vkCode as u16),
                GetWindowThreadProcessId(GetForegroundWindow(), None),
                down(VK_CONTROL),
                down(VK_SHIFT),
                down(VK_MENU),
            )
        };
        let shortcut = shortcut(key, ctrl, shift, alt, TERMINAL.load(Relaxed))
            .filter(|_| thread == listener.ui_thread);
        let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let (held, keep, act) = react(HELD.load(Relaxed), key.0.into(), down, shortcut);
        HELD.store(held, Relaxed);
        if let Some(shortcut) = act {
            let press = listener.on_press;
            let _ = slint::invoke_from_event_loop(move || press(shortcut));
        }
        if keep {
            return LRESULT(1);
        }
    }
    // SAFETY: forwards the event unchanged.
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Call on the UI thread once the event loop runs. `on_press` runs on the UI thread.
pub fn listen(on_press: fn(Shortcut)) {
    // SAFETY: only reads the thread id.
    let ui_thread = unsafe { GetCurrentThreadId() };
    let _ = LISTENER.set(Listener {
        ui_thread,
        on_press,
    });
    // winit registers for raw keyboard input, which stops our own hook from firing.
    let keyboard = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: RIDEV_REMOVE,
        ..Default::default()
    };
    // SAFETY: the slice is valid and RIDEV_REMOVE requires the null target it has.
    let _ = unsafe { RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32) };
    // Own thread, so a busy UI never delays typing in the rest of Windows.
    std::thread::spawn(|| {
        // SAFETY: installs a hook whose callback is a static function, then pumps messages for it.
        // Without the hook NexDesk still works by mouse, so a failure is not fatal.
        unsafe {
            let install = || SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0);
            if let Ok(mut current) = install() {
                HOOK_THREAD.store(GetCurrentThreadId(), Relaxed);
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    if message.message == WM_GO_FIRST
                        && let Ok(new) = install()
                    {
                        let _ = UnhookWindowsHookEx(std::mem::replace(&mut current, new));
                    }
                }
            }
        }
    });
}

/// Windows asks the newest hook first, and a session in full screen installs its own.
pub fn go_first() {
    // SAFETY: posts a plain message. It fails harmlessly while the thread has no queue.
    let _ =
        unsafe { PostThreadMessageW(HOOK_THREAD.load(Relaxed), WM_GO_FIRST, WPARAM(0), LPARAM(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_shortcut_acts_once_and_other_keys_are_released() {
        let quick = Some(Shortcut::QuickSwitch);
        assert_eq!(react(0, 32, true, quick), (32, true, quick));
        assert_eq!(react(32, 32, true, quick), (32, true, None));
        assert_eq!(react(32, 32, true, None), (32, true, None)); // Ctrl was let go first.
        assert_eq!(react(32, 32, false, None), (0, true, None));
        let step = Some(Shortcut::Step(1));
        assert_eq!(react(9, 9, true, step), (9, true, step));
        // "1" pressed on its own and released after Ctrl went down.
        assert_eq!(
            react(0, 49, false, Some(Shortcut::Tab(0))),
            (0, false, None)
        );
    }

    #[test]
    fn a_remote_desktop_keeps_the_keys_of_terminals() {
        for (key, ctrl, act) in [
            (VK_F11, false, Shortcut::FullScreen),
            (VK_T, true, Shortcut::QuickSwitch),
            (VK_W, true, Shortcut::CloseTab),
        ] {
            assert_eq!(shortcut(key, ctrl, ctrl, false, true), Some(act));
            assert_eq!(shortcut(key, ctrl, ctrl, false, false), None);
            // Ctrl+T and Ctrl+W mean something in a shell.
            assert_eq!(shortcut(key, true, false, false, true), None);
        }
    }

    #[test]
    fn leaves_altgr_and_plain_keys_alone() {
        let shortcut = |key, ctrl, shift, alt| shortcut(key, ctrl, shift, alt, false);
        let two = VIRTUAL_KEY(0x32);
        assert_eq!(shortcut(two, true, false, false), Some(Shortcut::Tab(1)));
        assert_eq!(shortcut(two, true, false, true), None); // AltGr+2 types @
        assert_eq!(shortcut(two, false, false, false), None);
        assert_eq!(
            shortcut(VK_TAB, true, true, false),
            Some(Shortcut::Step(-1))
        );
        assert_eq!(shortcut(VK_TAB, false, false, true), None); // Alt+Tab
        assert_eq!(shortcut(VK_SPACE, true, false, false), None);
        assert_eq!(
            shortcut(VK_SPACE, true, true, false),
            Some(Shortcut::QuickSwitch)
        );
        assert_eq!(
            shortcut(VK_CANCEL, true, false, true),
            Some(Shortcut::FullScreen)
        );
    }
}
