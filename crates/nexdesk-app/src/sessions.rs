// NexDesk, KG Tech
//! Tabs: connecting, showing and closing sessions. Everything here runs on the UI thread.
use crate::ui::{App, MainWindow, Popup, Session, Status, View};
use crate::worker::{Command, Reply};
use crate::{
    STATE, address, check_servers, handle, host, overlays, send, set_rows, shortcuts, show_list,
    shown_kind, ui, worker,
};
use nexdesk_core::{Connection, Kind};
use nexdesk_credentials::{Credential, CredentialError, CredentialStore, WindowsStore, prompt};
use nexdesk_rdp::{
    Ask, Bounds, Event, Failure, Line, MstscaxEngine, PortProblem, Question, RdpEngine, RdpSession,
    SshTarget, Target, open_line, open_ssh,
};
use slint::{CloseRequestResponse, ComponentHandle, Timer, VecModel};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;
use zeroize::Zeroizing;

/// One tab.
struct Entry {
    id: i64,
    /// Tells a new session from late events of an old one.
    generation: u64,
    /// `None` while signing in and after a failure.
    session: Option<Box<dyn RdpSession>>,
    status: Status,
    verified: bool,
    failure: Option<Failure>,
    /// Why Windows did not save or delete the login, shown once connected.
    not_saved: Option<CredentialError>,
}

/// A connection waits until the user has answered this. Dropping it cancels the connection.
struct Asked {
    id: i64,
    generation: u64,
    question: Question,
    answer: SyncSender<()>,
}

pub struct Sessions {
    tabs: Vec<Entry>,
    /// Closed tabs whose session is still disconnecting.
    closing: Vec<Entry>,
    active: Option<i64>,
    view: View,
    full: bool,
    generation: u64,
    quitting: bool,
    asked: Vec<Asked>,
    model: Rc<VecModel<Session>>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            closing: Vec::new(),
            active: None,
            view: View::Home,
            full: false,
            generation: 0,
            quitting: false,
            asked: Vec::new(),
            model: Rc::default(),
        }
    }
}

impl Sessions {
    pub fn ids(&self) -> Vec<i64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    pub fn model(&self) -> Rc<VecModel<Session>> {
        self.model.clone()
    }

    fn tab(&mut self, id: i64, generation: u64) -> Option<&mut Entry> {
        self.tabs
            .iter_mut()
            .find(|t| t.id == id && t.generation == generation)
    }

    /// The tab on screen.
    fn shown(&self) -> Option<&Entry> {
        let active = self.active.filter(|_| self.view == View::Session)?;
        self.tabs.iter().find(|t| t.id == active)
    }

    /// Removes a tab and moves to its neighbour, or home when it was the last one.
    fn remove(&mut self, id: i64) -> Option<Entry> {
        let index = self.tabs.iter().position(|t| t.id == id)?;
        let removed = self.tabs.remove(index);
        if self.active == Some(id) {
            let next = index.min(self.tabs.len().saturating_sub(1));
            self.active = self.tabs.get(next).map(|t| t.id);
            if self.active.is_none() && self.view == View::Session {
                self.view = View::Home;
            }
        }
        Some(removed)
    }
}

pub fn status_of(sessions: &Sessions, id: Option<i64>) -> Status {
    let tab = sessions.tabs.iter().find(|t| Some(t.id) == id);
    tab.map_or(Status::None, |t| t.status)
}

/// Switches to a connection's tab, or connects when it has none.
pub fn open(window: &MainWindow, id: i64) {
    if STATE.with_borrow(|s| s.sessions.ids().contains(&id)) {
        go(window, id);
    } else {
        connect(window, id);
    }
}

pub fn go(window: &MainWindow, id: i64) {
    STATE.with_borrow_mut(|s| {
        s.sessions.active = Some(id);
        s.sessions.view = View::Session;
    });
    window.global::<App>().set_popup(Popup::None);
    update_view(window);
}

pub fn go_to_tab(window: &MainWindow, index: usize) {
    let id = STATE.with_borrow(|s| s.sessions.tabs.get(index).map(|t| t.id));
    if let Some(id) = id {
        go(window, id);
    }
}

