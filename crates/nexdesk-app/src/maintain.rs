// NexDesk, ZNDX Software
//! Looks for updates on servers, installs them, and restarts, shuts down and wakes servers.
use crate::sessions::{self, gateway_login, sign_in, sign_in_gateway, sign_in_text};
use crate::ui::{App, Care, Item, Job, MainWindow, Plan, Popup, Server, Upkeep};
use crate::worker::{self, Command, Reply};
use crate::{STATE, State, handle, host, matches, reach, send, shown_kind, with_window};
use nexdesk_core::{Connection, Environment, Gateway, Kind, mac_text, parse_mac};
use nexdesk_credentials::{Credential, CredentialStore, WindowsStore};
use nexdesk_rdp::{Done, Progress, REMOTING, SshTarget, Task, Trouble};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Each Windows server takes a PowerShell of its own, with about 80 MB.
const AT_ONCE: usize = 8;
/// Windows can install updates for a long time on the way down and up.
const RESTART_PATIENCE: Duration = Duration::from_mins(45);
const WAKE_PATIENCE: Duration = Duration::from_mins(5);

pub fn is_possible(c: &Connection) -> bool {
    matches!(c.kind, Kind::Rdp | Kind::Ssh)
}

fn plain(care: Care) -> Upkeep {
    Upkeep {
        care,
        ..Default::default()
    }
}

fn is_busy(care: Care) -> bool {
    matches!(
        care,
        Care::Waiting
            | Care::Checking
            | Care::Installing
            | Care::Restarting
            | Care::ShuttingDown
            | Care::Waking
    )
}

/// Opens the dialog for one server, or with 0 for all that the home page shows.
pub fn open(window: &MainWindow, id: i64) {
    let app = window.global::<App>();
    let (filter, query, now) = (app.get_filter(), app.get_query(), worker::now());
    let servers: Vec<Server> = STATE.with_borrow(|s| {
        let shown = |c: &&Connection| match id {
            0 => matches(&s.resolved(c), &filter, &query, now),
            id => c.id == Some(id),
        };
        let all = s.connections.iter().filter(shown);
        all.filter(|c| is_possible(c))
            .map(|c| Server {
                id: c.id.unwrap_or(0) as i32,
                name: c.name.as_str().into(),
                kind: shown_kind(c.kind),
                chosen: id != 0,
                upkeep: upkeep(s, c.id),
            })
            .collect()
    });
    find_cards(servers.iter().map(|server| server.id.into()).collect());
    app.set_servers(ModelRc::new(VecModel::from(servers)));
    app.set_plan(Plan::default());
    count_chosen(window);
    app.set_popup(Popup::Maintain);
}

pub fn upkeep(state: &State, id: Option<i64>) -> Upkeep {
    let found = id.and_then(|id| state.upkeep.get(&id));
    found.cloned().unwrap_or_default()
}

/// Learns the network cards of the servers while they are on, so that they can be woken later.
fn find_cards(ids: Vec<i64>) {
    let hosts: Vec<(i64, String)> = STATE.with_borrow(|s| {
        let wanted = |c: &&Connection| {
            // Behind a gateway, the same address may belong to another computer here.
            let direct = s.resolved(c).gateway.is_none_or(|g| g.is_empty());
            c.mac.is_empty() && direct && c.id.is_some_and(|id| ids.contains(&id))
        };
        let missing = s.connections.iter().filter(wanted);
        missing
            .filter_map(|c| Some((c.id?, c.host.clone())))
            .collect()
    });
    std::thread::spawn(move || {
        for some in hosts.chunks(32) {
            std::thread::scope(|scope| {
                for (id, host) in some {
                    scope.spawn(move || {
                        if let Some(mac) = nexdesk_rdp::find_mac(host) {
                            let learned = Command::Learned(*id, host.clone(), mac_text(mac));
                            let _ = slint::invoke_from_event_loop(move || send(learned));
                        }
                    });
                }
            });
        }
    });
}

