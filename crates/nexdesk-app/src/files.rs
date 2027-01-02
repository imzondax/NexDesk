// NexDesk, ZNDX Software
//! The dialog that copies files to and from the SSH server on screen.
use crate::maintain::{self, Login, Work};
use crate::ui::{App, FileEntry, MainWindow, Popup, Upkeep};
use crate::worker::{self, Reply, file_name};
use crate::{STATE, handle, host, in_dialog, sessions, with_window};
use nexdesk_rdp::{Entry, Files, SshTarget, Trouble, inside};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};

enum Order {
    List(String),
    /// From the server, and where to save it.
    Fetch(String, PathBuf),
    /// The files, and whether they may replace those that are there.
    Send(Vec<PathBuf>, bool),
}

/// The open dialog. Dropping it ends its thread, which stops a copy on the way.
pub struct Dialog {
    orders: Sender<Order>,
    stop: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    /// Chosen, and waiting until the user says whether to replace the old ones.
    chosen: Vec<PathBuf>,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        self.closed.store(true, Relaxed);
        self.stop.store(true, Relaxed);
    }
}

fn order(order: Order) {
    with_window(|w| {
        let app = w.global::<App>();
        app.set_files_busy(true);
        app.set_files_percent(0);
        app.set_files_trouble(Upkeep::default());
    });
    STATE.with_borrow(|s| {
        if let Some(dialog) = &s.files {
            dialog.stop.store(false, Relaxed);
            // The thread lives as long as the dialog, so sending cannot fail.
            let _ = dialog.orders.send(order);
        }
    });
}

pub fn open(window: &MainWindow, id: i64) {
    let connection = STATE.with_borrow(|s| {
        let found = s.connections.iter().find(|c| c.id == Some(id));
        found.map(|c| s.resolved(c))
    });
    let Some(connection) = connection else { return };
    let known_hosts = match worker::known_hosts() {
        Ok(file) => file,
        Err(e) => return handle(window, Reply::Failed(e.into())),
    };
    let app = window.global::<App>();
    app.set_files_name(connection.name.as_str().into());
    app.set_files_path(Default::default());
    app.set_files(Default::default());
    app.set_files_replace(Default::default());
    let work = Work::new(window, id, connection);
    let (orders, received) = channel();
    let (stop, closed) = (Arc::default(), Arc::default());
    let dialog = Dialog {
        orders,
        stop: Arc::clone(&stop),
        closed: Arc::clone(&closed),
        chosen: Vec::new(),
    };
    STATE.with_borrow_mut(|s| s.files = Some(dialog));
    app.set_popup(Popup::Files);
    // The session is a window of its own, which would cover the dialog.
    sessions::update_view(window);
    let parent = host::handle();
    std::thread::spawn(move || {
        // From now on without asking, also when the password is not saved.
        let login = match maintain::login(&work, parent) {
            Ok(Some(login)) => login,
            Ok(None) => return show(&closed, |w| w.global::<App>().set_popup(Popup::None)),
            Err(e) => {
                return show(&closed, move |w| {
                    w.global::<App>().set_popup(Popup::None);
                    handle(w, Reply::Failed(e.into()));
                });
            }
        };
        serve(&work, &login, &known_hosts, &received, &stop, &closed);
    });
    order(Order::List(".".into()));
}

/// Changes the dialog, unless it has closed or belongs to another server now.
fn show(closed: &Arc<AtomicBool>, change: impl FnOnce(&MainWindow) + Send + 'static) {
    let closed = closed.clone();
    // Fails only while the app is closing.
    let _ = slint::invoke_from_event_loop(move || {
        if !closed.load(Relaxed) {
            with_window(change);
        }
    });
}

