// NexDesk, ZNDX Software
#![windows_subsystem = "windows"]

mod backdrop;
mod files;
mod host;
mod maintain;
mod overlays;
mod reach;
mod scan;
mod sessions;
mod shortcuts;
mod update;
mod when;
mod worker;

use nexdesk_core::{
    Connection, Defaults, Environment, ImportError, Imported, InvalidConnection, Kind, Login,
    Serial, SignIn, parse_tags,
};
use nexdesk_credentials::Credential;
use sessions::Sessions;
use shortcuts::Shortcut;
use slint::language::ColorScheme;
use slint::{ComponentHandle, Global, Model, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;
use ui::{
    App, Form, Group, GroupForm, Import, Item, MainWindow, Popup, Problem, Reach, SharedLogin,
    Tokens, Unreadable, Update, View,
};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories,
};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::core::w;
use worker::{Command, Loaded, Reply};
use zeroize::Zeroizing;

// Generated code is not held to our lint rules.
#[allow(clippy::unwrap_used, clippy::undocumented_unsafe_blocks)]
mod ui {
    slint::include_modules!();
}

const CHECK_EVERY: Duration = Duration::from_secs(30);
const LOOK_FOR_UPDATES_EVERY: Duration = Duration::from_hours(24);
/// How many connections the top of the home page shows.
const MOST_USED: usize = 4;

/// What the window shows. Lives on the UI thread.
#[derive(Default)]
struct State {
    window: Option<Weak<MainWindow>>,
    connections: Vec<Connection>,
    /// The logins that many connections can use.
    shared: Vec<Login>,
    /// What the groups use.
    defaults: Vec<Defaults>,
    /// The connections and shared logins with a saved password.
    logins: BTreeSet<i64>,
    /// Read from files, and waits until the user says yes.
    importing: Option<Imported>,
    /// Whether the servers checked so far answered.
    online: HashMap<reach::Server, bool>,
    /// What the last maintenance of each server found. Only remembered while NexDesk runs.
    upkeep: HashMap<i64, ui::Upkeep>,
    /// The servers that a check has looked at, and whether they run Proxmox.
    proxmox: HashMap<i64, bool>,
    /// The servers in the question on screen.
    planned: Vec<i64>,
    files: Option<files::Dialog>,
    /// Ends the scan that is running.
    scan: Option<Arc<AtomicBool>>,
    settings: HashMap<String, String>,
    /// The connection in the editor, or `None` for a new one.
    editing: Option<i64>,
    /// The editor waits for its connection to be saved.
    saving: bool,
    sessions: Sessions,
    rows: Rc<VecModel<Item>>,
    top: Rc<VecModel<Item>>,
    commands: Option<Sender<Command>>,
    replies: Option<Receiver<Reply>>,
    checks: Option<Sender<Vec<reach::Server>>>,
    /// A newer version on GitHub.
    newer: Option<update::Version>,
    /// The version the user was last asked about.
    asked: Option<update::Version>,
}

impl State {
    fn resolved(&self, c: &Connection) -> Connection {
        c.resolved(&self.shared, &self.defaults)
    }

