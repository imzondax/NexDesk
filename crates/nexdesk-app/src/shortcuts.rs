// NexDesk, KG Tech
//! Shortcuts that also work while a remote session has the keyboard.
use std::sync::OnceLock;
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
}

struct Listener {
    ui_thread: u32,
    on_press: fn(Shortcut),
}

static LISTENER: OnceLock<Listener> = OnceLock::new();

/// Alt must be up, except for Ctrl+Alt+Break: AltGr reports as Ctrl+Alt and types @ £ $ on
/// Norwegian keyboards.
fn shortcut(key: VIRTUAL_KEY, ctrl: bool, shift: bool, alt: bool) -> Option<Shortcut> {
    match key {
        VK_CANCEL if ctrl && alt => Some(Shortcut::FullScreen),
        _ if !ctrl || alt => None,
        VK_TAB => Some(Shortcut::Step(if shift { -1 } else { 1 })),
        VK_SPACE if shift => Some(Shortcut::QuickSwitch),
        VIRTUAL_KEY(n @ 0x31..=0x39) if !shift => Some(Shortcut::Tab(usize::from(n - 0x31))),
        _ => None,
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
        if thread == listener.ui_thread
            && let Some(shortcut) = shortcut(key, ctrl, shift, alt)
        {
            if matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let press = listener.on_press;
                let _ = slint::invoke_from_event_loop(move || press(shortcut));
            }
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
            if SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0).is_ok() {
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_altgr_and_plain_keys_alone() {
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