/// Moves `by` tabs, around the ends. From another page it goes back to the last tab.
pub fn step(window: &MainWindow, by: isize) {
    let index = STATE.with_borrow(|s| {
        let sessions = &s.sessions;
        let count = sessions.tabs.len() as isize;
        let now = sessions
            .tabs
            .iter()
            .position(|t| Some(t.id) == sessions.active)? as isize;
        let by = if sessions.view == View::Session {
            by
        } else {
            0
        };
        Some((now + by).rem_euclid(count) as usize)
    });
    if let Some(index) = index {
        go_to_tab(window, index);
    }
}

pub fn show(window: &MainWindow, view: View) {
    STATE.with_borrow_mut(|s| s.sessions.view = view);
    update_view(window);
}

pub fn toggle_full(window: &MainWindow) {
    STATE.with_borrow_mut(|s| {
        let live = s.sessions.shown().is_some_and(|t| t.status == Status::Live);
        s.sessions.full = !s.sessions.full && live;
    });
    update_view(window);
}

pub fn send_ctrl_alt_del(_: &MainWindow) {
    with_shown_session(|session| session.send_ctrl_alt_del());
}

pub fn retry(window: &MainWindow) {
    if let Some(id) = STATE.with_borrow(|s| s.sessions.active) {
        connect(window, id);
    }
}

fn connect(window: &MainWindow, id: i64) {
    let started = STATE.with_borrow_mut(|state| {
        let connection = state.connections.iter().find(|c| c.id == Some(id))?.clone();
        let sessions = &mut state.sessions;
        sessions.generation += 1;
        let mut entry = Entry {
            id,
            generation: sessions.generation,
            session: None,
            status: Status::Busy,
            verified: false,
            failure: None,
            not_saved: None,
        };
        let mut retry = false;
        match sessions.tabs.iter_mut().find(|t| t.id == id) {
            // A failed tab is used again. Any other tab is already connected or connecting.
            Some(tab) if tab.status == Status::Bad => {
                std::mem::swap(tab, &mut entry);
                retry = entry.failure.is_some_and(|f| f.bad_login);
            }
            Some(_) => return None,
            None => sessions.tabs.push(entry),
        }
        Some((connection, sessions.generation, retry))
    });
    let Some((connection, generation, retry)) = started else {
        return;
    };
    show_list(window);
    go(window, id);

    let message = sign_in_text(window, &connection);
    let parent = host::handle();
    let weak = window.as_weak();
    std::thread::spawn(move || {
        let login = if connection.kind.has_login() && connection.key_file.is_empty() {
            sign_in(id, &connection, parent, &message, retry)
        } else {
            // Only an encrypted key has a password, and ssh.exe asks for it then. The types without
            // a login need nothing.
            let key = Credential {
                username: connection.username.clone(),
                password: Zeroizing::default(),
            };
            Ok(Some((key, None)))
        };
        let _ = weak.upgrade_in_event_loop(move |window| match login {
            Ok(Some((login, not_saved))) => {
                start(&window, id, generation, connection, login, not_saved);
            }
            Ok(None) => closed(&window, id, generation, None),
            Err(e) => {
                let failure = Failure {
                    text: e.to_string(),
                    ..Default::default()
                };
                closed(&window, id, generation, Some(failure));
            }
        });
    });
}

fn sign_in_text(window: &MainWindow, connection: &Connection) -> String {
    let host = connection.host.as_str().into();
    window.global::<App>().invoke_sign_in_text(host).to_string()
}

/// Finds the login: the saved one, or what the user types, with the error if Windows could not save
/// or delete it. `None` means cancelled. Blocks.
fn sign_in(
    id: i64,
    connection: &Connection,
    parent: isize,
    message: &str,
    retry: bool,
) -> Result<Option<(Credential, Option<CredentialError>)>, CredentialError> {
    let store = WindowsStore::default();
    // When Credential Manager does not work, the user can still type the password.
    if !retry && let Ok(Some(saved)) = store.read(id) {
        return Ok(Some((saved, None)));
    }
    let username = crate::full_username(connection);
    let Some(answer) = prompt(parent, message, &username, retry, true)? else {
        return Ok(None);
    };
    let stored = if answer.remember {
        store.save(id, &answer.credential)
    } else {
        store.delete(id)
    };
    Ok(Some((answer.credential, stored.err())))
}