fn count_chosen(window: &MainWindow) {
    let app = window.global::<App>();
    let chosen = app.get_servers().iter().filter(|s| s.chosen).count();
    app.set_chosen(chosen as i32);
}

/// Ticks a server or removes the tick, or with -1 does it for all of them.
pub fn choose(window: &MainWindow, index: i32, on: bool) {
    let servers = window.global::<App>().get_servers();
    for (i, mut server) in servers.iter().enumerate() {
        if index == -1 || index == i as i32 {
            server.chosen = on;
            servers.set_row_data(i, server);
        }
    }
    count_chosen(window);
}

/// Does the harmless jobs at once, and shows what the others are about to do.
pub fn plan(window: &MainWindow, job: Job) {
    let app = window.global::<App>();
    let servers = app.get_servers();
    let chosen = servers
        .iter()
        .filter(|s| s.chosen && !is_busy(s.upkeep.care));
    let ids: Vec<i64> = chosen.map(|s| s.id.into()).collect();
    if ids.is_empty() {
        return;
    }
    let plan = STATE.with_borrow_mut(|s| {
        let chosen = s.connections.iter();
        let chosen = chosen.filter(|c| c.id.is_some_and(|id| ids.contains(&id)));
        let names = |f: &dyn Fn(&Connection) -> bool| {
            let names = chosen.clone().filter(|c| f(c)).map(|c| c.name.as_str());
            names.collect::<Vec<_>>().join(", ")
        };
        let plan = Plan {
            job,
            names: names(&|_| true).into(),
            count: ids.len() as i32,
            windows: names(&|c| c.kind == Kind::Rdp).into(),
            linux: names(&|c| c.kind == Kind::Ssh).into(),
            // Only a check tells whether a server is Proxmox, so until then it may be.
            maybe_proxmox: names(&|c| {
                let known = c.id.and_then(|id| s.proxmox.get(&id));
                c.kind == Kind::Ssh && known != Some(&false)
            })
            .into(),
            no_mac: names(&|c| c.mac.is_empty()).into(),
            production: names(&|c| s.resolved(c).environment == Some(Environment::Production))
                .into(),
        };
        s.planned = ids;
        plan
    });
    app.set_plan(plan);
    if matches!(job, Job::Check | Job::Wake) {
        begin(window);
    }
}

/// Does what the dialog shows, for exactly those servers.
pub fn begin(window: &MainWindow) {
    let app = window.global::<App>();
    let job = app.get_plan().job;
    app.set_plan(Plan::default());
    let servers: Vec<(i64, Connection)> = STATE.with_borrow_mut(|s| {
        let ids = std::mem::take(&mut s.planned);
        let find = |id| {
            let found = s.connections.iter().find(|c| c.id == Some(id))?;
            Some((id, s.resolved(found)))
        };
        ids.into_iter().filter_map(find).collect()
    });
    let task = match job {
        Job::None => return,
        Job::Wake => return wake(window, servers),
        Job::Check => Task::Check,
        Job::Install => Task::Install,
        Job::Restart => Task::Restart,
        Job::ShutDown => Task::ShutDown,
    };
    let mut works = Vec::new();
    for (id, connection) in servers {
        let windows = connection.kind == Kind::Rdp;
        if windows && job == Job::Install {
            show(window, id, plain(Care::Opened));
            app.set_popup(Popup::None);
            sessions::open(window, id);
            continue;
        }
        if windows && connection.gateway.as_deref().is_some_and(|g| !g.is_empty()) {
            show(window, id, plain(Care::BehindGateway));
            continue;
        }
        show(window, id, plain(Care::Waiting));
        works.push(Work::new(window, id, connection));
    }
    let known_hosts = match worker::known_hosts() {
        Ok(file) => file,
        Err(e) => {
            works
                .iter()
                .for_each(|w| show(window, w.id, Upkeep::default()));
            return handle(window, Reply::Failed(e.into()));
        }
    };
    let parent = host::handle();
    std::thread::spawn(move || {
        let mut ready = Vec::new();
        for (work, ports) in reachable(works) {
            match login(&work, parent) {
                Ok(Some(login)) => ready.push((work, ports, login)),
                // Cancelled by the user.
                Ok(None) => tell(work.id, Upkeep::default()),
                Err(e) => tell(work.id, failed(Care::Failed, e.to_string())),
            }
        }
        // A login that the user just typed may be saved now.
        let _ = slint::invoke_from_event_loop(|| send(Command::Load));
        let logins = Logins::default();
        std::thread::scope(|scope| {
            for (work, ports, login) in ready {
                let (logins, known_hosts) = (&logins, known_hosts.clone());
                scope.spawn(move || {
                    let keys = work.keys(&login);
                    let Some(turn) = logins.turn(&keys) else {
                        return tell(work.id, plain(Care::Skipped));
                    };
                    let busy = match task {
                        Task::Check => Care::Checking,
                        Task::Install => Care::Installing,
                        Task::Restart => Care::Restarting,
                        Task::ShutDown => Care::ShuttingDown,
                    };
                    tell(work.id, plain(busy));
                    let on_progress = |progress| match progress {
                        Progress::SignedIn => turn.signed_in(),
                        Progress::Percent(percent) => tell(
                            work.id,
                            Upkeep {
                                percent: percent.into(),
                                ..plain(busy)
                            },
                        ),
                    };
                    let c = &work.connection;
                    let result = if c.kind == Kind::Rdp {
                        nexdesk_rdp::windows(
                            &c.host,
                            &ports,
                            &login.0.username,
                            &login.0.password,
                            task,
                            &on_progress,
                        )
                    } else {
                        let target = work.target(&login, known_hosts);
                        nexdesk_rdp::linux(target, work.passphrase(), task, &on_progress)
                    };
                    finished(&work, task, &result, &turn);
                });
            }
        });
    });
}