    fn defaults_of(&self, group: &str) -> Defaults {
        let found = self.defaults.iter().find(|d| d.group == group.trim());
        found.cloned().unwrap_or_default()
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Queues storage work. The worker lives as long as the app, so sending cannot fail.
fn send(command: Command) {
    STATE.with_borrow(|s| {
        if let Some(commands) = &s.commands {
            let _ = commands.send(command);
        }
    });
}

/// Handles what the worker has answered so far.
fn take_replies() {
    let next = || STATE.with_borrow(|s| s.replies.as_ref()?.try_recv().ok());
    while let Some(reply) = next() {
        with_window(|window| handle(window, reply));
    }
}

fn with_window(f: impl FnOnce(&MainWindow)) {
    let window = STATE.with_borrow(|s| s.window.as_ref().and_then(Weak::upgrade));
    if let Some(window) = window {
        f(&window);
    }
}

/// Replaces a list, but keeps the elements on screen, and so the keyboard focus, when it can.
fn set_rows<T: Clone + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() == rows.len() {
        for (i, row) in rows.into_iter().enumerate() {
            model.set_row_data(i, row);
        }
    } else {
        model.set_vec(rows);
    }
}

fn address(c: &Connection) -> String {
    match c.kind {
        Kind::Serial => format!("{} · {}", c.host, c.serial.speed),
        // Raw has no usual port, so it always says which one.
        kind if c.port == kind.default_port() && kind != Kind::Raw => c.host.clone(),
        _ => format!("{}:{}", c.host, c.port),
    }
}

/// The types, in the core and in the window.
const KINDS: [(Kind, ui::Kind); 6] = [
    (Kind::Rdp, ui::Kind::Rdp),
    (Kind::Ssh, ui::Kind::Ssh),
    (Kind::Serial, ui::Kind::Serial),
    (Kind::Telnet, ui::Kind::Telnet),
    (Kind::Rlogin, ui::Kind::Rlogin),
    (Kind::Raw, ui::Kind::Raw),
];

fn shown_kind(kind: Kind) -> ui::Kind {
    let found = KINDS.iter().find(|k| k.0 == kind);
    found.map_or(ui::Kind::Rdp, |k| k.1)
}

/// The same, in the order of the editor after "as the group".
const ENVIRONMENTS: [(Environment, ui::Environment); 3] = [
    (Environment::None, ui::Environment::None),
    (Environment::Test, ui::Environment::Test),
    (Environment::Production, ui::Environment::Production),
];
const SIGN_INS: [SignIn; 4] = [
    SignIn::Password,
    SignIn::Windows,
    SignIn::RestrictedAdmin,
    SignIn::CredentialGuard,
];

fn shown_environment(c: &Connection) -> ui::Environment {
    let found = ENVIRONMENTS.iter().find(|e| Some(e.0) == c.environment);
    found.map_or(ui::Environment::None, |e| e.1)
}

/// The place in the list of choices.
fn choice_of<T: PartialEq>(mut list: impl Iterator<Item = T>, wanted: &T) -> i32 {
    list.position(|t| t == *wanted).map_or(0, |i| i as i32)
}

fn full_username(c: &Connection) -> String {
    if c.domain.is_empty() || c.username.is_empty() {
        c.username.clone()
    } else {
        format!("{}\\{}", c.domain, c.username)
    }
}

/// The place of a login in the editor's list: its own, that of the group, and then the shared ones.
fn login_choice(login: Option<i64>, shared: &[Login]) -> i32 {
    match login {
        None => 1,
        Some(id) => (shared.iter().position(|l| l.id == id)).map_or(0, |i| i as i32 + 2),
    }
}

fn to_form(c: &Connection, shared: &[Login]) -> Form {
    let (width, height) = c.resolution.unwrap_or((1920, 1080));
    let (host, com) = if c.kind == Kind::Serial {
        ("", c.host.as_str())
    } else {
        (c.host.as_str(), "")
    };
    Form {
        kind: shown_kind(c.kind),
        com: com.into(),
        speed: slint::format!("{}", c.serial.speed),
        data_bits: (8 - c.serial.data_bits).into(),
        parity: c.serial.parity.into(),
        stop_bits: c.serial.stop_bits.into(),
        flow: c.serial.flow.into(),
        with_key: !c.key_file.is_empty(),
        key_file: c.key_file.as_str().into(),
        name: c.name.as_str().into(),
        host: host.into(),
        port: match c.kind {
            Kind::Serial => SharedString::default(),
            _ => slint::format!("{}", c.port),
        },
        username: c.username.as_str().into(),
        domain: c.domain.as_str().into(),
        group: c.group.as_str().into(),
        tags: c.tags.join(", ").into(),
        favourite: c.favourite,
        display: match (c.fullscreen, c.resolution) {
            (true, _) => 1,
            (false, Some(_)) => 2,
            (false, None) => 0,
        },
        fixed_size: slint::format!("{width} × {height}"),
        require_nla: c.require_nla,
        share_drives: c.share_drives,
        clipboard: match c.share_clipboard {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        },
        login: login_choice(c.login, shared),
        gateway: c.gateway.as_deref().unwrap_or_default().into(),
        mac: c.mac.as_str().into(),
        direct: c.gateway.as_deref() == Some(""),
        admin: c.admin,
        // 0 follows the group.
        sign_in: (c.sign_in).map_or(0, |s| choice_of(SIGN_INS.into_iter(), &s) + 1),
        share_printers: c.share_printers,
        share_smart_cards: c.share_smart_cards,
        sound: c.sound,
        environment: (c.environment).map_or(0, |e| {
            choice_of(ENVIRONMENTS.into_iter().map(|e| e.0), &e) + 1
        }),
        notes: c.notes.as_str().into(),
        remember: false,
    }
}

/// `group` is what the group in the form uses.
fn from_form(
    form: &Form,
    id: Option<i64>,
    shared: &[Login],
    group: &Defaults,
) -> Result<Connection, InvalidConnection> {
    let fixed = || {
        let (width, height) = form.fixed_size.split_once(" × ")?;
        Some((width.parse().ok()?, height.parse().ok()?))
    };
    // Fields that the editor does not show for this type must not have a hidden effect.
    let shown = |text: &SharedString, shown: bool| match shown {
        true => text.to_string(),
        false => String::new(),
    };
    let kind = KINDS.iter().find(|k| k.1 == form.kind);
    let kind = kind.map_or(Kind::Rdp, |k| k.0);
    let (rdp, ssh, serial) = (kind == Kind::Rdp, kind == Kind::Ssh, kind == Kind::Serial);
    let login = match form.login {
        0 => Some(0),
        1 => None,
        i => shared.get(i as usize - 2).map(|l| l.id).or(Some(0)),
    };
    let own = !kind.has_login() || login.or(group.login).unwrap_or(0) == 0;
    let group_gateway = if ssh {
        &group.jump_host
    } else {
        &group.gateway
    };
    let direct = form.direct && (!group_gateway.is_empty() || form.gateway.trim().is_empty());
    if own && ssh && form.with_key && form.key_file.trim().is_empty() {
        return Err(InvalidConnection::KeyFile);
    }
    Connection {
        id,
        kind,
        key_file: shown(&form.key_file, own && ssh && form.with_key),
        serial: if serial {
            Serial {
                speed: form.speed.parse().unwrap_or_default(),
                data_bits: 8 - form.data_bits as u8,
                parity: form.parity as u8,
                stop_bits: form.stop_bits as u8,
                flow: form.flow as u8,
            }
        } else {
            Serial::default()
        },
        name: form.name.to_string(),
        host: if serial {
            // Without the name of the device.
            form.com.split(' ').next().unwrap_or_default().to_owned()
        } else {
            form.host.to_string()
        },
        port: if serial {
            0
        } else {
            let port = form.port.trim().parse();
            port.map_err(|_| InvalidConnection::Port)?
        },
        username: shown(
            &form.username,
            own && (kind.has_login() || kind == Kind::Rlogin),
        ),
        domain: shown(&form.domain, own && rdp),
        group: form.group.to_string(),
        tags: parse_tags(&form.tags),
        favourite: form.favourite,
        resolution: (form.display == 2 && rdp).then(fixed).flatten(),
        fullscreen: form.display == 1 && rdp,
        require_nla: form.require_nla,
        share_drives: form.share_drives,
        share_clipboard: match form.clipboard {
            0 => None,
            on => Some(on == 1),
        },
        login,
        gateway: match form.gateway.trim() {
            _ if direct => Some(String::new()),
            "" => None,
            gateway => Some(gateway.to_owned()),
        },
        mac: shown(&form.mac, rdp || ssh),
        admin: form.admin && rdp,
        sign_in: SIGN_INS.get((form.sign_in - 1) as usize).copied(),
        share_printers: form.share_printers,
        share_smart_cards: form.share_smart_cards,
        sound: form.sound,
        environment: ENVIRONMENTS
            .get((form.environment - 1) as usize)
            .map(|e| e.0),
        notes: form.notes.to_string(),
        last_used: None,
    }
    .validated()
}

/// Used today or yesterday.
fn is_recent(c: &Connection, now: i64) -> bool {
    c.last_used
        .is_some_and(|used| when::days_ago(used, now) <= 1)
}

/// `filter` is "all", "favourites", "recent", "g:<group>" or "#<tag>".
fn matches(c: &Connection, filter: &str, query: &str, now: i64) -> bool {
    let in_filter = match filter {
        "all" => true,
        "favourites" => c.favourite,
        "recent" => is_recent(c, now),
        _ => {
            filter.strip_prefix("g:").is_some_and(|g| c.group == g)
                || filter
                    .strip_prefix('#')
                    .is_some_and(|tag| c.tags.iter().any(|t| t == tag))
        }
    };
    let text = [
        &c.name,
        &address(c),
        &full_username(c),
        &c.tags.join(" "),
        &c.group,
        &c.notes,
    ]
    .map(|t| t.to_lowercase());
    let query = query.trim().to_lowercase();
    in_filter && text.iter().any(|t| t.contains(&query))
}

/// The connections whose servers are checked: the most used, which come first, and all favourites.
fn checked(state: &State) -> impl Iterator<Item = &Connection> {
    let all = state.connections.iter().enumerate();
    // Only the gateway can tell whether a server behind it answers.
    let direct = |c: &&Connection| state.resolved(c).gateway.is_none_or(|g| g.is_empty());
    // A raw port may belong to a printer, or to equipment that only takes one connection.
    all.filter(|(i, c)| *i < MOST_USED || c.favourite)
        .map(|(_, c)| c)
        .filter(|c| !matches!(c.kind, Kind::Serial | Kind::Raw))
        .filter(direct)
}

fn reach_of(state: &State, c: &Connection) -> Reach {
    match state.online.get(&(c.host.clone(), c.port)) {
        None => Reach::Unknown,
        Some(true) => Reach::Online,
        Some(false) => Reach::Offline,
    }
}

/// Checks the servers whose circles are on screen.
fn check_servers(window: &MainWindow) {
    STATE.with_borrow_mut(|s| {
        let servers: BTreeSet<_> = checked(s).map(|c| (c.host.clone(), c.port)).collect();
        s.online.retain(|server, _| servers.contains(server));
        let home = window.global::<App>().get_view() == View::Home;
        if let Some(checks) = &s.checks
            && home
            && !window.window().is_minimized()
        {
            // The checker lives as long as the app, so sending cannot fail.
            let _ = checks.send(servers.into_iter().collect());
        }
    });
}

/// Looks for a newer version. `quiet`: does not mention a failure.
fn look_for_update(window: &MainWindow, quiet: bool) {
    let app = window.global::<App>();
    if matches!(app.get_update(), Update::Checking | Update::Downloading) {
        return;
    }
    let before = app.get_update();
    app.set_update(Update::Checking);
    std::thread::spawn(move || {
        let found = update::check().ok();
        // Fails only while the app is closing.
        let _ = slint::invoke_from_event_loop(move || {
            with_window(|window| {
                let app = window.global::<App>();
                app.set_update(match found {
                    Some(Some(newer)) => {
                        STATE.with_borrow_mut(|s| s.newer = Some(newer));
                        app.set_new_version(update::show(newer).into());
                        Update::Available
                    }
                    Some(None) => Update::Newest,
                    None if quiet => before,
                    None => Update::Failed,
                });
                ask_to_update(window);
            });
        });
    });
}

/// Asks once per version, and not while a session or another dialog is on screen.
fn ask_to_update(window: &MainWindow) {
    let app = window.global::<App>();
    let new = STATE.with_borrow(|s| s.newer.filter(|_| s.newer != s.asked));
    if new.is_some() && app.get_view() != View::Session && app.get_popup() == Popup::None {
        STATE.with_borrow_mut(|s| s.asked = new);
        app.set_popup(Popup::Update);
    }
}

fn install_update(window: &MainWindow) {
    let app = window.global::<App>();
    let Some(version) = STATE.with_borrow(|s| s.newer) else {
        return;
    };
    if app.get_update() == Update::Downloading {
        return;
    }
    app.set_update(Update::Downloading);
    std::thread::spawn(move || {
        let installer = update::fetch(version);
        // Fails only while the app is closing.
        let _ = slint::invoke_from_event_loop(move || {
            if installer.is_ok_and(|file| update::install(&file).is_ok()) {
                sessions::close_all();
            } else {
                with_window(|w| w.global::<App>().set_update(Update::Failed));
            }
        });
    });
}

/// Updates only the circles that changed, so nothing else on the page is disturbed.
fn show_reach(server: reach::Server, answered: bool) {
    STATE.with_borrow_mut(|s| s.online.insert(server, answered));
    STATE.with_borrow(|s| {
        let reach: HashMap<_, _> = (s.connections.iter())
            .filter_map(|c| Some((c.id? as i32, reach_of(s, c))))
            .collect();
        for model in [&s.top, &s.rows] {
            for (i, mut item) in model.iter().enumerate() {
                if let Some(reach) = reach.get(&item.id)
                    && item.reach != *reach
                {
                    item.reach = *reach;
                    model.set_row_data(i, item);
                }
            }
        }
    });
}

/// Fills the home page and the sidebar.
fn show_list(window: &MainWindow) {
    let app = window.global::<App>();
    let norwegian = app.get_language() == "nb";
    let now = worker::now();
    let used = |c: &Connection| match c.last_used {
        None => app.invoke_never(),
        Some(used) => match when::days_ago(used, now) {
            ..=0 => app.invoke_today(when::clock(used).into()),
            1 => app.invoke_yesterday(),
            _ => when::date(used, now, norwegian).into(),
        },
    };
    let (filter, query) = (app.get_filter(), app.get_query());
    STATE.with_borrow(|state| {
        let all: Vec<Connection> = (state.connections.iter())
            .map(|c| state.resolved(c))
            .collect();
        let item = |c: &Connection| Item {
            id: c.id.unwrap_or(0) as i32,
            name: c.name.as_str().into(),
            host: address(c).into(),
            username: full_username(c).into(),
            kind: shown_kind(c.kind),
            favourite: c.favourite,
            password_saved: c.password_id().is_some_and(|id| state.logins.contains(&id)),
            used: used(c),
            status: sessions::status_of(&state.sessions, c.id),
            reach: reach_of(state, c),
            upkeep: maintain::upkeep(state, c.id),
            environment: shown_environment(c),
        };
        // A group that only has defaults is there too, so that they can be found and removed.
        let empty = state.defaults.iter().map(|d| (d.group.as_str(), 0));
        let mut groups: BTreeMap<&str, i32> = empty.collect();
        for c in all.iter().filter(|c| !c.group.is_empty()) {
            *groups.entry(&c.group).or_default() += 1;
        }
        let groups: Vec<_> = groups
            .into_iter()
            .map(|(name, count)| Group {
                name: name.into(),
                count,
            })
            .collect();
        let count = |f: &dyn Fn(&Connection) -> bool| all.iter().filter(|c| f(c)).count() as i32;
        app.set_groups(ModelRc::new(VecModel::from(groups)));
        app.set_tags(strings(
            all.iter().flat_map(|c| &c.tags).collect::<BTreeSet<_>>(),
        ));
        app.set_count_all(all.len() as i32);
        app.set_count_favourites(count(&|c| c.favourite));
        app.set_count_recent(count(&|c| is_recent(c, now)));
        set_rows(&state.top, all.iter().take(MOST_USED).map(item).collect());
        let rows = all.iter().filter(|c| matches(c, &filter, &query, now));
        set_rows(&state.rows, rows.map(item).collect());
        let group = filter.strip_prefix("g:").unwrap_or_default();
        app.set_group_notes(state.defaults_of(group).notes.into());
    });
}

/// Fills the list of shared logins in the settings.
fn show_logins(window: &MainWindow) {
    let logins = STATE.with_borrow(|s| {
        let login = |l: &Login| SharedLogin {
            id: l.id as i32,
            name: l.username.as_str().into(),
            password_saved: s.logins.contains(&l.id),
            used: (s.connections.iter())
                .filter(|c| s.resolved(c).login == Some(l.id))
                .count() as i32,
        };
        s.shared.iter().map(login).collect::<Vec<_>>()
    });
    let app = window.global::<App>();
    app.set_logins(ModelRc::new(VecModel::from(logins)));
}

/// What to choose from: `first`, and then the shared logins.
fn shared_names(mut first: Vec<SharedString>) -> ModelRc<SharedString> {
    STATE.with_borrow(|s| first.extend(s.shared.iter().map(|l| (&l.username).into())));
    ModelRc::new(VecModel::from(first))
}

fn group_form(name: &str) -> GroupForm {
    STATE.with_borrow(|s| {
        let d = s.defaults_of(name);
        let place = s.shared.iter().position(|l| Some(l.id) == d.login);
        GroupForm {
            name: name.into(),
            login: place.map_or(0, |i| i as i32 + 1),
            login_name: place.map_or("", |i| &s.shared[i].username).into(),
            gateway: d.gateway.into(),
            jump_host: d.jump_host.into(),
            share_clipboard: d.share_clipboard,
            sign_in: choice_of(SIGN_INS.into_iter(), &d.sign_in),
            environment: choice_of(ENVIRONMENTS.into_iter().map(|e| e.0), &d.environment),
            notes: d.notes.into(),
        }
    })
}

/// Opens the defaults of the group on the home page.
fn edit_group(window: &MainWindow) {
    let app = window.global::<App>();
    app.set_group_form(group_form(&app.get_filter_name()));
    let logins = shared_names(vec![app.invoke_no_login_text()]);
    app.set_group_logins(logins);
    app.set_problem(Problem::None);
    app.set_popup(Popup::Group);
}

fn save_group(window: &MainWindow) {
    let app = window.global::<App>();
    let form = app.get_group_form();
    let login = STATE.with_borrow(|s| {
        let place = usize::try_from(form.login - 1).ok()?;
        s.shared.get(place).map(|l| l.id)
    });
    let defaults = |gateway: &str, jump_host: &str| Defaults {
        group: form.name.to_string(),
        login,
        gateway: gateway.to_owned(),
        jump_host: jump_host.to_owned(),
        share_clipboard: form.share_clipboard,
        sign_in: SIGN_INS
            .get(form.sign_in as usize)
            .copied()
            .unwrap_or_default(),
        environment: (ENVIRONMENTS.get(form.environment as usize))
            .map(|e| e.0)
            .unwrap_or_default(),
        notes: form.notes.to_string(),
    };
    if defaults(&form.gateway, "").validated().is_err() {
        app.set_problem(Problem::Gateway);
    } else if defaults("", &form.jump_host).validated().is_err() {
        app.set_problem(Problem::JumpHost);
    } else {
        send(Command::SaveDefaults(defaults(
            &form.gateway,
            &form.jump_host,
        )));
        app.set_popup(Popup::None);
    }
}

/// Runs a file dialog on its own thread, and `done` with its result on the UI thread.
fn in_dialog<T: Send + 'static>(
    dialog: impl FnOnce(isize) -> Option<T> + Send + 'static,
    done: impl FnOnce(&MainWindow, T) + Send + 'static,
) {
    let owner = host::handle();
    std::thread::spawn(move || {
        if let Some(result) = dialog(owner) {
            // Fails only while the app is closing.
            let _ = slint::invoke_from_event_loop(move || with_window(|w| done(w, result)));
        }
    });
}

