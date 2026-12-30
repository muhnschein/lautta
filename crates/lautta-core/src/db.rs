// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::{Error, ErrorKind, Result};
use crate::num::Num as _;
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const MIGRATIONS: &[&str] = &[
    r"
    CREATE TABLE favourites (
        id INTEGER PRIMARY KEY,
        uri TEXT NOT NULL UNIQUE,
        label TEXT NOT NULL,
        colour TEXT,
        position INTEGER NOT NULL
    );
    CREATE TABLE recents (
        id INTEGER PRIMARY KEY,
        uri TEXT NOT NULL,
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        location_id TEXT NOT NULL,
        at_ms INTEGER NOT NULL,
        UNIQUE(uri, kind)
    );
    CREATE INDEX recents_at ON recents(at_ms DESC);
    CREATE TABLE transfers (
        id INTEGER PRIMARY KEY,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        state TEXT NOT NULL,
        dest_location TEXT NOT NULL,
        dest_uri TEXT NOT NULL,
        position INTEGER NOT NULL,
        created_ms INTEGER NOT NULL,
        finished_ms INTEGER,
        bytes_total INTEGER NOT NULL DEFAULT 0,
        bytes_done INTEGER NOT NULL DEFAULT 0,
        items_total INTEGER NOT NULL DEFAULT 0,
        items_done INTEGER NOT NULL DEFAULT 0,
        items_failed INTEGER NOT NULL DEFAULT 0,
        waiting_reason TEXT,
        options TEXT NOT NULL DEFAULT '{}',
        error TEXT
    );
    CREATE TABLE transfer_items (
        id INTEGER PRIMARY KEY,
        transfer_id INTEGER NOT NULL REFERENCES transfers(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL,
        src_uri TEXT NOT NULL,
        dst_uri TEXT NOT NULL,
        kind TEXT NOT NULL,
        size INTEGER,
        state TEXT NOT NULL,
        committed INTEGER NOT NULL DEFAULT 0,
        temp_name BLOB,
        conflict TEXT,
        attempts INTEGER NOT NULL DEFAULT 0,
        error TEXT,
        UNIQUE(transfer_id, seq)
    );
    CREATE TABLE working_copies (
        id INTEGER PRIMARY KEY,
        remote_uri TEXT NOT NULL UNIQUE,
        local_path BLOB NOT NULL,
        local_size INTEGER NOT NULL,
        local_mtime_ms INTEGER NOT NULL,
        fetched_ms INTEGER NOT NULL
    );
    CREATE TABLE dircache (
        uri TEXT PRIMARY KEY,
        location_id TEXT NOT NULL,
        fetched_ms INTEGER NOT NULL,
        entries BLOB NOT NULL
    );
    CREATE INDEX dircache_loc ON dircache(location_id);
    CREATE TABLE trash_items (
        id INTEGER PRIMARY KEY,
        original_uri TEXT NOT NULL,
        trashed_at INTEGER NOT NULL,
        stored_name TEXT NOT NULL UNIQUE,
        is_dir INTEGER NOT NULL DEFAULT 0,
        size INTEGER
    );
    CREATE TABLE location_prefs (
        location_id TEXT PRIMARY KEY,
        display_name TEXT,
        start_folder TEXT,
        no_listing_cache INTEGER NOT NULL DEFAULT 0,
        no_thumb_cache INTEGER NOT NULL DEFAULT 0,
        bulk_lanes INTEGER
    );
    CREATE TABLE recent_searches (
        id INTEGER PRIMARY KEY,
        location_id TEXT NOT NULL,
        query TEXT NOT NULL,
        at_ms INTEGER NOT NULL,
        UNIQUE(location_id, query)
    );
    CREATE TABLE adhoc_servers (
        location_id TEXT PRIMARY KEY,
        url TEXT NOT NULL,
        name TEXT NOT NULL,
        last_used_ms INTEGER NOT NULL
    );
    ",
    r"
    CREATE TABLE reading_positions (
        uri TEXT PRIMARY KEY,
        location_id TEXT NOT NULL,
        page INTEGER NOT NULL,
        at_ms INTEGER NOT NULL
    );
    ",
    r"
    CREATE TABLE browse_layout (
        section TEXT NOT NULL,
        item TEXT NOT NULL,
        hidden INTEGER NOT NULL DEFAULT 0,
        position INTEGER,
        PRIMARY KEY (section, item)
    );
    ",
    r"
    ALTER TABLE trash_items ADD COLUMN bin BLOB;
    ",
    r"
    ALTER TABLE favourites ADD COLUMN is_dir INTEGER NOT NULL DEFAULT 1;
    ",
    r"
    ALTER TABLE favourites ADD COLUMN icon TEXT;
    ",
    r"
    CREATE TABLE trash_drain (due INTEGER NOT NULL);
    INSERT INTO trash_drain VALUES (1);
    ",
    r"
    DROP TABLE adhoc_servers;
    DELETE FROM favourites WHERE uri LIKE 'lautta://nv-adhoc:%';
    DELETE FROM recents WHERE location_id LIKE 'nv-adhoc:%';
    DELETE FROM location_prefs WHERE location_id LIKE 'nv-adhoc:%';
    DELETE FROM browse_layout WHERE item LIKE 'nv-adhoc:%';
    DELETE FROM dircache WHERE location_id LIKE 'nv-adhoc:%';
    DELETE FROM recent_searches WHERE location_id LIKE 'nv-adhoc:%';
    DELETE FROM reading_positions WHERE location_id LIKE 'nv-adhoc:%';
    ",
    r"
    INSERT OR REPLACE INTO browse_layout(section, item, hidden)
        SELECT 'recents', 'section', 1 FROM browse_layout
        WHERE section = 'device' AND item = 'recents' AND hidden = 1;
    DELETE FROM browse_layout WHERE section = 'device' AND item = 'recents';
    ",
    r"
    ALTER TABLE browse_layout RENAME TO home_layout;
    ",
    r"
    ALTER TABLE location_prefs ADD COLUMN index_names INTEGER NOT NULL DEFAULT 0;
    ",
    r"
    ALTER TABLE transfers ADD COLUMN cancel_pending INTEGER NOT NULL DEFAULT 0;
    ",
    r"
    ALTER TABLE transfers ADD COLUMN items_skipped INTEGER NOT NULL DEFAULT 0;
    UPDATE transfers SET items_skipped = (
        SELECT COUNT(*) FROM transfer_items
        WHERE transfer_items.transfer_id = transfers.id AND transfer_items.state = 'skipped'
    );
    ",
    "CREATE TABLE archive_parts (uri TEXT PRIMARY KEY, address TEXT);",
];

#[allow(clippy::cast_possible_truncation)]
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

crate::opaque_debug!(Db);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        restrict_mode(path);
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        match self.conn.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn version(&self) -> Result<u32> {
        let v: u32 = self
            .lock()
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        Ok(v)
    }
}