/// One server to maintain.
pub struct Work {
    id: i64,
    /// For the sign-in dialog.
    message: String,
    connection: Connection,
    gateway: Option<Gateway>,
    gateway_password: Option<i64>,
}

impl Work {
    /// For a resolved connection.
    pub fn new(window: &MainWindow, id: i64, connection: Connection) -> Self {
        let gateway = connection.gateway.as_deref().and_then(Gateway::parse);
        let saved = |s: &State| gateway_login(s, &connection, gateway.as_ref());
        Self {
            id,
            message: sign_in_text(window, &connection.host),
            gateway_password: STATE.with_borrow(saved),
            gateway,
            connection,
        }
    }

    /// The saved password of the key file.
    pub fn passphrase(&self) -> Option<Zeroizing<Vec<u16>>> {
        let c = &self.connection;
        let saved = || WindowsStore::default().read(self.id).ok()?;
        let saved = (!c.key_file.is_empty()).then(saved).flatten();
        saved.map(|saved| saved.password)
    }

    pub fn target(&self, (login, jump): &Login, known_hosts: PathBuf) -> SshTarget {
        let c = &self.connection;
        SshTarget {
            host: c.host.clone(),
            port: c.port,
            username: login.username.clone(),
            password: login.password.clone(),
            key_file: c.key_file.clone(),
            known_hosts,
            jump: jump.as_ref().map(|jump| nexdesk_rdp::Gateway {
                host: jump.host.clone(),
                port: jump.port,
                username: jump.username.clone(),
                password: jump.password.clone(),
            }),
            log: None,
        }
    }

    /// What went wrong, for the window. Also forgets a wrong password, because sending it again and
    /// again can lock the account.
    pub fn trouble(&self, trouble: &Trouble) -> Upkeep {
        let care = match trouble {
            Trouble::Refused {
                gateway,
                wrong_password,
            } => {
                let password = match gateway {
                    true => self.gateway_password,
                    false => self.connection.password_id(),
                };
                if let Some(password) = password.filter(|_| *wrong_password) {
                    let _ = slint::invoke_from_event_loop(move || {
                        send(Command::ForgetPassword(password));
                    });
                }
                match gateway {
                    true => Care::GatewayRefused,
                    false => Care::Refused,
                }
            }
            Trouble::NoSudo(text) => return failed(Care::NoSudo, text.clone()),
            Trouble::Other(text) => return failed(Care::Failed, text.clone()),
            Trouble::Unreachable => Care::Unreachable,
            Trouble::NotAdministrator => Care::NotAdministrator,
            Trouble::NotTrusted => Care::NotTrusted,
            Trouble::NewKey => Care::NewKey,
            Trouble::ChangedKey => Care::ChangedKey,
            Trouble::Subscription => Care::Subscription,
            Trouble::NoApt => Care::NoApt,
            Trouble::NoSsh => Care::NoSsh,
        };
        plain(care)
    }

