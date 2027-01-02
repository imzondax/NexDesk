// NexDesk, ZNDX Software
use crate::model::{
    Connection, Defaults, Environment, InvalidConnection, Kind, Login, Serial, SignIn, parse_tags,
};
use crate::transfer::Imported;
use rusqlite::{Connection as Db, params};
use std::collections::HashMap;
use std::path::Path;
use thiserror::Error;

const SCHEMA_VERSION: i64 = 9;
const DAY: i64 = 86_400;
/// A use counts half as much after this many days.
const HALF_LIFE_DAYS: f64 = 14.0;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("could not create the data folder: {0}")]
    Folder(#[from] std::io::Error),
    #[error("the database was written by a newer NexDesk (version {0})")]
    TooNew(i64),
    #[error("the connection no longer exists")]
    Missing,
    #[error(transparent)]
    Invalid(#[from] InvalidConnection),
}

/// An older NexDesk cannot open the database once it is upgraded, so a copy stays for it.
fn keep_copy(db: &Db, path: &Path) -> Result<(), StorageError> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !(1..SCHEMA_VERSION).contains(&version) {
        return Ok(());
    }
    let copy = path.with_file_name(format!("{COPY}{version}.db"));
    // One is there already when the last upgrade did not finish, or the user went back.
    match std::fs::remove_file(&copy) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    db.execute("VACUUM INTO ?1", [copy.to_string_lossy()])?;
    Ok(())
}

const COPY: &str = "nexdesk-before-v";

/// Whether a file in the data folder is a copy from before an upgrade.
pub fn is_copy(name: &str) -> bool {
    name.starts_with(COPY)
}