/// Asks for a login in the Windows dialog and saves it, without connecting.
pub fn save_login(window: &MainWindow, id: i64) {
    let connection =
        STATE.with_borrow(|s| s.connections.iter().find(|c| c.id == Some(id)).cloned());
    let Some(connection) = connection else { return };
    let message = sign_in_text(window, &connection);
    let parent = host::handle();
    let weak = window.as_weak();
    std::thread::spawn(move || {
        let username = crate::full_username(&connection);
        let result = prompt(parent, &message, &username, false, false).and_then(|answer| {
            answer.map_or(Ok(()), |a| WindowsStore::default().save(id, &a.credential))
        });
        let _ = weak.upgrade_in_event_loop(move |window| match result {
            Ok(()) => send(Command::Load),
            Err(e) => handle(&window, Reply::Failed(e.into())),
        });
    });
}

fn start(
    window: &MainWindow,
    id: i64,
    generation: u64,
    connection: Connection,
    login: Credential,
    not_saved: Option<CredentialError>,
) {
    let bounds = area(window);
    let weak = window.as_weak();
    let known_hosts = match worker::known_hosts() {
        Ok(file) => file,
        Err(e) => return handle(window, Reply::Failed(e.into())),
    };
    let ended = window.global::<App>().invoke_ended_text().to_string();
    let ask = ask(window, id, generation, &connection, &login.username);
    STATE.with_borrow_mut(|state| {
        let Some(tab) = state.sessions.tab(id, generation) else {
            return; // Closed while signing in.
        };
        tab.not_saved = not_saved;
        let on_event = Box::new(move |event| {
            let _ = weak.upgrade_in_event_loop(move |window| match event {
                Event::Connected { verified } => {
                    connected(&window, id, generation, verified, connection.fullscreen);
                }
                Event::Reconnecting => _ = set_status(&window, id, generation, Status::Retry),
                Event::Reconnected => _ = set_status(&window, id, generation, Status::Live),
                Event::KeyboardTaken => shortcuts::go_first(),
                Event::LeaveFullScreen => leave_full(&window, id),
                Event::Closed(failure) => closed(&window, id, generation, failure),
            });
        });
        if let Some(line) = line(&connection) {
            tab.session = Some(open_line(host::handle(), bounds, line, ended, on_event));
            return;
        }
        if connection.kind == Kind::Ssh {
            let target = SshTarget {
                host: connection.host,
                port: connection.port,
                username: login.username,
                password: login.password,
                key_file: connection.key_file,
                known_hosts,
            };
            tab.session = Some(open_ssh(host::handle(), bounds, target, ask, on_event));
            return;
        }
        let target = Target {
            host: connection.host,
            port: connection.port,
            username: login.username,
            password: login.password,
            resolution: connection.resolution,
            require_nla: connection.require_nla,
            share_drives: connection.share_drives,
            share_clipboard: connection.share_clipboard,
        };
        tab.session = Some(MstscaxEngine.open(host::handle(), bounds, target, on_event));
    });
}

/// What NexDesk connects to itself. `None` for the other types.
fn line(c: &Connection) -> Option<Line> {
    let (host, port) = (c.host.clone(), c.port);
    match c.kind {
        Kind::Rdp | Kind::Ssh => None,
        Kind::Telnet => Some(Line::Telnet { host, port }),
        Kind::Rlogin => Some(Line::Rlogin {
            host,
            port,
            username: c.username.clone(),
        }),
        Kind::Raw => Some(Line::Raw { host, port }),
        Kind::Serial => Some(Line::Serial {
            port: host,
            speed: c.serial.speed,
            data_bits: c.serial.data_bits,
            parity: c.serial.parity,
            stop_bits: c.serial.stop_bits,
            flow: c.serial.flow,
        }),
    }
}