    /// The logins that this work uses. The jump host's comes last.
    fn keys(&self, (login, jump): &Login) -> Vec<String> {
        let key = |username: &str, place: Option<i64>| match username {
            // An account in a domain is the same everywhere, wherever its password is saved.
            name if name.contains(['\\', '@']) => name.to_lowercase(),
            name => format!("{} {}", place.unwrap_or(self.id), name.to_lowercase()),
        };
        let mut keys = vec![key(&login.username, self.connection.password_id())];
        keys.extend(
            jump.as_ref()
                .map(|jump| key(&jump.username, self.gateway_password)),
        );
        keys
    }
}

/// Sorts out the servers that do not answer, before anyone is asked for their password. Gives the
/// rest with the ports for Windows.
fn reachable(works: Vec<Work>) -> Vec<(Work, Vec<u16>)> {
    let check = |work: &Work| {
        let c = &work.connection;
        let answers = |port| reach::answers(&(c.host.clone(), port));
        if c.kind == Kind::Rdp {
            let ports: Vec<u16> = REMOTING.into_iter().filter(|p| answers(*p)).collect();
            match ports.is_empty() {
                false => Ok(ports),
                true if answers(c.port) => Err(Care::NoRemoting),
                true => Err(Care::Unreachable),
            }
        } else if work.gateway.is_some() || answers(c.port) {
            Ok(Vec::new())
        } else {
            Err(Care::Unreachable)
        }
    };
    let mut results = Vec::new();
    for some in works.chunks(32) {
        std::thread::scope(|scope| {
            let checks: Vec<_> = some.iter().map(|w| scope.spawn(move || check(w))).collect();
            let checks = checks.into_iter().map(|c| c.join());
            results.extend(checks.map(|c| c.unwrap_or(Err(Care::Failed))));
        });
    }
    let sorted = works.into_iter().zip(results);
    sorted
        .filter_map(|(work, result)| match result {
            Ok(ports) => Some((work, ports)),
            Err(care) => {
                tell(work.id, plain(care));
                None
            }
        })
        .collect()
}

/// For the server, and for the jump host if there is one.
pub type Login = (Credential, Option<nexdesk_rdp::Gateway>);

/// Finds the saved login, or asks. `None` means cancelled. Blocks.
pub fn login(
    work: &Work,
    parent: isize,
) -> Result<Option<Login>, nexdesk_credentials::CredentialError> {
    let c = &work.connection;
    let login = if c.key_file.is_empty() {
        let Some((login, not_saved)) = sign_in(c, parent, &work.message, false)? else {
            return Ok(None);
        };
        if let Some(e) = not_saved {
            let _ = slint::invoke_from_event_loop(move || {
                with_window(|w| handle(w, Reply::Failed(e.into())));
            });
        }
        login
    } else {
        Credential {
            username: c.username.clone(),
            password: Default::default(),
        }
    };
    let jump = match &work.gateway {
        None => None,
        // ssh.exe is never asked anything here, so this does not show a dialog.
        Some(g) => sign_in_gateway(g, c, &login, work.gateway_password, parent, &work.message)?,
    };
    Ok(Some((login, jump)))
}

fn failed(care: Care, detail: String) -> Upkeep {
    Upkeep {
        detail: detail.into(),
        ..plain(care)
    }
}