fn serve(
    work: &Work,
    login: &Login,
    known_hosts: &std::path::Path,
    orders: &Receiver<Order>,
    stop: &AtomicBool,
    closed: &Arc<AtomicBool>,
) {
    let target = || -> SshTarget { work.target(login, known_hosts.to_owned()) };
    let shown = Cell::new(0);
    let go_on = |percent: u8| {
        if shown.replace(percent) != percent {
            show(closed, move |w| {
                w.global::<App>().set_files_percent(percent.into());
            });
        }
        !stop.load(Relaxed)
    };
    let files = Files {
        target: &target,
        passphrase: work.passphrase(),
        go_on: &go_on,
    };
    let mut folder = String::from(".");
    while let Ok(order) = orders.recv() {
        let mut result = Ok(());
        let list = match order {
            Order::List(to) => Some(to),
            Order::Fetch(from, to) => {
                result = files.fetch(&from, &to);
                None
            }
            Order::Send(sources, replace) => {
                for from in sources {
                    let name = from.file_name().unwrap_or_default().to_string_lossy();
                    result = files.send(&from, &inside(&folder, &name), replace);
                    if result.is_err() {
                        break;
                    }
                }
                Some(folder.clone())
            }
        };
        let listed = list.map(|folder| files.list(&folder));
        let trouble = match (&result, &listed) {
            _ if stop.load(Relaxed) => None,
            (Err(trouble), _) | (Ok(()), Some(Err(trouble))) => Some(trouble.clone()),
            _ => None,
        };
        // Then the same login would fail again, and could lock the account.
        let refused = matches!(trouble, Some(Trouble::Refused { .. }));
        let trouble = trouble.map(|t| work.trouble(&t)).unwrap_or_default();
        let listed = listed.and_then(Result::ok);
        if let Some((path, _)) = &listed {
            folder.clone_from(path);
        }
        show(closed, move |w| {
            let app = w.global::<App>();
            if let Some((path, entries)) = listed {
                let entry = |e: Entry| FileEntry {
                    name: e.name.into(),
                    folder: e.folder,
                };
                let entries: Vec<_> = entries.into_iter().map(entry).collect();
                app.set_files_path(path.into());
                app.set_files(ModelRc::new(VecModel::from(entries)));
            }
            app.set_files_trouble(trouble);
            app.set_files_busy(refused);
        });
        if refused {
            return;
        }
    }
}

/// Goes to a folder, or saves a file where the user chooses.
pub fn pick(window: &MainWindow, entry: FileEntry) {
    let app = window.global::<App>();
    let from = inside(&app.get_files_path(), &entry.name);
    if entry.folder {
        return order(Order::List(from));
    }
    // The server decides the name, and it must not lead out of the folder that the user chooses.
    let name = file_name(&entry.name);
    in_dialog(
        move |owner| host::save_file(owner, &name),
        move |_, to| order(Order::Fetch(from, to)),
    );
}

pub fn up(window: &MainWindow) {
    let path = window.global::<App>().get_files_path();
    let parent = path.trim_end_matches('/').rsplit_once('/').map(|p| p.0);
    order(Order::List(match parent {
        None | Some("") => "/".into(),
        Some(parent) => parent.into(),
    }));
}

pub fn send(_: &MainWindow) {
    in_dialog(
        |owner| {
            let files = host::open_files(owner, PathBuf::new(), "*.*", true);
            (!files.is_empty()).then_some(files)
        },
        |window, files: Vec<PathBuf>| {
            let app = window.global::<App>();
            let there = app.get_files();
            let name = |file: &PathBuf| file.file_name().map(|n| n.to_string_lossy().into_owned());
            let names = files.iter().filter_map(name);
            let old: Vec<String> = names
                .filter(|name| there.iter().any(|e| e.name == name.as_str()))
                .collect();
            if old.is_empty() {
                return order(Order::Send(files, false));
            }
            STATE.with_borrow_mut(|s| {
                if let Some(dialog) = &mut s.files {
                    dialog.chosen = files;
                }
            });
            app.set_files_replace(old.join(", ").into());
        },
    );
}

/// The user's answer to whether the files may replace old ones.
pub fn replace(window: &MainWindow, yes: bool) {
    window.global::<App>().set_files_replace(Default::default());
    let chosen = STATE.with_borrow_mut(|s| {
        let dialog = s.files.as_mut()?;
        Some(std::mem::take(&mut dialog.chosen))
    });
    if let Some(files) = chosen.filter(|files| yes && !files.is_empty()) {
        order(Order::Send(files, true));
    }
}

pub fn stop() {
    STATE.with_borrow(|s| {
        if let Some(dialog) = &s.files {
            dialog.stop.store(true, Relaxed);
        }
    });
}

/// Ends the thread, and shows the session again.
pub fn closed(window: &MainWindow) {
    if STATE.with_borrow_mut(|s| s.files.take()).is_some() {
        sessions::update_view(window);
    }
}