fn read_files(files: &[PathBuf], require_nla: bool) -> Result<Imported, Unreadable> {
    let mut all = Imported::default();
    for file in files {
        let bytes = std::fs::read(file).map_err(|_| Unreadable::Other)?;
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let read = nexdesk_core::parse_file(&name, &bytes, require_nla);
        all.append(read.map_err(|e| match e {
            ImportError::Encrypted => Unreadable::Encrypted,
            ImportError::Unknown => Unreadable::Other,
        })?);
    }
    Ok(all)
}

fn choose_import(window: &MainWindow) {
    let require_nla = window.global::<App>().get_require_nla();
    in_dialog(
        move |owner| {
            let files = host::open_files(owner, PathBuf::new(), "*.rdp;*.csv;*.xml", true);
            (!files.is_empty()).then(|| read_files(&files, require_nla))
        },
        show_import,
    );
}

/// Tells what is in the files before anything is saved.
fn show_import(window: &MainWindow, read: Result<Imported, Unreadable>) {
    let summary = STATE.with_borrow_mut(|s| {
        let mut file = match read {
            Ok(file) => file,
            Err(unreadable) => {
                return Import {
                    unreadable,
                    ..Default::default()
                };
            }
        };
        let known = file.drop_known(&s.connections);
        let count = |f: &dyn Fn(&Connection) -> bool| {
            file.connections.iter().filter(|c| f(c)).count() as i32
        };
        let summary = Import {
            unreadable: Unreadable::None,
            count: file.connections.len() as i32,
            known: known as i32,
            skipped: file.skipped as i32,
            with_password: count(&|c| gets_saved_password(s, &file, c)),
            with_drives: count(&|c| c.share_drives),
            others: !file.logins.is_empty() || !file.defaults.is_empty(),
        };
        s.importing = Some(file);
        summary
    });
    let app = window.global::<App>();
    app.set_import(summary);
    app.set_popup(Popup::Import);
}