fn finished(work: &Work, task: Task, result: &Result<Done, Trouble>, turn: &Turn) {
    let id = work.id;
    let upkeep = match result {
        Ok(Done::State {
            updates,
            restart,
            proxmox,
        }) => {
            let proxmox = *proxmox;
            let _ = slint::invoke_from_event_loop(move || {
                STATE.with_borrow_mut(|s| s.proxmox.insert(id, proxmox));
            });
            Upkeep {
                count: *updates as i32,
                restart: *restart,
                ..plain(Care::Checked)
            }
        }
        Ok(Done::Sent) if task == Task::Restart => {
            // This computer cannot see what is behind a jump host.
            if work.gateway.is_none() {
                let server = (work.connection.host.clone(), work.connection.port);
                std::thread::spawn(move || {
                    let end = Instant::now() + RESTART_PATIENCE;
                    let go_on = || {
                        std::thread::sleep(Duration::from_secs(2));
                        Instant::now() < end
                    };
                    follow_restart(|| reach::answers(&server), go_on, |care| follow(id, care));
                });
            }
            plain(Care::RestartSent)
        }
        Ok(Done::Sent) => plain(Care::ShutDownSent),
        Err(trouble) => {
            if let Trouble::Refused { gateway, .. } = trouble {
                turn.refused(*gateway);
            }
            work.trouble(trouble)
        }
    };
    tell(id, upkeep);
}

/// Waits until the server has gone down and answers again.
fn follow_restart(answers: impl Fn() -> bool, go_on: impl Fn() -> bool, tell: impl Fn(Care)) {
    let mut missed = 0;
    while go_on() {
        match (answers(), missed) {
            (true, 2..) => return tell(Care::Restarted),
            // One lost answer is only the network.
            (true, _) => missed = 0,
            (false, _) => {
                missed += 1;
                if missed == 2 {
                    tell(Care::Down);
                }
            }
        }
    }
    tell(if missed < 2 {
        Care::NotDown
    } else {
        Care::NotBack
    });
}

