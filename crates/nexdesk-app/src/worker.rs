// NexDesk, ZNDX Software
//! Runs storage and credential work on one thread, so the UI never waits for it.
use nexdesk_core::{Connection, Defaults, Imported, Login, Storage, StorageError};
use nexdesk_credentials::{Credential, CredentialError, CredentialStore, WindowsStore};
use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub enum Command {
    Load,
    /// With the login to save for it, if the user typed one.
    Save(Box<Connection>, Option<Credential>),
    Delete(i64),
    /// The network card of a connection's server, with the host it was found for.
    Learned(i64, String, String),
    /// The user connected, with what went wrong while saving the login, if anything.
    Used(i64, Option<CredentialError>),
    ForgetPassword(i64),
    ForgetAll,
    /// A shared login to change, or `None` for a new one.
    SaveLogin(Option<i64>, Credential),
    DeleteLogin(i64),
    SaveDefaults(Defaults),
    Import(Imported),
    Set(&'static str, String),
}

/// Everything the window shows from disk, sent after each command.
pub struct Loaded {
    pub list: Vec<Connection>,
    pub shared: Vec<Login>,
    pub defaults: Vec<Defaults>,
    /// The connections and shared logins with a saved password.
    pub logins: BTreeSet<i64>,
    pub settings: HashMap<String, String>,
    /// Set when the command saved this connection.
    pub stored: Option<i64>,
    /// The command worked, but Credential Manager did not.
    pub problem: Option<CredentialError>,
}

pub enum Reply {
    Loaded(Loaded),
    Failed(WorkerError),
}

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Credential(#[from] CredentialError),
}

/// The servers' keys that the user trusts, in the format of ssh.exe.
pub fn known_hosts() -> Result<PathBuf, StorageError> {
    Ok(database_path()?.with_file_name("known_hosts"))
}

pub fn log_folder() -> Result<PathBuf, StorageError> {
    Ok(database_path()?.with_file_name("logs"))
}

/// A new file for what the terminal of this connection shows.
pub fn log_file(name: &str) -> Result<File, StorageError> {
    let folder = log_folder()?;
    std::fs::create_dir_all(&folder)?;
    let name = format!("{} {}.log", crate::when::stamp(now()), file_name(name));
    let mut options = OpenOptions::new();
    Ok(options.append(true).create(true).open(folder.join(name))?)
}

/// Adds a line to the history of connections, which has no passwords and is never changed.
pub fn record(event: &str, connection: &str, detail: &str) -> Result<(), StorageError> {
    let folder = log_folder()?;
    std::fs::create_dir_all(&folder)?;
    let mut options = OpenOptions::new();
    let mut file = (options.append(true).create(true)).open(folder.join("connections.csv"))?;
    let heading = match file.metadata()?.len() {
        // The mark makes Excel read it as UTF-8.
        0 => "\u{feff}time,event,name,address,type,username,through,detail\r\n",
        _ => "",
    };
    // Windows explains some errors over many lines.
    let detail: Vec<&str> = detail.split_whitespace().collect();
    let (time, detail) = (
        crate::when::stamp(now()),
        nexdesk_core::cell(&detail.join(" ")),
    );
    // In one piece, so that two lines never mix.
    file.write_all(format!("{heading}{time},{event},{connection},{detail}\r\n").as_bytes())?;
    Ok(())
}

/// Without what Windows does not allow in the name of a file.
pub fn file_name(name: &str) -> String {
    let refused = |c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c);
    name.replace(refused, "_").chars().take(100).collect()
}

fn database_path() -> Result<PathBuf, StorageError> {
    let folder = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "LOCALAPPDATA is not set")
    })?;
    Ok(PathBuf::from(folder)
        // The old name of ZNDX Software. Another folder would hide the connections people have.
        .join("KG Tech")
        .join("NexDesk")
        .join("nexdesk.db"))
}

/// Deletes every saved password, and then the connections and settings.
pub fn remove_data() -> Result<(), WorkerError> {
    WindowsStore::default().delete_all()?;
    let database = database_path()?;
    let names = [
        "nexdesk.db",
        "nexdesk.db-journal",
        "nexdesk.db-wal",
        "nexdesk.db-shm",
        "known_hosts",
        "known_hosts.old",
    ];
    let folder = database.parent().and_then(|f| std::fs::read_dir(f).ok());
    let copies = (folder.into_iter().flatten().flatten()).map(|entry| entry.path());
    let copies = copies.filter(|path| {
        let name = path.file_name().unwrap_or_default();
        nexdesk_core::is_copy(&name.to_string_lossy())
    });
    let names = names.map(|name| database.with_file_name(name));
    for file in names.into_iter().chain(copies) {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(StorageError::from(e).into());
            }
            _ => {}
        }
    }
    match std::fs::remove_dir_all(log_folder()?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(StorageError::from(e).into());
        }
        _ => {}
    }
    // Only removes "NexDesk" and "KG Tech" when they are empty.
    for folder in database.ancestors().skip(1).take(2) {
        let _ = std::fs::remove_dir(folder);
    }
    Ok(())
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn server_and_user(c: &Connection) -> impl PartialEq + '_ {
    let user = (&c.username, &c.domain, &c.key_file);
    let shared = c.login.filter(|id| *id < 0);
    (c.kind, &c.host, c.port, user, shared)
}