/// Whether a connection from a file would sign in with a shared password that is saved here.
fn gets_saved_password(state: &State, file: &Imported, c: &Connection) -> bool {
    let name = |logins: &[Login], id: Option<i64>| {
        let login = logins.iter().find(|l| Some(l.id) == id);
        login.map(|l| l.username.to_lowercase())
    };
    let here = state.defaults.iter().find(|d| d.group == c.group);
    let there = file.defaults.iter().find(|d| d.group == c.group);
    let username = match (c.login, here, there) {
        (Some(_), ..) => name(&file.logins, c.login),
        // The defaults that exist stay as they are.
        (None, Some(d), _) => name(&state.shared, d.login),
        (None, None, Some(d)) => name(&file.logins, d.login),
        _ => None,
    };
    let saved = |l: &&Login| state.logins.contains(&l.id);
    c.kind.has_login()
        && (state.shared.iter().filter(saved)).any(|l| Some(l.username.to_lowercase()) == username)
}

/// Writes a file where the user chooses.
fn export(name: String, content: Vec<u8>) {
    in_dialog(
        move |owner| {
            let file = host::save_file(owner, &name)?;
            std::fs::write(file, content).err()
        },
        |window, error| {
            let app = window.global::<App>();
            app.set_storage_error(slint::format!("{error}"));
        },
    );
}