/// Like `tell`, unless the user has started something else on the server meanwhile.
fn follow(id: i64, care: Care) {
    let _ = slint::invoke_from_event_loop(move || {
        let now = STATE.with_borrow(|s| upkeep(s, Some(id)).care);
        if matches!(now, Care::RestartSent | Care::Down) {
            with_window(|w| show(w, id, plain(care)));
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Tried {
    Trying,
    Good,
    Bad,
}

/// Lets only one server at a time try a login, until one has accepted it. Otherwise one wrong
/// password would be sent to every server at once, which locks the account.
#[derive(Default)]
struct Logins {
    /// What is known about each login, and how many servers are being worked on.
    known: Mutex<(HashMap<String, Tried>, usize)>,
    changed: Condvar,
}

impl Logins {
    fn lock(&self) -> MutexGuard<'_, (HashMap<String, Tried>, usize)> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until these logins may be used. `None`: a server has already refused one of them.
    fn turn<'a>(&'a self, keys: &'a [String]) -> Option<Turn<'a>> {
        let mut known = self.lock();
        loop {
            let has = |what| keys.iter().any(|key| known.0.get(key) == Some(&what));
            if has(Tried::Bad) {
                return None;
            }
            if !has(Tried::Trying) && known.1 < AT_ONCE {
                break;
            }
            known = (self.changed.wait(known)).unwrap_or_else(PoisonError::into_inner);
        }
        for key in keys {
            known.0.entry(key.clone()).or_insert(Tried::Trying);
        }
        known.1 += 1;
        Some(Turn { logins: self, keys })
    }
}

struct Turn<'a> {
    logins: &'a Logins,
    keys: &'a [String],
}

impl Turn<'_> {
    fn set(&self, key: &str, what: Tried) {
        self.logins.lock().0.insert(key.to_owned(), what);
        self.logins.changed.notify_all();
    }

    fn signed_in(&self) {
        self.keys.iter().for_each(|key| self.set(key, Tried::Good));
    }

    fn refused(&self, gateway: bool) {
        let key = if gateway {
            self.keys.last()
        } else {
            self.keys.first()
        };
        if let Some(key) = key {
            self.set(key, Tried::Bad);
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut known = self.logins.lock();
        // Nothing was learned about a login when the server did not get as far as checking it.
        known
            .0
            .retain(|key, what| *what != Tried::Trying || !self.keys.contains(key));
        known.1 -= 1;
        self.logins.changed.notify_all();
    }
}

fn wake(window: &MainWindow, servers: Vec<(i64, Connection)>) {
    for (id, c) in servers {
        let Some(mac) = parse_mac(&c.mac) else {
            show(window, id, plain(Care::NoMac));
            continue;
        };
        show(window, id, plain(Care::Waking));
        std::thread::spawn(move || {
            let server = (c.host, c.port);
            let end = Instant::now() + WAKE_PATIENCE;
            loop {
                if reach::answers(&server) {
                    return tell(id, plain(Care::Awake));
                }
                if Instant::now() > end {
                    return tell(id, plain(Care::Asleep));
                }
                // Again each time, because a packet like this can get lost.
                if let Err(e) = nexdesk_rdp::wake(mac) {
                    return tell(id, failed(Care::Failed, e.to_string()));
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    }
}

/// From any thread. Fails only while the app is closing.
fn tell(id: i64, upkeep: Upkeep) {
    let _ = slint::invoke_from_event_loop(move || with_window(|w| show(w, id, upkeep)));
}

/// Updates only the lines of this server, in the dialog and on the home page.
fn show(window: &MainWindow, id: i64, upkeep: Upkeep) {
    let servers = window.global::<App>().get_servers();
    for (i, mut server) in servers.iter().enumerate() {
        if i64::from(server.id) == id {
            server.upkeep = upkeep.clone();
            servers.set_row_data(i, server);
        }
    }
    STATE.with_borrow_mut(|s| {
        let items: &VecModel<Item> = &s.rows;
        for (i, mut item) in items.iter().enumerate() {
            if i64::from(item.id) == id {
                item.upkeep = upkeep.clone();
                items.set_row_data(i, item);
            }
        }
        s.upkeep.insert(id, upkeep);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    /// How many of ten servers a login is sent to, when every server answers like this.
    fn sent(answer: impl Fn(&Turn) + Sync) -> usize {
        let (logins, count) = (Logins::default(), AtomicUsize::new(0));
        let keys = [String::from("jump"), String::from(r"kg\ola")];
        std::thread::scope(|scope| {
            for _ in 0..10 {
                scope.spawn(|| {
                    if let Some(turn) = logins.turn(&keys) {
                        count.fetch_add(1, SeqCst);
                        answer(&turn);
                    }
                });
            }
        });
        count.into_inner()
    }

    #[test]
    fn a_restart_is_done_when_the_server_was_away_and_answers_again() {
        let told = |answers: &[bool]| {
            let (next, told) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
            follow_restart(
                || answers[next.fetch_add(1, SeqCst)],
                || next.load(SeqCst) < answers.len(),
                |care| told.lock().unwrap().push(care),
            );
            told.into_inner().unwrap()
        };
        assert_eq!(
            told(&[true, false, false, false, true]),
            [Care::Down, Care::Restarted]
        );
        assert_eq!(told(&[true, false, true, true]), [Care::NotDown]);
        assert_eq!(told(&[false, false, false]), [Care::Down, Care::NotBack]);
    }

    #[test]
    fn a_wrong_password_goes_to_one_server_only() {
        assert_eq!(sent(|turn| turn.refused(false)), 1);
        assert_eq!(sent(|turn| turn.refused(true)), 1);
        assert_eq!(sent(|turn| turn.signed_in()), 10);
        // Servers that did not answer say nothing about the password.
        assert_eq!(sent(|_| {}), 10);
    }

    #[test]
    fn a_login_is_tried_by_one_at_a_time_until_it_is_accepted() {
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        sent(|_| {
            most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            now.fetch_sub(1, SeqCst);
        });
        assert_eq!(most.into_inner(), 1);
    }
}
