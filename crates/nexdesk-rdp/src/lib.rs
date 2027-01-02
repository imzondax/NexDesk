// NexDesk, ZNDX Software
//! RDP sessions and terminals as native child windows, behind an engine-neutral interface.
mod doctor;
mod files;
mod line;
mod log;
mod mstscax;
mod remote;
mod scan;
mod ssh;
mod terminal;
mod wake;

pub use doctor::{Finding, Service, examine};
pub use files::{Entry, Files, inside};
pub use line::{Line, open_line, serial_ports};
pub use mstscax::{MstscaxEngine, open_through_ssh};
pub use remote::{Done, Progress, REMOTING, Task, Trouble, linux, windows};
pub use scan::{Found, addresses, look, own_network};
pub use ssh::{Ask, Question, SshTarget, askpass, open_ssh};
pub use wake::{find_mac, wake};
use zeroize::Zeroizing;

/// The RD Gateway or the SSH jump host, and how to sign in there.
/// Deliberately has no `Debug`, so a password cannot end up in a log by accident.
pub struct Gateway {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// UTF-16. Empty for an SSH key, and when the user has to be asked.
    pub password: Zeroizing<Vec<u16>>,
}

/// Who signs in, and what the server gets of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SignIn {
    /// With the password in the target.
    #[default]
    Password,
    /// Windows finds the login, and asks for it when it has to.
    Windows,
    /// With the password in the target, which the server does not get.
    RestrictedAdmin,
    /// With the login of the Windows user, which the server does not get.
    CredentialGuard,
}

/// Deliberately has no `Debug`, so a password cannot end up in a log by accident.
pub struct Target {
    pub host: String,
    pub port: u16,
    /// `user`, `DOMAIN\user` or `user@domain`.
    pub username: String,
    /// UTF-16. Wiped as soon as the engine has passed it on.
    pub password: Zeroizing<Vec<u16>>,
    pub gateway: Option<Gateway>,
    /// Fixed remote resolution. `None` follows the window size.
    pub resolution: Option<(u16, u16)>,
    /// Refuse servers without Network Level Authentication.
    pub require_nla: bool,
    /// Let the server read and change files on this computer's drives.
    pub share_drives: bool,
    /// Let the server read and set this computer's clipboard.
    pub share_clipboard: bool,
    pub share_printers: bool,
    pub share_smart_cards: bool,
    /// Play the server's sound on this computer.
    pub sound: bool,
    /// Open the administrative session.
    pub admin: bool,
    pub sign_in: SignIn,
}

/// Physical pixels, relative to the parent window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortProblem {
    Missing,
    /// Another program has it.
    InUse,
    /// A Bluetooth device that is off or too far away.
    Silent,
    /// It cannot run with these settings.
    Settings,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failure {
    /// It was the gateway or the jump host that failed, not the server.
    pub gateway: bool,
    /// The server rejected the user name or password.
    pub bad_login: bool,
    /// The password that was used is wrong, so it must not be sent again.
    pub wrong_password: bool,
    /// The server does not accept any password.
    pub no_password: bool,
    /// The server did not answer at all.
    pub unreachable: bool,
    /// The user was already signed in when this happened.
    pub ended: bool,
    /// The network took the session away, so it is worth trying again.
    pub dropped: bool,
    /// Windows' SSH client is missing or too old.
    pub no_ssh: bool,
    /// Why the serial port could not be opened.
    pub port: Option<PortProblem>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The server's screen is there, which may still ask the user something. `verified` tells whether the server proved its identity.
    Connected {
        verified: bool,
    },
    /// The network dropped and the engine is trying again by itself.
    Reconnecting,
    Reconnected,
    /// The user pressed the engine's own shortcut to leave full screen.
    LeaveFullScreen,
    /// The session has the keyboard in full screen, and the engine now sees every key first.
    KeyboardTaken,
    /// Always the last event, sent once everything is cleaned up. `None` means a normal end.
    Closed(Option<Failure>),
}

pub trait RdpEngine {
    /// Starts connecting and returns at once. Events arrive on another thread.
    fn open(
        &self,
        parent: isize,
        bounds: Bounds,
        target: Target,
        on_event: Box<dyn Fn(Event) + Send>,
    ) -> Box<dyn RdpSession>;
}

/// No call waits for the session, so a hung one cannot block the caller.
pub trait RdpSession {
    fn place(&self, bounds: Bounds);
    fn set_visible(&self, visible: bool);
    fn focus(&self);
    /// Tells the session that the app is in full screen, where Alt+Tab and the Windows key go to the server.
    fn set_full_screen(&self, full: bool);
    fn send_ctrl_alt_del(&self);
    fn disconnect(&self);
}