fn export_all() {
    let text =
        STATE.with_borrow(|s| nexdesk_core::export_csv(&s.connections, &s.shared, &s.defaults));
    export("nexdesk.csv".into(), text.into_bytes());
}

/// Saves the connection in the editor, as it was last saved, in a file for Windows' own client.
fn export_one() {
    let file = STATE.with_borrow(|s| {
        let c = s.connections.iter().find(|c| c.id == s.editing)?;
        let name = format!("{}.rdp", worker::file_name(&c.name));
        Some((name, nexdesk_core::export_rdp(&s.resolved(c))))
    });
    if let Some((name, content)) = file {
        export(name, content);
    }
}

fn open_logs() {
    // The folder is not there before the first log.
    let opened = worker::log_folder().and_then(|folder| {
        std::fs::create_dir_all(&folder)?;
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let explorer = PathBuf::from(windows).join("explorer.exe");
        std::process::Command::new(explorer).arg(folder).spawn()?;
        Ok(())
    });
    if let Err(e) = opened {
        with_window(|w| handle(w, Reply::Failed(e.into())));
    }
}

fn strings<'a>(list: impl IntoIterator<Item = &'a String>) -> ModelRc<SharedString> {
    let list: Vec<SharedString> = list.into_iter().map(Into::into).collect();
    ModelRc::new(VecModel::from(list))
}

/// Opens the editor for a saved connection, or for a new one.
fn edit(window: &MainWindow, id: Option<i64>) {
    let app = window.global::<App>();
    let new = Connection {
        require_nla: app.get_require_nla(),
        ..Default::default()
    };
    STATE.with_borrow_mut(|state| {
        let saved = state
            .connections
            .iter()
            .find(|c| id.is_some() && c.id == id);
        app.set_form(to_form(saved.unwrap_or(&new), &state.shared));
        app.set_is_saved(saved.is_some());
        app.set_password_saved(id.is_some_and(|id| state.logins.contains(&id)));
        state.editing = saved.and(id);
        state.saving = false;
    });
    app.set_problem(Problem::None);
    app.set_popup(Popup::Editor);
    if app.get_form().kind == ui::Kind::Serial {
        find_ports();
    }
}

/// Fills the editor's list of serial ports, off the UI thread.
fn find_ports() {
    std::thread::spawn(|| {
        let ports = nexdesk_rdp::serial_ports();
        // Fails only while the app is closing.
        let _ = slint::invoke_from_event_loop(move || {
            with_window(|w| {
                let app = w.global::<App>();
                let label = |(name, device): &(String, String)| match device.as_str() {
                    "" => name.clone(),
                    _ => format!("{name} – {device}"),
                };
                let mut form = app.get_form();
                let chosen = form.com.split(' ').next().unwrap_or_default();
                if let Some(port) = ports.iter().find(|p| p.0 == chosen) {
                    form.com = label(port).into();
                    app.set_form(form);
                }
                app.set_ports(strings(&ports.iter().map(label).collect::<Vec<_>>()));
            });
        });
    });
}

fn save(window: &MainWindow) {
    let app = window.global::<App>();
    let (id, saving) = STATE.with_borrow(|s| (s.editing, s.saving));
    if saving {
        return; // A second click would save a new connection twice.
    }
    let (form, password) = (app.get_form(), app.get_password());
    let connection = STATE.with_borrow(|s| {
        let group = s.defaults_of(&form.group);
        let connection = from_form(&form, id, &s.shared, &group)?;
        let own = s.resolved(&connection).login == Some(0);
        Ok((connection, own))
    });
    let typed = form.kind == ui::Kind::Ssh
        && matches!(connection, Ok((_, true)))
        && !form.with_key
        && !app.get_password_saved()
        && !password.is_empty();
    let problem = match connection {
        Ok((c, _)) if typed && c.username.is_empty() => Problem::Username,
        Ok((connection, _)) => {
            STATE.with_borrow_mut(|s| s.saving = true);
            let login = typed.then(|| Credential {
                username: connection.username.clone(),
                password: Zeroizing::new(password.encode_utf16().collect()),
            });
            send(Command::Save(connection.into(), login));
            Problem::None
        }
        Err(InvalidConnection::Port) => Problem::Port,
        Err(InvalidConnection::Username) => Problem::Username,
        Err(InvalidConnection::KeyFile) => Problem::KeyFile,
        Err(InvalidConnection::Gateway) => Problem::Gateway,
        Err(InvalidConnection::Mac) => Problem::Mac,
        // The editor only offers sizes that are valid.
        Err(InvalidConnection::Host | InvalidConnection::Resolution) => Problem::Host,
    };
    app.set_problem(problem);
}