fn run(
    command: Command,
    storage: &Storage,
    logins: &dyn CredentialStore,
    now: i64,
) -> Result<Reply, WorkerError> {
    let (mut stored, mut problem) = (None, None);
    match command {
        Command::Load => {}
        Command::Save(mut new, login) => {
            let old = storage
                .ranked(now)?
                .into_iter()
                .find(|c| c.id.is_some() && c.id == new.id);
            // Another server has another network card, unless the user changed both.
            if let Some(old) = &old
                && old.host != new.host
                && old.mac == new.mac
            {
                new.mac.clear();
            }
            // A password must never go to another server or user than it was saved for.
            if let Some(old) = old
                && server_and_user(&old) != server_and_user(&new)
                && let Some(id) = old.id
            {
                logins.delete(id)?;
            }
            let id = storage.save(*new)?;
            stored = Some(id);
            problem = login.and_then(|login| logins.save(id, &login).err());
        }
        Command::Learned(id, host, mac) => storage.learn_mac(id, &host, &mac)?,
        Command::Delete(id) => {
            // The password goes first: if that fails, the connection stays and can be deleted again.
            logins.delete(id)?;
            storage.delete(id)?;
        }
        Command::Used(id, not_saved) => {
            problem = not_saved;
            storage.record_use(id, now)?;
        }
        Command::Set(key, value) => storage.set(key, &value)?,
        Command::ForgetPassword(id) => {
            logins.delete(id)?;
        }
        Command::ForgetAll => {
            logins.delete_all()?;
        }
        Command::SaveLogin(id, login) => {
            let id = storage.save_login(id, &login.username)?;
            problem = logins.save(id, &login).err();
        }
        Command::DeleteLogin(id) => {
            // In the same order as for a connection.
            logins.delete(id)?;
            storage.delete_login(id)?;
        }
        Command::SaveDefaults(defaults) => storage.save_defaults(defaults)?,
        Command::Import(file) => storage.import(file)?,
    }
    // Connections stay usable when Windows blocks Credential Manager.
    let logins = logins.saved().unwrap_or_else(|e| {
        problem = Some(e);
        BTreeSet::new()
    });
    Ok(Reply::Loaded(Loaded {
        list: storage.ranked(now)?,
        shared: storage.logins()?,
        defaults: storage.defaults()?,
        logins,
        settings: storage.settings()?,
        stored,
        problem,
    }))
}