fn migrate(conn: &Connection) -> Result<()> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("database schema {current} is newer than this app ({SCHEMA_VERSION})"),
        ));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let version = i.to_u32().saturating_add(1);
        conn.execute_batch(&format!(
            "BEGIN;\n{sql}\nPRAGMA user_version = {version};\nCOMMIT;"
        ))?;
    }
    Ok(())
}

fn restrict_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn fresh_database_has_current_schema() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let n: i64 = db
            .lock()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN \
                 ('favourites','recents','transfers','transfer_items','working_copies',\
                 'dircache','trash_items','reading_positions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 8);
    }

    #[test]
    fn reopen_is_idempotent_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/lautta.db");
        drop(Db::open(&path).unwrap());
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn favourites_from_before_files_stay_folders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v4.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..4] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 4).unwrap();
            c.execute(
                "INSERT INTO favourites(uri, label, colour, position) \
                 VALUES ('lautta://user-documents/Uni', 'Uni', NULL, 0)",
                [],
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let favourites = crate::org::favourites::Favourites::new(db);
        let list = favourites.list().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].is_dir, "rows from before are folders");
        let file = crate::uri::Uri::parse("lautta://user-documents/Uni/a.pdf").unwrap();
        assert!(!favourites.add(&file, "A", None, false).unwrap().is_dir);
    }

    #[test]
    #[allow(clippy::significant_drop_tightening)]
    fn ad_hoc_servers_and_their_data_go_accounts_stay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v7.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..7] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 7).unwrap();
            let mut rows =
                String::from("INSERT INTO adhoc_servers VALUES ('nv-adhoc:a-1', 'sftp://h/', 'h', 1);");
            for (n, loc) in ["nv-adhoc:a-1", "nv-account:1"].iter().enumerate() {
                write!(
                    rows,
                    "INSERT INTO favourites(uri, label, position) VALUES ('lautta://{loc}/x', 'x', {n}); \
                     INSERT INTO recents(uri, name, kind, location_id, at_ms) \
                       VALUES ('lautta://{loc}/x', 'x', 'opened', '{loc}', 1); \
                     INSERT INTO location_prefs(location_id) VALUES ('{loc}'); \
                     INSERT INTO browse_layout(section, item) VALUES ('servers', '{loc}'); \
                     INSERT INTO dircache VALUES ('lautta://{loc}/', '{loc}', 1, x'00'); \
                     INSERT INTO recent_searches(location_id, query, at_ms) VALUES ('{loc}', 'q', 1); \
                     INSERT INTO reading_positions VALUES ('lautta://{loc}/x', '{loc}', 1, 1);"
                )
                .ok();
            }
            c.execute_batch(&rows).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let conn = db.lock();
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'adhoc_servers'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
        for (table, column) in [
            ("favourites", "uri"),
            ("recents", "location_id"),
            ("location_prefs", "location_id"),
            ("home_layout", "item"),
            ("dircache", "location_id"),
            ("recent_searches", "location_id"),
            ("reading_positions", "location_id"),
        ] {
            let mut stmt = conn.prepare(&format!("SELECT {column} FROM {table}")).unwrap();
            let left: Vec<String> = stmt
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(left.len(), 1, "{table}: {left:?}");
            assert!(left[0].contains("nv-account:1"), "{table}: {left:?}");
        }
    }

    #[test]
    fn favourites_from_before_icons_keep_their_default_icon() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v5.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..5] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 5).unwrap();
            c.execute_batch(
                "INSERT INTO favourites(uri, label, colour, position, is_dir) \
                 VALUES ('lautta://user-documents/Uni', 'Uni', '#e7a33c', 0, 1); \
                 INSERT INTO favourites(uri, label, colour, position, is_dir) \
                 VALUES ('lautta://user-documents/a.pdf', 'A', NULL, 1, 0);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let favourites = crate::org::favourites::Favourites::new(db.clone());
        let list = favourites.list().unwrap();
        assert_eq!(
            list.iter()
                .map(|f| (f.label.as_str(), f.colour.as_deref(), f.icon.as_deref()))
                .collect::<Vec<_>>(),
            [("Uni", Some("#e7a33c"), None), ("A", None, None)],
            "rows from before keep label and colour and have no icon chosen"
        );
        assert_eq!(list[0].icon_source(), "image://theme/icon-m-favorite");
        assert_eq!(list[1].icon_source(), "file-pdf");
        let uni = crate::uri::Uri::parse("lautta://user-documents/Uni").unwrap();
        let saved = favourites
            .save(&uni, "Uni", Some("#e7a33c"), Some("home"), true)
            .unwrap();
        assert_eq!(saved.icon.as_deref(), Some("home"));
        drop(favourites);
        drop(db);
        let reopened = crate::org::favourites::Favourites::new(Db::open(&path).unwrap());
        let again = reopened.get_by_uri(&uni).unwrap().unwrap();
        assert_eq!(again.icon.as_deref(), Some("home"), "the icon is stored");
    }

    #[allow(clippy::significant_drop_tightening)]
    fn layout_after_schema_8(rows: &str) -> Vec<(String, String, i64, Option<i64>)> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v8.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..8] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 8).unwrap();
            c.execute_batch(rows).unwrap();
        }
        let db = Db::open(&path).unwrap();
        let conn = db.lock();
        let mut stmt = conn
            .prepare("SELECT section, item, hidden, position FROM home_layout ORDER BY section, item")
            .unwrap();
        let mut rows = stmt.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            out.push((
                r.get(0).unwrap(),
                r.get(1).unwrap(),
                r.get(2).unwrap(),
                r.get(3).unwrap(),
            ));
        }
        out
    }

    #[test]
    fn a_hidden_recents_row_becomes_the_recents_section_switched_off() {
        let left = layout_after_schema_8(
            "INSERT INTO browse_layout VALUES ('device', 'recents', 1, 2); \
             INSERT INTO browse_layout VALUES ('device', 'deleted', 1, 3); \
             INSERT INTO browse_layout VALUES ('servers', 'section', 1, NULL);",
        );
        let row = |s: &str, i: &str, p: Option<i64>| (s.to_owned(), i.to_owned(), 1, p);
        assert_eq!(
            left,
            [
                row("device", "deleted", Some(3)),
                row("recents", "section", None),
                row("servers", "section", None),
            ]
        );
    }

    #[test]
    fn a_shown_recents_row_leaves_the_recents_section_on() {
        let left = layout_after_schema_8(
            "INSERT INTO browse_layout VALUES ('device', 'recents', 0, 1); \
             INSERT INTO browse_layout VALUES ('device', 'user-music', 0, 0);",
        );
        assert_eq!(left, [("device".to_owned(), "user-music".to_owned(), 0, Some(0))]);
    }

    #[test]
    fn the_layout_table_is_renamed_with_its_rows() {
        let left = layout_after_schema_8("INSERT INTO browse_layout VALUES ('device', 'user-music', 1, 4);");
        assert_eq!(left, [("device".to_owned(), "user-music".to_owned(), 1, Some(4))]);
        let db = Db::open_in_memory().unwrap();
        let old: i64 = db
            .lock()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'browse_layout'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old, 0, "no table under the old name");
    }

    fn index_of(column: &str) -> usize {
        MIGRATIONS.iter().position(|m| m.contains(column)).unwrap()
    }

    #[test]
    fn transfers_from_before_pending_cancels_have_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        let before = index_of("cancel_pending");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..before] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", before.to_u32()).unwrap();
            c.execute(
                "INSERT INTO transfers(kind,title,state,dest_location,dest_uri,position,created_ms) \
                 VALUES ('copy','t','running','l','lautta://l/',1,1)",
                [],
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let (title, pending): (String, i64) = db
            .lock()
            .query_row("SELECT title, cancel_pending FROM transfers", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((title.as_str(), pending), ("t", 0));
    }

    #[test]
    fn transfers_from_before_skip_counts_count_their_skipped_items() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        let before = index_of("items_skipped");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..before] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", before.to_u32()).unwrap();
            c.execute(
                "INSERT INTO transfers(kind,title,state,dest_location,dest_uri,position,created_ms,items_total) \
                 VALUES ('copy','t','completed','l','lautta://l/',1,1,3)",
                [],
            )
            .unwrap();
            for (seq, state) in ["skipped", "done", "skipped"].iter().enumerate() {
                c.execute(
                    "INSERT INTO transfer_items(transfer_id,seq,src_uri,dst_uri,kind,state) \
                     VALUES (1,?,'lautta://l/a','lautta://l/b','file',?)",
                    rusqlite::params![seq.to_i64(), state],
                )
                .unwrap();
            }
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let (total, skipped): (i64, i64) = db
            .lock()
            .query_row("SELECT items_total, items_skipped FROM transfers", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((total, skipped), (3, 2));
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        }
        let err = Db::open(&path).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn older_schemas_migrate_forward_and_keep_their_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..3] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 3).unwrap();
            c.execute(
                "INSERT INTO trash_items(original_uri, trashed_at, stored_name) VALUES ('lautta://a/b', 1, 's')",
                [],
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let uri: String = db
            .lock()
            .query_row(
                "SELECT original_uri FROM trash_items WHERE stored_name = 's'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(uri, "lautta://a/b");
    }

    #[test]
    fn a_device_database_at_schema_7_keeps_opening_with_its_trash_rows() {
        const DEVICE_SCHEMA: usize = 7;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v7.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..DEVICE_SCHEMA] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", DEVICE_SCHEMA.to_i64())
                .unwrap();
            c.execute(
                "INSERT INTO trash_items(original_uri, trashed_at, stored_name, bin) \
                 VALUES ('lautta://user-documents/a', 7, 's', X'2f442f2e6c61757474612d7472617368')",
                [],
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.version().unwrap(), SCHEMA_VERSION);
        let row: (String, i64) = db
            .lock()
            .query_row(
                "SELECT original_uri, trashed_at FROM trash_items WHERE stored_name = 's'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("lautta://user-documents/a".to_owned(), 7));
    }

    #[test]
    fn foreign_keys_cascade() {
        let db = Db::open_in_memory().unwrap();
        let c = db.lock();
        c.execute(
            "INSERT INTO transfers(id,kind,title,state,dest_location,dest_uri,position,created_ms) \
             VALUES (1,'copy','t','queued','x','lautta://x/',0,0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO transfer_items(transfer_id,seq,src_uri,dst_uri,kind,state) \
             VALUES (1,0,'lautta://x/a','lautta://y/a','file','pending')",
            [],
        )
        .unwrap();
        c.execute("DELETE FROM transfers WHERE id=1", []).unwrap();
        let n: i64 = c
            .query_row("SELECT count(*) FROM transfer_items", [], |r| r.get(0))
            .unwrap();
        drop(c);
        assert_eq!(n, 0);
    }
}