fn handle(window: &MainWindow, reply: Reply) {
    let app = window.global::<App>();
    let saving = STATE.with_borrow_mut(|s| std::mem::take(&mut s.saving));
    let Loaded {
        list,
        shared,
        defaults,
        logins,
        settings,
        stored,
        problem,
    } = match reply {
        Reply::Loaded(loaded) => loaded,
        Reply::Failed(error) => {
            app.set_storage_error(slint::format!("{error}"));
            scan::refresh(window);
            return;
        }
    };
    let problem = problem.map(|e| slint::format!("{e}"));
    app.set_storage_error(problem.unwrap_or_default());
    let editing = STATE.with_borrow_mut(|state| {
        state.connections = list;
        state.shared = shared;
        state.defaults = defaults;
        state.logins = logins;
        state.settings = settings;
        state.editing.is_some_and(|id| state.logins.contains(&id))
    });
    app.set_password_saved(editing);
    apply_look(window);
    check_servers(window);
    show_list(window);
    show_logins(window);
    scan::refresh(window);
    sessions::refresh_tabs(window);
    if saving && let Some(id) = stored {
        // It may be another server now.
        STATE.with_borrow_mut(|s| (s.upkeep.remove(&id), s.proxmox.remove(&id)));
        show_list(window);
        app.set_popup(Popup::None);
        let form = app.get_form();
        let own = STATE.with_borrow(|s| {
            let saved = s.connections.iter().find(|c| c.id == Some(id));
            saved.map(|c| s.resolved(c)).is_some_and(|c| {
                c.login == Some(0) && c.sign_in.unwrap_or_default().with_password()
            })
        });
        if form.remember && form.kind == ui::Kind::Rdp && own {
            sessions::save_login(window, id);
        }
    }
}

/// Applies the user's settings and those of Windows to every open window.
fn apply_look(window: &MainWindow) {
    let app = window.global::<App>();
    let setting = |key: &str| STATE.with_borrow(|s| s.settings.get(key).cloned());
    let theme = setting("theme").unwrap_or_else(|| "system".into());
    // SAFETY: only reads a setting. 0x14 is Norwegian, in the low 10 bits.
    let norwegian = || unsafe { GetUserDefaultUILanguage() } & 0x3ff == 0x14;
    let language =
        setting("language").unwrap_or_else(|| if norwegian() { "nb" } else { "en" }.into());
    // Fails only for a language that is not bundled, and then English stays.
    let _ = slint::select_bundled_translation(&language);
    app.set_language(language.into());
    app.set_require_nla(setting("require-nla").is_none_or(|v| v != "0"));
    app.set_log(setting("log").is_some_and(|v| v == "1"));
    let scheme = match theme.as_str() {
        "light" => ColorScheme::Light,
        "dark" => ColorScheme::Dark,
        // Not `Unknown`: Slint stops following Windows once a scheme is set, and shows light colours.
        _ if host::dark() => ColorScheme::Dark,
        _ => ColorScheme::Light,
    };
    app.set_theme(theme.into());

    fn effects(tokens: Tokens) {
        let (glass, motion) = host::effects();
        tokens.set_glass(glass);
        tokens.set_motion(motion);
    }
    effects(Tokens::get(window));
    window.invoke_use_scheme(scheme);
    if let Some(quick) = overlays::quick() {
        effects(Tokens::get(&quick));
        quick.invoke_use_scheme(scheme);
    }
    if let Some(bar) = overlays::bar() {
        effects(Tokens::get(&bar));
        bar.invoke_use_scheme(scheme);
    }
}

fn press(shortcut: Shortcut) {
    with_window(|window| {
        // A dialog may hold unsaved text, and a session would cover it.
        if window.global::<App>().get_popup() != Popup::None {
            return;
        }
        if shortcut != Shortcut::QuickSwitch {
            overlays::hide_quick_switch(window);
        }
        match shortcut {
            Shortcut::Tab(index) => sessions::go_to_tab(window, index),
            Shortcut::Step(by) => sessions::step(window, by),
            Shortcut::QuickSwitch => overlays::toggle_quick_switch(window),
            Shortcut::FullScreen => sessions::toggle_full(window),
            Shortcut::CloseTab => sessions::close_shown(window),
        }
    });
}

