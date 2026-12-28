// NexDesk, KG Tech
use crate::model::{Connection, InvalidConnection, Kind, Serial, parse_tags};
use rusqlite::{Connection as Db, params};
use std::collections::HashMap;
use std::path::Path;
use thiserror::Error;

const SCHEMA_VERSION: i64 = 6;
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

/// Blocking SQLite storage. Use it from a worker thread. Holds no passwords.
pub struct Storage {
    db: Db,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        Self::prepare(Db::open(path)?)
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
            c.share_clipboard,
            match c.kind {
                Kind::Rdp => "rdp",
                Kind::Ssh => "ssh",
                Kind::Serial => "serial",
                Kind::Telnet => "telnet",
                Kind::Rlogin => "rlogin",
                Kind::Raw => "raw",
            },
            c.key_file,
            serial_text(c.serial)
        ];
        let Some(id) = c.id else {
            self.db.execute(
                "INSERT INTO connection VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
                values,
            )?;
            return Ok(self.db.last_insert_rowid());
        };
        let changed = self.db.execute(
            "UPDATE connection SET name=?2, host=?3, port=?4, username=?5, domain=?6, grp=?7,
             tags=?8, favourite=?9, width=?10, height=?11, fullscreen=?12, require_nla=?13,
             share_drives=?14, share_clipboard=?15, kind=?16, key_file=?17, serial=?18 WHERE id=?1",
            values,
        )?;
        if changed == 0 {
            Err(StorageError::Missing)
        } else {
            Ok(id)
        }
    }

    /// Deletes a connection together with its usage history.
    pub fn delete(&self, id: i64) -> Result<(), StorageError> {
        self.db
            .execute("DELETE FROM connection WHERE id=?1", [id])?;
        Ok(())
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
             fullscreen, require_nla, share_drives, share_clipboard, kind, key_file, serial,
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
                    kind: match r.get_ref(15)?.as_str()? {
                        "ssh" => Kind::Ssh,
                        "serial" => Kind::Serial,
                        "telnet" => Kind::Telnet,
                        "rlogin" => Kind::Rlogin,
                        "raw" => Kind::Raw,
                        _ => Kind::Rdp,
                    },
                    key_file: r.get(16)?,
                    serial: parse_serial(r.get_ref(17)?.as_str()?),
                    last_used: r.get(18)?,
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

fn serial_text(s: Serial) -> String {
    let (data, parity, stop) = (s.data_bits, s.parity, s.stop_bits);
    format!("{} {data} {parity} {stop} {}", s.speed, s.flow)
}

/// Empty for connections from before NexDesk had serial ports.
fn parse_serial(text: &str) -> Serial {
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
            share_clipboard: false,
            key_file: "~/.ssh/id".into(),
            serial: Serial {
                speed: 115_200,
                data_bits: 7,
                parity: 2,
                stop_bits: 1,
                flow: 3,
            },
            last_used: None,
        };
        c.id = Some(s.save(c.clone()).unwrap());
        assert_eq!(s.ranked(NOW).unwrap(), [c.clone()]);
        c.host = "10.0.0.6".into();
        c.resolution = None;
        for kind in [
            Kind::Rdp,
            Kind::Telnet,
            Kind::Rlogin,
            Kind::Raw,
            Kind::Serial,
        ] {
            c.kind = kind;
            if kind == Kind::Serial {
                (c.host, c.port) = ("COM3".into(), 0);
            }
            s.save(c.clone()).unwrap();
            assert_eq!(s.ranked(NOW).unwrap(), [c.clone()]);
        }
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
             INSERT INTO usage VALUES (7, 1799999999);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        let s = Storage::prepare(db).unwrap();
        let old = &s.ranked(NOW).unwrap()[0];
        assert_eq!(
            (old.id, old.name.as_str(), old.last_used),
            (Some(7), "old", Some(1_799_999_999))
        );
        assert!(old.kind == Kind::Rdp && old.key_file.is_empty());
        assert_eq!(old.serial, Serial::default());
        assert!(old.require_nla && !old.fullscreen && !old.share_drives && old.share_clipboard);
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