/// Answers what ssh.exe asks during a connection. Runs on the connection's own thread.
fn ask(
    window: &MainWindow,
    id: i64,
    generation: u64,
    connection: &Connection,
    username: &str,
) -> Ask {
    let app = window.global::<App>();
    let key_text = app.invoke_key_text(connection.key_file.as_str().into());
    let (key_text, username) = (key_text.to_string(), username.to_owned());
    let server = connection.name.clone();
    let parent = host::handle();
    let weak = window.as_weak();
    Arc::new(move |question| match question {
        Question::Passphrase => {
            let store = WindowsStore::default();
            if let Ok(Some(saved)) = store.read(id) {
                return Some(saved.password);
            }
            let answer = prompt(parent, &key_text, &username, false, true).ok()??;
            if answer.remember {
                // Not saved means that NexDesk asks again the next time.
                let _ = store.save(id, &answer.credential);
            }
            Some(answer.credential.password)
        }
        Question::Text(text) => {
            let text = format!("{server}: {text}");
            let answer = prompt(parent, &text, &username, false, false).ok()??;
            Some(answer.credential.password)
        }
        question => {
            let (answer, answered) = sync_channel(1);
            let asked = Asked {
                id,
                generation,
                question,
                answer,
            };
            weak.upgrade_in_event_loop(move |window| {
                STATE.with_borrow_mut(|s| {
                    // Otherwise the tab was closed in the meantime.
                    if s.sessions.tab(id, generation).is_some() {
                        s.sessions.asked.push(asked);
                    }
                });
                show_question(&window);
            })
            .ok()?;
            answered.recv().ok().map(|()| Zeroizing::default())
        }
    })
}

/// Shows what the connection on screen asks. The others wait until the user goes to their tab.
pub fn show_question(window: &MainWindow) {
    let app = window.global::<App>();
    let asking = matches!(app.get_popup(), Popup::NewServer | Popup::ChangedKey);
    if !asking && app.get_popup() != Popup::None {
        return;
    }
    STATE.with_borrow(|state| {
        let sessions = &state.sessions;
        let shown = sessions.shown().map(|t| t.id);
        let Some(asked) = sessions.asked.iter().find(|a| Some(a.id) == shown) else {
            if asking {
                app.set_popup(Popup::None); // The server gave up waiting.
            }
            return;
        };
        let (popup, kind, old, new) = match &asked.question {
            Question::NewServer { kind, fingerprint } => (Popup::NewServer, kind, "", fingerprint),
            Question::ChangedKey { kind, old, new } => (Popup::ChangedKey, kind, &old[..], new),
            _ => return,
        };
        app.set_key_kind(kind.into());
        app.set_old_key(old.into());
        app.set_new_key(new.into());
        app.set_popup(popup);
    });
}

/// The user's answer to the question on screen. No cancels the connection, which closes its tab.
pub fn answer(window: &MainWindow, yes: bool) {
    let asked = STATE.with_borrow_mut(|state| {
        let sessions = &mut state.sessions;
        let shown = sessions.shown().map(|t| t.id);
        let index = sessions.asked.iter().position(|a| Some(a.id) == shown)?;
        Some(sessions.asked.remove(index))
    });
    if let Some(asked) = asked.filter(|_| yes) {
        let _ = asked.answer.send(());
    }
    window.global::<App>().set_popup(Popup::None);
}

fn set_status(window: &MainWindow, id: i64, generation: u64, status: Status) -> bool {
    let found = STATE.with_borrow_mut(|state| {
        let tab = state.sessions.tab(id, generation);
        tab.map(|t| t.status = status).is_some()
    });
    if found {
        show_list(window);
        update_view(window);
    }
    found
}

/// Does nothing when NexDesk itself left full screen, which the session reports too.
fn leave_full(window: &MainWindow, id: i64) {
    let on_screen =
        STATE.with_borrow(|s| s.sessions.full && s.sessions.shown().is_some_and(|t| t.id == id));
    if on_screen {
        toggle_full(window);
    }
}

fn connected(window: &MainWindow, id: i64, generation: u64, verified: bool, fullscreen: bool) {
    let first = STATE.with_borrow_mut(|state| {
        let tab = state.sessions.tab(id, generation)?;
        tab.verified = verified;
        (tab.status == Status::Busy).then(|| tab.not_saved.take())
    });
    // After a network drop this may come again, and then only the status counts.
    if set_status(window, id, generation, Status::Live)
        && let Some(not_saved) = first
    {
        send(Command::Used(id, not_saved));
        let shown = STATE
            .with_borrow(|s| !s.sessions.full && s.sessions.shown().is_some_and(|t| t.id == id));
        if fullscreen && shown {
            toggle_full(window);
        }
    }
}