/// Blocking SQLite storage. Use it from a worker thread. Holds no passwords.
pub struct Storage {
    db: Db,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let db = Db::open(path)?;
        keep_copy(&db, path)?;
        Self::prepare(db)
    }

    fn prepare(mut db: Db) -> Result<Self, StorageError> {
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction()?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StorageError::TooNew(version));
        }
        if version == 0 {
            // AUTOINCREMENT: an id must never return, or it would pick up an old password.
            tx.execute_batch(
                "CREATE TABLE connection (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    host TEXT NOT NULL,
                    port INTEGER NOT NULL,
                    username TEXT NOT NULL,
                    domain TEXT NOT NULL,
                    grp TEXT NOT NULL,
                    tags TEXT NOT NULL,
                    favourite INTEGER NOT NULL,
                    width INTEGER,
                    height INTEGER
                );
                CREATE TABLE usage (
                    connection_id INTEGER NOT NULL REFERENCES connection(id) ON DELETE CASCADE,
                    used_at INTEGER NOT NULL
                );
                CREATE INDEX usage_by_connection ON usage(connection_id);",
            )?;
        }
        if version < 2 {
            tx.execute_batch(
                "ALTER TABLE connection ADD COLUMN fullscreen INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE connection ADD COLUMN require_nla INTEGER NOT NULL DEFAULT 1;
                CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )?;
        }
        if version < 3 {
            tx.execute_batch(
                "ALTER TABLE connection ADD COLUMN share_drives INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if version < 4 {
            // On, because the clipboard was always shared before this setting existed.
            tx.execute_batch(
                "ALTER TABLE connection ADD COLUMN share_clipboard INTEGER NOT NULL DEFAULT 1;",
            )?;
        }
        if version < 5 {
            tx.execute_batch(
                "ALTER TABLE connection ADD COLUMN kind TEXT NOT NULL DEFAULT 'rdp';
                ALTER TABLE connection ADD COLUMN key_file TEXT NOT NULL DEFAULT '';",
            )?;
        }
        if version < 6 {
            tx.execute_batch("ALTER TABLE connection ADD COLUMN serial TEXT NOT NULL DEFAULT '';")?;
        }
        if version < 7 {
            // Connections with the old standard choices follow their group from now on.
            tx.execute_batch(
                "CREATE TABLE login (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL);
                CREATE TABLE defaults (
                    grp TEXT PRIMARY KEY,
                    login INTEGER,
                    gateway TEXT NOT NULL,
                    jump_host TEXT NOT NULL,
                    share_clipboard INTEGER NOT NULL
                );
                ALTER TABLE connection ADD COLUMN clipboard INTEGER;
                ALTER TABLE connection ADD COLUMN login INTEGER;
                ALTER TABLE connection ADD COLUMN gateway TEXT;
                UPDATE connection SET clipboard = 0 WHERE share_clipboard = 0;
                UPDATE connection SET login = 0 WHERE username <> '' OR key_file <> '';
                ALTER TABLE connection DROP COLUMN share_clipboard;",
            )?;
        }
        if version < 8 {
            tx.execute_batch("ALTER TABLE connection ADD COLUMN mac TEXT NOT NULL DEFAULT '';")?;
        }
        if version < 9 {
            tx.execute_batch(
                "ALTER TABLE connection ADD COLUMN admin INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE connection ADD COLUMN sign_in TEXT;
                ALTER TABLE connection ADD COLUMN share_printers INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE connection ADD COLUMN share_smart_cards INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE connection ADD COLUMN sound INTEGER NOT NULL DEFAULT 1;
                ALTER TABLE connection ADD COLUMN environment TEXT;
                ALTER TABLE connection ADD COLUMN notes TEXT NOT NULL DEFAULT '';
                ALTER TABLE defaults ADD COLUMN sign_in TEXT NOT NULL DEFAULT 'password';
                ALTER TABLE defaults ADD COLUMN environment TEXT NOT NULL DEFAULT 'none';
                ALTER TABLE defaults ADD COLUMN notes TEXT NOT NULL DEFAULT '';",
            )?;
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(Self { db })
    }

    /// Inserts or updates a connection and returns its id.
    pub fn save(&self, connection: Connection) -> Result<i64, StorageError> {
        let c = connection.validated()?;
        let (width, height) = c.resolution.unzip();
        let tags = c.tags.join(",");
        let values = params![
            c.id,
            c.name,
            c.host,
            c.port,
            c.username,
            c.domain,
            c.group,
            tags,
            c.favourite,
            width,
            height,
            c.fullscreen,
            c.require_nla,
            c.share_drives,
            c.kind.name(),
            c.key_file,
            serial_text(c.serial),
            c.share_clipboard,
            c.login,
            c.gateway,
            c.mac,
            c.admin,
            c.sign_in.map(SignIn::name),
            c.share_printers,
            c.share_smart_cards,
            c.sound,
            c.environment.map(Environment::name),
            c.notes
        ];
        let Some(id) = c.id else {
            self.db.execute(
                "INSERT INTO connection VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)",
                values,
            )?;
            return Ok(self.db.last_insert_rowid());
        };
        let changed = self.db.execute(
            "UPDATE connection SET name=?2, host=?3, port=?4, username=?5, domain=?6, grp=?7,
             tags=?8, favourite=?9, width=?10, height=?11, fullscreen=?12, require_nla=?13,
             share_drives=?14, kind=?15, key_file=?16, serial=?17, clipboard=?18, login=?19,
             gateway=?20, mac=?21, admin=?22, sign_in=?23, share_printers=?24, share_smart_cards=?25,
             sound=?26, environment=?27, notes=?28 WHERE id=?1",
            values,
        )?;
        if changed == 0 {
            Err(StorageError::Missing)
        } else {
            Ok(id)
        }
    }

    /// Remembers the network card of a server, unless there already is one or the server has changed.
    pub fn learn_mac(&self, id: i64, host: &str, mac: &str) -> Result<(), StorageError> {
        self.db.execute(
            "UPDATE connection SET mac=?3 WHERE id=?1 AND host=?2 AND mac=''",
            params![id, host, mac],
        )?;
        Ok(())
    }

    /// Deletes a connection together with its usage history.
    pub fn delete(&self, id: i64) -> Result<(), StorageError> {
        self.db
            .execute("DELETE FROM connection WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn logins(&self) -> Result<Vec<Login>, StorageError> {
        let mut query = self
            .db
            .prepare("SELECT -id, username FROM login ORDER BY username COLLATE NOCASE, id")?;
        let logins = query.query_map([], |r| {
            Ok(Login {
                id: r.get(0)?,
                username: r.get(1)?,
            })
        })?;
        Ok(logins.collect::<Result<_, _>>()?)
    }

    /// Changes a shared login, or adds one unless there already is one with that user name.
    /// Returns its id.
    pub fn save_login(&self, id: Option<i64>, username: &str) -> Result<i64, StorageError> {
        let username = username.trim();
        if username.is_empty() {
            return Err(InvalidConnection::Username.into());
        }
        if let Some(id) = id {
            let values = params![-id, username];
            let query = "UPDATE login SET username=?2 WHERE id=?1";
            return match self.db.execute(query, values)? {
                0 => Err(StorageError::Missing),
                _ => Ok(id),
            };
        }
        let same = |l: &Login| l.username.to_lowercase() == username.to_lowercase();
        if let Some(login) = self.logins()?.into_iter().find(same) {
            return Ok(login.id);
        }
        self.db
            .execute("INSERT INTO login (username) VALUES (?1)", [username])?;
        Ok(-self.db.last_insert_rowid())
    }

    /// Deletes a shared login. Its connections get a login of their own, and not that of the group.
    pub fn delete_login(&self, id: i64) -> Result<(), StorageError> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE connection SET login=0 WHERE login=?1", [id])?;
        tx.execute("UPDATE defaults SET login=NULL WHERE login=?1", [id])?;
        tx.execute("DELETE FROM login WHERE id=?1", [-id])?;
        Ok(tx.commit()?)
    }

    pub fn defaults(&self) -> Result<Vec<Defaults>, StorageError> {
        let mut query = self.db.prepare(
            "SELECT grp, login, gateway, jump_host, share_clipboard, sign_in, environment, notes
             FROM defaults",
        )?;
        let defaults = query.query_map([], |r| {
            Ok(Defaults {
                group: r.get(0)?,
                login: r.get(1)?,
                gateway: r.get(2)?,
                jump_host: r.get(3)?,
                share_clipboard: r.get(4)?,
                sign_in: SignIn::from_name(r.get_ref(5)?.as_str()?).unwrap_or_default(),
                environment: Environment::from_name(r.get_ref(6)?.as_str()?).unwrap_or_default(),
                notes: r.get(7)?,
            })
        })?;
        Ok(defaults.collect::<Result<_, _>>()?)
    }

    /// Saves what a group uses. Nothing is kept for a group without any choices.
    pub fn save_defaults(&self, defaults: Defaults) -> Result<(), StorageError> {
        let d = defaults.validated()?;
        let empty = Defaults {
            group: d.group.clone(),
            ..Default::default()
        };
        if d == empty {
            self.db
                .execute("DELETE FROM defaults WHERE grp=?1", [d.group])?;
        } else {
            self.db.execute(
                "INSERT OR REPLACE INTO defaults VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    d.group,
                    d.login,
                    d.gateway,
                    d.jump_host,
                    d.share_clipboard,
                    d.sign_in.name(),
                    d.environment.name(),
                    d.notes
                ],
            )?;
        }
        Ok(())
    }

    /// Adds everything from a file, or nothing at all. Logins and groups that exist stay as they are.
    pub fn import(&self, file: Imported) -> Result<(), StorageError> {
        let tx = self.db.unchecked_transaction()?;
        let mut ids = HashMap::new();
        for login in file.logins {
            ids.insert(login.id, self.save_login(None, &login.username)?);
        }
        let shared = |login: Option<i64>| login.map(|id| ids.get(&id).copied().unwrap_or(0));
        let known = self.defaults()?;
        for d in file.defaults {
            if !known.iter().any(|k| k.group == d.group) {
                let login = shared(d.login);
                self.save_defaults(Defaults { login, ..d })?;
            }
        }
        for c in file.connections {
            let login = shared(c.login);
            self.save(Connection {
                id: None,
                login,
                ..c
            })?;
        }
        Ok(tx.commit()?)
    }

    /// Records a connect at `now` (Unix seconds).
    pub fn record_use(&self, id: i64, now: i64) -> Result<(), StorageError> {
        self.db
            .execute("INSERT INTO usage VALUES (?1,?2)", [id, now])?;
        Ok(())
    }

    pub fn settings(&self) -> Result<HashMap<String, String>, StorageError> {
        let mut query = self.db.prepare("SELECT key, value FROM setting")?;
        let settings = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(settings.collect::<Result<_, _>>()?)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), StorageError> {
        self.db.execute(
            "INSERT OR REPLACE INTO setting VALUES (?1, ?2)",
            [key, value],
        )?;
        Ok(())
    }

    /// All connections: favourites first, then by how often and how recently they were used.
    pub fn ranked(&self, now: i64) -> Result<Vec<Connection>, StorageError> {
        let mut scores: HashMap<i64, f64> = HashMap::new();
        let mut query = self
            .db
            .prepare("SELECT connection_id, used_at FROM usage WHERE used_at > ?1")?;
        // Older uses have faded to almost nothing.
        let mut rows = query.query([now - 180 * DAY])?;
        while let Some(row) = rows.next()? {
            let age_days = (now - row.get::<_, i64>(1)?).max(0) as f64 / DAY as f64;
            *scores.entry(row.get(0)?).or_default() += 0.5f64.powf(age_days / HALF_LIFE_DAYS);
        }

        let mut query = self.db.prepare(
            "SELECT id, name, host, port, username, domain, grp, tags, favourite, width, height,
             fullscreen, require_nla, share_drives, clipboard, kind, key_file, serial, login, gateway, mac,
             admin, sign_in, share_printers, share_smart_cards, sound, environment, notes,
             (SELECT max(used_at) FROM usage WHERE connection_id = id) FROM connection",
        )?;
        let mut all = query
            .query_map([], |r| {
                Ok(Connection {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    host: r.get(2)?,
                    port: r.get(3)?,
                    username: r.get(4)?,
                    domain: r.get(5)?,
                    group: r.get(6)?,
                    tags: parse_tags(&r.get::<_, String>(7)?),
                    favourite: r.get(8)?,
                    resolution: r.get::<_, Option<u16>>(9)?.zip(r.get(10)?),
                    fullscreen: r.get(11)?,
                    require_nla: r.get(12)?,
                    share_drives: r.get(13)?,
                    share_clipboard: r.get(14)?,
                    kind: Kind::from_name(r.get_ref(15)?.as_str()?).unwrap_or_default(),
                    key_file: r.get(16)?,
                    serial: parse_serial(r.get_ref(17)?.as_str()?),
                    login: r.get(18)?,
                    gateway: r.get(19)?,
                    mac: r.get(20)?,
                    admin: r.get(21)?,
                    sign_in: (r.get_ref(22)?.as_str_or_null()?).and_then(SignIn::from_name),
                    share_printers: r.get(23)?,
                    share_smart_cards: r.get(24)?,
                    sound: r.get(25)?,
                    environment: (r.get_ref(26)?.as_str_or_null()?)
                        .and_then(Environment::from_name),
                    notes: r.get(27)?,
                    last_used: r.get(28)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let score = |c: &Connection| c.id.and_then(|id| scores.get(&id)).copied().unwrap_or(0.0);
        all.sort_by(|a, b| {
            (b.favourite.cmp(&a.favourite))
                .then_with(|| score(b).total_cmp(&score(a)))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(all)
    }
}

pub(crate) fn serial_text(s: Serial) -> String {
    let (data, parity, stop) = (s.data_bits, s.parity, s.stop_bits);
    format!("{} {data} {parity} {stop} {}", s.speed, s.flow)
}

/// Empty for connections from before NexDesk had serial ports.
pub(crate) fn parse_serial(text: &str) -> Serial {
    let parse = || {
        let mut parts = text.split(' ');
        let speed = parts.next()?.parse().ok()?;
        let mut next = || parts.next()?.parse().ok();
        Some(Serial {
            speed,
            data_bits: next()?,
            parity: next()?,
            stop_bits: next()?,
            flow: next()?,
        })
    };
    parse().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn storage() -> Storage {
        Storage::prepare(Db::open_in_memory().unwrap()).unwrap()
    }

    fn named(name: &str) -> Connection {
        Connection {
            name: name.into(),
            host: "srv".into(),
            ..Default::default()
        }
    }

    fn names(s: &Storage) -> Vec<String> {
        s.ranked(NOW).unwrap().into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn saves_every_field_and_updates_in_place() {
        let s = storage();
        let mut c = Connection {
            id: None,
            kind: Kind::Ssh,
            name: "Blåbær".into(),
            host: "10.0.0.5".into(),
            port: 3390,
            username: "ola".into(),
            domain: "KG".into(),
            group: "Drift".into(),
            tags: vec!["prod".into(), "sql".into()],
            favourite: true,
            resolution: Some((1920, 1080)),
            fullscreen: true,
            require_nla: false,
            share_drives: true,
            share_clipboard: Some(false),
            login: Some(0),
            gateway: Some("ola@jump:2222".into()),
            key_file: "~/.ssh/id".into(),
            serial: Serial {
                speed: 115_200,
                data_bits: 7,
                parity: 2,
                stop_bits: 1,
                flow: 3,
            },
            mac: "00:1B:21:3C:4D:5E".into(),
            admin: true,
            sign_in: None,
            share_printers: true,
            share_smart_cards: true,
            sound: true,
            environment: Some(Environment::Production),
            notes: "first\nsecond".into(),
            last_used: None,
        };
        c.id = Some(s.save(c.clone()).unwrap());
        assert_eq!(s.ranked(NOW).unwrap(), [c.clone()]);
        c.host = "10.0.0.6".into();
        c.resolution = None;
        c.kind = Kind::Rdp;
        c.sign_in = Some(SignIn::CredentialGuard);
        s.save(c.clone()).unwrap();
        assert_eq!(s.ranked(NOW).unwrap(), [c.clone()]);
        c.sign_in = None;
        for kind in [
            Kind::Rdp,
            Kind::Telnet,
            Kind::Rlogin,
            Kind::Raw,
            Kind::Serial,
        ] {
            c.kind = kind;
            if !kind.has_login() {
                (c.login, c.gateway) = (None, None);
            }
            if kind == Kind::Serial {
                (c.host, c.port) = ("COM3".into(), 0);
            }
            s.save(c.clone()).unwrap();
            assert_eq!(s.ranked(NOW).unwrap(), [c.clone()]);
        }
    }

    #[test]
    fn a_learned_network_card_never_replaces_one_that_is_there() {
        let s = storage();
        let id = s.save(named("a")).unwrap();
        let mac = || s.ranked(NOW).unwrap().remove(0).mac;
        s.learn_mac(id, "other", "00:00:00:00:00:02").unwrap();
        assert_eq!(mac(), "");
        s.learn_mac(id, "srv", "00:00:00:00:00:02").unwrap();
        s.learn_mac(id, "srv", "00:00:00:00:00:04").unwrap();
        assert_eq!(mac(), "00:00:00:00:00:02");
    }

    #[test]
    fn deleting_removes_history_and_never_reuses_the_id() {
        let s = storage();
        let id = s.save(named("a")).unwrap();
        s.record_use(id, NOW).unwrap();
        s.delete(id).unwrap();
        let left: i64 =
            s.db.query_row("SELECT count(*) FROM usage", [], |r| r.get(0))
                .unwrap();
        assert_eq!(left, 0);
        assert!(s.save(named("b")).unwrap() > id);
        let gone = Connection {
            id: Some(id),
            ..named("a")
        };
        assert!(matches!(s.save(gone), Err(StorageError::Missing)));
    }

    #[test]
    fn ranks_favourites_then_frequency_and_recency() {
        let s = storage();
        let use_at = |name: &str, days: &[i64]| {
            let id = s.save(named(name)).unwrap();
            days.iter()
                .for_each(|d| s.record_use(id, NOW - d * DAY).unwrap());
        };
        use_at("often long ago", &[90, 90, 90, 90, 90]);
        use_at("once today", &[0]);
        use_at("often lately", &[1, 2, 3]);
        use_at("never b", &[]);
        use_at("Never a", &[]);
        s.save(Connection {
            favourite: true,
            ..named("favourite")
        })
        .unwrap();
        assert_eq!(
            names(&s),
            [
                "favourite",
                "often lately",
                "once today",
                "often long ago",
                "Never a",
                "never b"
            ]
        );
    }

    #[test]
    fn upgrades_a_version_1_database_without_losing_anything() {
        let db = Db::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE connection (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
                host TEXT NOT NULL, port INTEGER NOT NULL, username TEXT NOT NULL, domain TEXT NOT NULL,
                grp TEXT NOT NULL, tags TEXT NOT NULL, favourite INTEGER NOT NULL, width INTEGER, height INTEGER);
             CREATE TABLE usage (connection_id INTEGER NOT NULL REFERENCES connection(id) ON DELETE CASCADE,
                used_at INTEGER NOT NULL);
             INSERT INTO connection VALUES (7,'old','srv',3389,'','','','',1,NULL,NULL);
             INSERT INTO connection VALUES (8,'named','srv',3389,'ola','','','',0,NULL,NULL);
             INSERT INTO usage VALUES (7, 1799999999);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        let s = Storage::prepare(db).unwrap();
        let all = s.ranked(NOW).unwrap();
        let old = &all[0];
        assert_eq!(
            (old.id, old.name.as_str(), old.last_used),
            (Some(7), "old", Some(1_799_999_999))
        );
        assert!(old.kind == Kind::Rdp && old.key_file.is_empty());
        assert_eq!(old.serial, Serial::default());
        assert!(old.require_nla && !old.fullscreen && !old.share_drives);
        assert!(old.sound && !old.share_printers && old.sign_in.is_none());
        assert_eq!((old.share_clipboard, old.login), (None, None));
        assert_eq!((all[1].login, &all[1].gateway), (Some(0), &None));
    }

    #[test]
    fn an_upgrade_leaves_a_copy_that_the_old_version_can_open() {
        let folder = std::env::temp_dir().join(format!("nexdesk-copy-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("nexdesk.db");
        let id = Storage::open(&path).unwrap().save(named("a")).unwrap();
        let old = Db::open(&path).unwrap();
        old.execute_batch(
            "ALTER TABLE connection DROP COLUMN admin; ALTER TABLE connection DROP COLUMN sign_in;
             ALTER TABLE connection DROP COLUMN share_printers;
             ALTER TABLE connection DROP COLUMN share_smart_cards;
             ALTER TABLE connection DROP COLUMN sound;
             ALTER TABLE connection DROP COLUMN environment;
             ALTER TABLE connection DROP COLUMN notes; ALTER TABLE defaults DROP COLUMN sign_in;
             ALTER TABLE defaults DROP COLUMN environment; ALTER TABLE defaults DROP COLUMN notes;
             PRAGMA user_version = 8;",
        )
        .unwrap();
        drop(old);
        // The second time as if the user went back and upgraded again.
        for _ in 0..2 {
            assert_eq!(
                Storage::open(&path).unwrap().ranked(NOW).unwrap()[0].id,
                Some(id)
            );
            let copy = folder.join("nexdesk-before-v8.db");
            assert!(is_copy("nexdesk-before-v8.db") && !is_copy("nexdesk.db"));
            let db = Db::open(&copy).unwrap();
            let found: (i64, i64) = db
                .query_row(
                    "SELECT user_version, (SELECT count(*) FROM connection) FROM pragma_user_version",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(found, (8, 1));
            drop(db);
            std::fs::copy(&copy, &path).unwrap();
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_shared_login_keeps_its_id_and_leaves_nothing_behind() {
        let s = storage();
        let id = s.save_login(None, r"KG\ola").unwrap();
        assert!(id < 0);
        assert_eq!(s.save_login(None, r"kg\OLA").unwrap(), id);
        assert_eq!(s.save_login(Some(id), "kari").unwrap(), id);
        assert!(s.save_login(None, " ").is_err());
        let defaults = Defaults {
            group: "Prod".into(),
            login: Some(id),
            gateway: "gw".into(),
            sign_in: SignIn::RestrictedAdmin,
            environment: Environment::Test,
            notes: "a\nb".into(),
            ..Default::default()
        };
        s.save_defaults(defaults.clone()).unwrap();
        s.save(Connection {
            login: Some(id),
            ..named("a")
        })
        .unwrap();
        assert_eq!(s.defaults().unwrap(), [defaults]);
        s.delete_login(id).unwrap();
        assert_eq!(s.ranked(NOW).unwrap()[0].login, Some(0));
        assert_eq!(s.defaults().unwrap()[0].login, None);
        assert!(s.save_login(None, "new").unwrap() < id);
        let empty = Defaults {
            group: "Prod".into(),
            ..Default::default()
        };
        s.save_defaults(empty).unwrap();
        assert!(s.defaults().unwrap().is_empty());
    }

    #[test]
    fn keeps_the_latest_value_of_a_setting() {
        let s = storage();
        s.set("theme", "dark").unwrap();
        s.set("theme", "light").unwrap();
        assert_eq!(
            s.settings().unwrap(),
            HashMap::from([("theme".into(), "light".into())])
        );
    }

    #[test]
    fn refuses_a_database_from_a_newer_version() {
        let db = Db::open_in_memory().unwrap();
        db.pragma_update(None, "user_version", 99).unwrap();
        assert!(matches!(
            Storage::prepare(db),
            Err(StorageError::TooNew(99))
        ));
    }
}