/// Attaches to the native window, which exists only once the event loop has run.
fn attach() {
    with_window(|window| {
        if host::attach(window.window()) {
            host::see_through(window.get_see_through());
            host::on_layout(|| {
                let _ = slint::invoke_from_event_loop(|| with_window(sessions::place));
            });
            host::on_activate(sessions::focus_current);
            host::on_look(|| {
                let _ = slint::invoke_from_event_loop(|| with_window(apply_look));
            });
            shortcuts::listen(press);
        } else {
            slint::Timer::single_shot(Duration::from_millis(1), attach);
        }
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ssh.exe runs NexDesk like this to ask for a password. First, before anything that takes time.
    if let Some(answered) = nexdesk_rdp::askpass() {
        std::process::exit(i32::from(!answered));
    }
    // A library that lies in one of the folders in PATH must not run inside NexDesk.
    // SAFETY: a plain value. Failure leaves the usual search.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) };
    // The uninstaller runs this when the user chooses to delete everything.
    if std::env::args().nth(1).as_deref() == Some("--remove-data") {
        return Ok(worker::remove_data()?);
    }
    if host::already_running() {
        return Ok(());
    }
    // Groups the window with its Start menu shortcut. Only looks change if it fails.
    // SAFETY: passes a static string.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(w!("no.kgtech.nexdesk")) };
    // Reads the connections while the window is made.
    let (commands, replies) = worker::start(|| {
        // Fails while the app starts, which looks for replies itself, and while it closes.
        let _ = slint::invoke_from_event_loop(take_replies);
    });
    let window = MainWindow::new()?;
    let app = window.global::<App>();
    STATE.with_borrow_mut(|s| {
        s.window = Some(window.as_weak());
        s.commands = Some(commands);
        s.checks = Some(reach::start(|server, answered| {
            // Fails only while the app is closing.
            let _ = slint::invoke_from_event_loop(move || show_reach(server, answered));
        }));
        app.set_rows(ModelRc::from(s.rows.clone()));
        app.set_top(ModelRc::from(s.top.clone()));
        app.set_devices(ModelRc::new(VecModel::default()));
        app.set_tabs(ModelRc::from(s.sessions.model()));
    });
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.set_licences(include_str!("../licences.txt").into());
    Tokens::get(&window).on_glow(backdrop::picture);
    window.on_see_through_changed(|| with_window(|w| host::see_through(w.get_see_through())));
    apply_look(&window);

    app.on_filter_changed(|| with_window(show_list));
    app.on_open_all(|| with_window(sessions::open_all));
    app.on_open(|id| with_window(|w| sessions::open(w, id.into())));
    app.on_maintain(|id| with_window(|w| maintain::open(w, id.into())));
    app.on_choose(|index, on| with_window(|w| maintain::choose(w, index, on)));
    app.on_plan_job(|job| with_window(|w| maintain::plan(w, job)));
    app.on_open_files(|id| with_window(|w| files::open(w, id.into())));
    app.on_pick_file(|entry| with_window(|w| files::pick(w, entry)));
    app.on_files_up(|| with_window(files::up));
    app.on_send_files(|| with_window(files::send));
    app.on_replace_files(|yes| with_window(|w| files::replace(w, yes)));
    app.on_stop_files(files::stop);
    app.on_open_scan(|| with_window(scan::open));
    app.on_start_scan(|| with_window(scan::start));
    app.on_stop_scan(|| with_window(scan::stop));
    app.on_add_device(|device, kind| with_window(|w| scan::add(w, &device, kind)));
    app.on_sort_devices(|by_name| with_window(|w| scan::sort(w, by_name)));
    app.on_star_device(|index| with_window(|w| scan::star(w, index)));
    app.on_begin_plan(|| with_window(maintain::begin));
    app.on_cancel_plan(|| with_window(|w| w.global::<App>().set_plan(ui::Plan::default())));
    app.on_star(|id| {
        let found = STATE.with_borrow(|s| {
            let mut c = s
                .connections
                .iter()
                .find(|c| c.id == Some(id.into()))?
                .clone();
            c.favourite = !c.favourite;
            Some(c)
        });
        if let Some(connection) = found {
            send(Command::Save(connection.into(), None));
        }
    });
    app.on_edit(|id| with_window(|w| edit(w, Some(id.into()))));
    app.on_new_connection(|| with_window(|w| edit(w, None)));
    app.on_save(|| with_window(save));
    app.on_delete(|| {
        if let Some(id) = STATE.with_borrow(|s| s.editing) {
            with_window(|w| {
                w.global::<App>().set_popup(Popup::None);
                sessions::close_tab(w, id);
            });
            send(Command::Delete(id));
        }
    });
    app.on_replace_password(|| {
        if let Some(id) = STATE.with_borrow(|s| s.editing) {
            with_window(|w| sessions::save_login(w, id));
        }
    });
    app.on_forget_password(|| {
        if let Some(id) = STATE.with_borrow(|s| s.editing) {
            send(Command::ForgetPassword(id));
        }
    });
    app.on_find_ports(find_ports);
    app.on_browse_key(|| {
        in_dialog(host::pick_key_file, |w, file| {
            let app = w.global::<App>();
            let key_file = file.into();
            app.set_form(Form {
                key_file,
                ..app.get_form()
            });
        });
    });
    app.on_group_of(|name| group_form(&name));
    let weak = window.as_weak();
    app.on_login_choices(move |group| {
        let Some(window) = weak.upgrade() else {
            return ModelRc::default();
        };
        let app = window.global::<App>();
        let group = app.invoke_group_login_text(group_form(&group).login_name);
        shared_names(vec![app.invoke_own_login_text(), group])
    });
    app.on_edit_group(|| with_window(edit_group));
    app.on_save_group(|| with_window(save_group));
    app.on_change_login(|id| {
        let id = Some(i64::from(id)).filter(|id| *id != 0);
        with_window(|w| sessions::save_shared_login(w, id));
    });
    app.on_delete_login(|id| send(Command::DeleteLogin(id.into())));
    app.on_choose_import(|| with_window(choose_import));
    app.on_import_now(|| {
        if let Some(file) = STATE.with_borrow_mut(|s| s.importing.take()) {
            send(Command::Import(file));
        }
    });
    app.on_export_all(export_all);
    app.on_export_one(export_one);
    app.on_open_logs(open_logs);
    app.on_answer(|yes| with_window(|w| sessions::answer(w, yes)));
    app.on_popup_closed(|| {
        with_window(|w| {
            // shortcut: Slint's own copies of the text are freed but not zeroed, needs a native field.
            w.global::<App>().set_password(SharedString::default());
            files::closed(w);
            scan::stop(w);
            sessions::show_question(w);
        });
    });
    app.on_forget_all(|| send(Command::ForgetAll));
    app.on_set(|key, value| {
        let key = ["theme", "language", "require-nla", "log"]
            .into_iter()
            .find(|k| key == *k);
        if let Some(key) = key {
            send(Command::Set(key, value.into()));
        }
    });
    app.on_look_for_update(|| with_window(|w| look_for_update(w, false)));
    app.on_install_update(|| with_window(install_update));
    app.on_show(|view| with_window(|w| sessions::show(w, view)));
    app.on_go(|id| with_window(|w| sessions::go(w, id.into())));
    app.on_close_tab(|id| with_window(|w| sessions::close_tab(w, id.into())));
    app.on_retry(|| with_window(sessions::retry));
    app.on_examine(|| with_window(sessions::examine));
    app.on_ctrl_alt_del(|| with_window(sessions::send_ctrl_alt_del));
    app.on_toggle_full(|| with_window(sessions::toggle_full));
    app.on_open_palette(|| with_window(overlays::toggle_quick_switch));
    app.on_area_changed(|| with_window(sessions::place));
    app.on_minimise(|| with_window(|w| w.window().set_minimized(true)));
    app.on_maximise(|| with_window(|w| w.window().set_maximized(!w.window().is_maximized())));
    app.on_quit(|| {
        sessions::close_all();
    });
    window.window().on_close_requested(sessions::close_all);

    // Usually here already, and then the window opens with its list. Otherwise it follows later.
    if let Ok(reply) = replies.recv_timeout(Duration::from_millis(100)) {
        handle(&window, reply);
    }
    STATE.with_borrow_mut(|s| s.replies = Some(replies));
    let recheck = slint::Timer::default();
    recheck.start(slint::TimerMode::Repeated, CHECK_EVERY, || {
        with_window(check_servers);
        with_window(ask_to_update);
    });
    let updates = slint::Timer::default();
    updates.start(slint::TimerMode::Repeated, LOOK_FOR_UPDATES_EVERY, || {
        with_window(|w| look_for_update(w, true));
    });
    window.show()?;
    attach();
    look_for_update(&window, true);
    slint::Timer::single_shot(Duration::from_millis(500), host::release_startup_memory);
    slint::run_event_loop()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Connection {
        Connection {
            id: Some(7),
            kind: Kind::Rdp,
            key_file: String::new(),
            serial: Serial::default(),
            name: "Test".into(),
            host: "srv".into(),
            port: 3390,
            username: "ola".into(),
            domain: "KG".into(),
            group: "Drift".into(),
            tags: vec!["a".into(), "b".into()],
            favourite: true,
            resolution: Some((1280, 720)),
            fullscreen: false,
            require_nla: false,
            share_drives: true,
            share_clipboard: Some(false),
            login: Some(0),
            gateway: Some("gw".into()),
            mac: "00:1B:21:3C:4D:5E".into(),
            admin: true,
            sign_in: Some(SignIn::CredentialGuard),
            share_printers: true,
            share_smart_cards: true,
            sound: false,
            environment: Some(Environment::Production),
            notes: "a\nb".into(),
            last_used: None,
        }
    }

    /// Through the editor and back.
    fn edited(c: &Connection) -> Result<Connection, InvalidConnection> {
        from_form(&to_form(c, &[]), Some(7), &[], &Defaults::default())
    }

    #[test]
    fn form_round_trip_keeps_every_field() {
        let c = example();
        assert_eq!(edited(&c), Ok(c));
        let c = Connection {
            resolution: None,
            fullscreen: true,
            ..example()
        };
        assert_eq!(edited(&c), Ok(c));
        let c = Connection {
            kind: Kind::Ssh,
            admin: false,
            sign_in: None,
            key_file: "C:\\k".into(),
            domain: String::new(),
            resolution: None,
            ..example()
        };
        assert_eq!(edited(&c), Ok(c));
        let mut c = Connection {
            kind: Kind::Telnet,
            admin: false,
            sign_in: None,
            username: String::new(),
            domain: String::new(),
            resolution: None,
            login: None,
            gateway: None,
            mac: String::new(),
            ..example()
        };
        for kind in [Kind::Telnet, Kind::Raw] {
            c.kind = kind;
            assert_eq!(edited(&c), Ok(c.clone()));
        }
        let rlogin = Connection {
            kind: Kind::Rlogin,
            username: "ola".into(),
            ..c.clone()
        };
        assert_eq!(edited(&rlogin), Ok(rlogin));
        c.kind = Kind::Serial;
        (c.host, c.port) = ("COM12".into(), 0);
        c.serial = Serial {
            speed: 115_200,
            data_bits: 7,
            parity: 2,
            stop_bits: 1,
            flow: 3,
        };
        assert_eq!(edited(&c), Ok(c.clone()));
        let mut form = to_form(&c, &[]);
        form.com = "COM12 – USB Serial Port".into();
        assert_eq!(from_form(&form, Some(7), &[], &Defaults::default()), Ok(c));
    }

    #[test]
    fn an_unreadable_port_is_reported() {
        let mut form = to_form(&example(), &[]);
        form.port = "70000".into();
        let c = from_form(&form, None, &[], &Defaults::default());
        assert_eq!(c, Err(InvalidConnection::Port));
    }

    #[test]
    fn the_editor_keeps_what_follows_the_group_and_drops_what_it_hides() {
        let shared = [Login {
            id: -4,
            username: "admin".into(),
        }];
        let group = Defaults {
            login: Some(-4),
            gateway: "gw".into(),
            ..Default::default()
        };
        let mut form = to_form(&Connection::default(), &shared);
        form.host = "a".into();
        let c = from_form(&form, None, &shared, &group).unwrap();
        assert_eq!((c.login, c.gateway, c.share_clipboard), (None, None, None));
        // Typed before the group was chosen, and no longer on screen.
        form.username = "ola".into();
        form.gateway = "other".into();
        form.direct = true;
        let c = from_form(&form, None, &shared, &group).unwrap();
        assert_eq!((c.login, c.username.as_str()), (None, ""));
        assert_eq!(c.gateway.as_deref(), Some(""));
        form.login = 2;
        let c = from_form(&form, None, &shared, &Defaults::default()).unwrap();
        assert_eq!((c.login, c.gateway.as_deref()), (Some(-4), Some("other")));
        assert_eq!(to_form(&c, &shared).login, 2);
        assert_eq!(to_form(&c, &[]).login, 0);
    }

    #[test]
    fn an_import_tells_when_it_would_use_a_saved_password() {
        let login = |id, username: &str| Login {
            id,
            username: username.into(),
        };
        let prod = |login| Defaults {
            group: "Prod".into(),
            login: Some(login),
            ..Default::default()
        };
        let file = Imported {
            logins: vec![login(-1, "ADMIN"), login(-2, "other")],
            ..Default::default()
        };
        let mut state = State {
            shared: vec![login(-9, "admin")],
            ..Default::default()
        };
        let named = Connection {
            login: Some(-1),
            ..Default::default()
        };
        let grouped = Connection {
            group: "Prod".into(),
            ..Default::default()
        };
        assert!(!gets_saved_password(&state, &file, &named));
        state.logins.insert(-9);
        assert!(gets_saved_password(&state, &file, &named));
        assert!(!gets_saved_password(&state, &file, &grouped));
        state.defaults.push(prod(-9));
        assert!(gets_saved_password(&state, &file, &grouped));
    }

    #[test]
    fn filters_combine_with_the_search_text() {
        let c = example();
        for filter in ["all", "favourites", "g:Drift", "#b"] {
            assert!(matches(&c, filter, "SRV:33", 0), "{filter}");
            assert!(matches(&c, filter, "drift", 0), "{filter}");
            assert!(!matches(&c, filter, "other", 0), "{filter}");
        }
        for filter in ["recent", "g:Dri", "#c"] {
            assert!(!matches(&c, filter, "", 0), "{filter}");
        }
    }
}