/// Loads the list at once, then handles commands until every sender is gone.
pub fn start(replied: impl Fn() + Send + 'static) -> (Sender<Command>, Receiver<Reply>) {
    let (sender, receiver) = channel();
    let (replies, answers) = channel();
    let _ = sender.send(Command::Load);
    std::thread::spawn(move || {
        let logins = WindowsStore::default();
        let mut storage = None;
        let reply = |reply| {
            // Fails only while the app is closing, when nobody needs the reply.
            let _ = replies.send(reply);
            replied();
        };
        while let Ok(command) = receiver.recv() {
            // Reopened on the next command if it failed, for example because the file was locked.
            if storage.is_none() {
                match database_path().and_then(|path| Storage::open(&path)) {
                    Ok(opened) => storage = Some(opened),
                    Err(e) => reply(Reply::Failed(e.into())),
                }
            }
            if let Some(storage) = &storage {
                reply(run(command, storage, &logins, now()).unwrap_or_else(Reply::Failed));
            }
        }
    });
    (sender, answers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::Path;

    /// Remembers only which ids have a login.
    #[derive(Default)]
    struct MockStore {
        ids: RefCell<BTreeSet<i64>>,
        broken: bool,
    }

    impl CredentialStore for MockStore {
        fn save(&self, id: i64, _: &Credential) -> Result<(), CredentialError> {
            self.ids.borrow_mut().insert(id);
            Ok(())
        }
        fn read(&self, id: i64) -> Result<Option<Credential>, CredentialError> {
            let login = || Credential {
                username: String::new(),
                password: Default::default(),
            };
            Ok(self.ids.borrow().contains(&id).then(login))
        }
        fn delete(&self, id: i64) -> Result<(), CredentialError> {
            if self.broken {
                return Err(CredentialError::TooLong);
            }
            self.ids.borrow_mut().remove(&id);
            Ok(())
        }
        fn saved(&self) -> Result<BTreeSet<i64>, CredentialError> {
            if self.broken {
                return Err(CredentialError::TooLong);
            }
            Ok(self.ids.borrow().clone())
        }
        fn delete_all(&self) -> Result<(), CredentialError> {
            self.ids.borrow_mut().clear();
            Ok(())
        }
    }

    /// Storage with two connections, 1 and 2, that both have a saved login.
    fn setup() -> (Storage, MockStore) {
        let storage = Storage::open(Path::new(":memory:")).unwrap();
        let logins = MockStore::default();
        for id in [1, 2] {
            assert_eq!(storage.save(connection(None, "srv")).unwrap(), id);
            logins.ids.borrow_mut().insert(id);
        }
        (storage, logins)
    }

    fn connection(id: Option<i64>, host: &str) -> Connection {
        Connection {
            id,
            name: "n".into(),
            host: host.into(),
            ..Default::default()
        }
    }

    #[test]
    fn deleting_a_connection_deletes_its_login() {
        let (storage, logins) = setup();
        run(Command::Delete(1), &storage, &logins, 0).unwrap();
        assert!(logins.read(1).unwrap().is_none());
        assert!(logins.read(2).unwrap().is_some());
        assert_eq!(storage.ranked(0).unwrap().len(), 1);
    }

    #[test]
    fn a_connection_stays_when_its_login_cannot_be_deleted() {
        let (storage, mut logins) = setup();
        logins.broken = true;
        assert!(run(Command::Delete(1), &storage, &logins, 0).is_err());
        assert_eq!(storage.ranked(0).unwrap().len(), 2);
    }

    #[test]
    fn connections_are_listed_when_credential_manager_fails() {
        let (storage, mut logins) = setup();
        logins.broken = true;
        let reply = run(Command::Load, &storage, &logins, 0).unwrap();
        assert!(matches!(reply, Reply::Loaded(l) if l.list.len() == 2 && l.problem.is_some()));
    }

    #[test]
    fn a_login_is_dropped_only_when_server_or_user_changes() {
        let (storage, logins) = setup();
        let renamed = Connection {
            name: "new name".into(),
            ..connection(Some(1), "srv")
        };
        run(Command::Save(renamed.into(), None), &storage, &logins, 0).unwrap();
        assert!(logins.read(1).unwrap().is_some());
        run(
            Command::Save(connection(Some(1), "other").into(), None),
            &storage,
            &logins,
            0,
        )
        .unwrap();
        assert!(logins.read(1).unwrap().is_none());
        assert!(logins.read(2).unwrap().is_some());
    }

    #[test]
    fn a_typed_login_is_saved_with_its_connection() {
        let (storage, logins) = setup();
        let login = || {
            Some(Credential {
                username: "ola".into(),
                password: Default::default(),
            })
        };
        // A new connection, and one that loses its old login because the server changed.
        for (id, stored) in [(None, 3), (Some(1), 1)] {
            let save = Command::Save(connection(id, "new").into(), login());
            let reply = run(save, &storage, &logins, 0).unwrap();
            assert!(matches!(reply, Reply::Loaded(l) if l.stored == Some(stored)));
            assert!(logins.read(stored).unwrap().is_some());
        }
    }

    #[test]
    fn a_shared_login_and_its_password_come_and_go_together() {
        let (storage, logins) = setup();
        let login = || Credential {
            username: "admin".into(),
            password: Default::default(),
        };
        let run = |command| match run(command, &storage, &logins, 0).unwrap() {
            Reply::Loaded(loaded) => loaded,
            Reply::Failed(e) => panic!("{e}"),
        };
        let id = run(Command::SaveLogin(None, login())).shared[0].id;
        assert!(logins.read(id).unwrap().is_some());
        // The connection stops using its own password, which then goes.
        let shared = Connection {
            login: Some(id),
            ..connection(Some(1), "srv")
        };
        run(Command::Save(shared.into(), None));
        assert_eq!(*logins.ids.borrow(), BTreeSet::from([id, 2]));
        let loaded = run(Command::DeleteLogin(id));
        assert!(loaded.shared.is_empty());
        assert_eq!(*logins.ids.borrow(), BTreeSet::from([2]));
    }

    #[test]
    fn a_log_gets_a_name_that_windows_allows() {
        assert_eq!(file_name(r"a\..\b:c*\n"), "a_.._b_c__n");
        assert_eq!(file_name(&"x".repeat(300)).len(), 100);
    }

    #[test]
    fn forgets_one_or_all_logins_and_keeps_connections() {
        let (storage, logins) = setup();
        run(Command::ForgetPassword(1), &storage, &logins, 0).unwrap();
        assert_eq!(*logins.ids.borrow(), BTreeSet::from([2]));
        run(Command::ForgetAll, &storage, &logins, 0).unwrap();
        assert!(logins.ids.borrow().is_empty());
        assert_eq!(storage.ranked(0).unwrap().len(), 2);
    }
}