fn closed(window: &MainWindow, id: i64, generation: u64, failure: Option<Failure>) {
    if failure.as_ref().is_some_and(|f| f.wrong_password) {
        // Sending a wrong password again and again can lock the account.
        send(Command::ForgetPassword(id));
    }
    let quit = STATE.with_borrow_mut(|state| {
        let sessions = &mut state.sessions;
        sessions.closing.retain(|t| t.generation != generation);
        sessions.asked.retain(|a| a.generation != generation);
        if let Some(tab) = sessions.tab(id, generation) {
            tab.session = None;
            if failure.is_some() {
                tab.status = Status::Bad;
                tab.failure = failure;
            } else {
                sessions.remove(id);
            }
        }
        sessions.quitting && sessions.closing.is_empty()
    });
    if quit {
        let _ = slint::quit_event_loop();
        return;
    }
    show_list(window);
    update_view(window);
}

pub fn close_shown(window: &MainWindow) {
    if let Some(id) = STATE.with_borrow(|s| s.sessions.shown().map(|t| t.id)) {
        close_tab(window, id);
    }
}

pub fn close_tab(window: &MainWindow, id: i64) {
    STATE.with_borrow_mut(|state| {
        let sessions = &mut state.sessions;
        sessions.asked.retain(|a| a.id != id);
        if let Some(tab) = sessions.remove(id) {
            disconnect(tab, &mut sessions.closing);
        }
    });
    show_list(window);
    update_view(window);
}

fn disconnect(tab: Entry, closing: &mut Vec<Entry>) {
    if let Some(session) = &tab.session {
        session.set_visible(false);
        session.disconnect();
        closing.push(tab);
    }
}

fn user_and_host(c: &Connection) -> String {
    if matches!(c.kind, Kind::Ssh | Kind::Rlogin) && !c.username.is_empty() {
        format!("{}@{}", c.username, address(c))
    } else if c.kind == Kind::Serial {
        let s = c.serial;
        let parity = ["N", "O", "E"][usize::from(s.parity.min(2))];
        let stop_bits = ["1", "1.5", "2"][usize::from(s.stop_bits.min(2))];
        format!("{} · {}{parity}{stop_bits}", address(c), s.data_bits)
    } else {
        address(c)
    }
}

/// Updates the tabs and the current session in the window. Returns the tab on screen.
pub fn refresh_tabs(window: &MainWindow) -> Option<i64> {
    let app = window.global::<App>();
    STATE.with_borrow_mut(|state| {
        let sessions = &mut state.sessions;
        let find = |id| state.connections.iter().find(|c| c.id == Some(id));
        let rows: Vec<Session> = sessions
            .tabs
            .iter()
            .map(|tab| Session {
                id: tab.id as i32,
                name: find(tab.id).map_or("", |c| &c.name).into(),
                host: find(tab.id).map(user_and_host).unwrap_or_default().into(),
                kind: find(tab.id).map_or(ui::Kind::Rdp, |c| shown_kind(c.kind)),
                with_key: find(tab.id).is_some_and(|c| !c.key_file.is_empty()),
                no_ssh: tab.failure.as_ref().is_some_and(|f| f.no_ssh),
                status: tab.status,
                verified: tab.verified,
                no_password: tab.failure.as_ref().is_some_and(|f| f.no_password),
                bad_login: tab.failure.as_ref().is_some_and(|f| f.bad_login),
                silent_port: match find(tab.id) {
                    Some(c) if tab.failure.as_ref().is_some_and(|f| f.unreachable) => c.port.into(),
                    _ => 0,
                },
                port_problem: match tab.failure.as_ref().and_then(|f| f.port) {
                    None => ui::PortProblem::None,
                    Some(PortProblem::Missing) => ui::PortProblem::Missing,
                    Some(PortProblem::InUse) => ui::PortProblem::InUse,
                    Some(PortProblem::Silent) => ui::PortProblem::Silent,
                    Some(PortProblem::Settings) => ui::PortProblem::Settings,
                },
                error: tab.failure.as_ref().map_or("", |f| &f.text).into(),
            })
            .collect();
        let index = rows
            .iter()
            .position(|row| Some(i64::from(row.id)) == sessions.active);
        app.set_view(sessions.view);
        app.set_current(index.map(|i| rows[i].clone()).unwrap_or_default());
        set_rows(&sessions.model, rows);
        app.set_tab_index(index.map_or(-1, |i| i as i32));
        let shown = sessions.shown().map(|t| t.id);
        let terminal = shown.and_then(find).is_some_and(|c| c.kind != Kind::Rdp);
        shortcuts::TERMINAL.store(terminal, Relaxed);
        shown
    })
}

/// Shows the right page, tab and session, and gives it the keyboard.
pub fn update_view(window: &MainWindow) {
    let app = window.global::<App>();
    let before = app.get_view();
    let shown = refresh_tabs(window);
    if before != View::Home && app.get_view() == View::Home {
        check_servers(window);
    }
    let active = host::is_active(window.window());
    let (full, live) = STATE.with_borrow_mut(|state| {
        let sessions = &mut state.sessions;
        sessions.full &= shown.is_some();
        let mut live = false;
        for tab in &sessions.tabs {
            if let Some(session) = &tab.session {
                let visible = Some(tab.id) == shown && tab.status == Status::Live;
                session.set_visible(visible);
                session.set_full_screen(sessions.full);
                live |= visible;
                if visible && active {
                    session.focus();
                }
            }
        }
        (sessions.full, live)
    });
    if app.get_full() != full {
        app.set_full(full);
        window.window().set_fullscreen(full);
    }
    if full {
        overlays::show_bar(window);
    } else {
        overlays::hide_bar();
    }
    if active {
        if !live {
            host::take_focus();
        }
    } else {
        // Taking the keyboard now would pull the user out of another window.
        host::focus_session_later(live);
    }
    show_question(window);
}

fn area(window: &MainWindow) -> Bounds {
    let scale = window.window().scale_factor();
    let pixels = |length: f32| (length * scale).round() as i32;
    Bounds {
        x: pixels(window.get_area_x()),
        y: pixels(window.get_area_y()),
        width: pixels(window.get_area_width()),
        height: pixels(window.get_area_height()),
    }
}

/// Fits every session to the content area.
pub fn place(window: &MainWindow) {
    let app = window.global::<App>();
    app.set_maximised(window.window().is_maximized());
    let bounds = area(window);
    if window.window().is_minimized() || bounds.width <= 0 || bounds.height <= 0 {
        return;
    }
    STATE.with_borrow(|state| {
        let sessions = state
            .sessions
            .tabs
            .iter()
            .filter_map(|t| t.session.as_ref());
        sessions.for_each(|s| s.place(bounds));
    });
}

fn with_shown_session(f: impl FnOnce(&dyn RdpSession)) {
    STATE.with_borrow(|state| {
        let live = state.sessions.shown().filter(|t| t.status == Status::Live);
        if let Some(session) = live.and_then(|t| t.session.as_ref()) {
            f(session.as_ref());
        }
    });
}

pub fn focus_current() {
    with_shown_session(|session| session.focus());
}

/// Disconnects everything and then ends the app, after 3 seconds at most.
pub fn close_all() -> CloseRequestResponse {
    let waiting = STATE.with_borrow_mut(|state| {
        let sessions = &mut state.sessions;
        sessions.asked.clear();
        for tab in std::mem::take(&mut sessions.tabs) {
            disconnect(tab, &mut sessions.closing);
        }
        sessions.quitting = true;
        !sessions.closing.is_empty()
    });
    if waiting {
        Timer::single_shot(Duration::from_secs(3), || {
            let _ = slint::quit_event_loop();
        });
    } else {
        let _ = slint::quit_event_loop();
    }
    CloseRequestResponse::KeepWindowShown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: i64) -> Entry {
        Entry {
            id,
            generation: 1,
            session: None,
            status: Status::Live,
            verified: true,
            failure: None,
            not_saved: None,
        }
    }

    #[test]
    fn closing_a_tab_moves_to_its_neighbour_and_then_home() {
        let mut s = Sessions {
            tabs: vec![tab(1), tab(2), tab(3)],
            active: Some(2),
            view: View::Session,
            ..Default::default()
        };
        s.remove(2);
        assert_eq!(s.active, Some(3));
        s.remove(3);
        assert_eq!((s.active, s.view), (Some(1), View::Session));
        s.remove(1);
        assert_eq!((s.active, s.view), (None, View::Home));
    }
}
