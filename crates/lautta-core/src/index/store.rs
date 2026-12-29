// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::{ms_to_system_time, system_time_to_ms, Entry, EntryFlags, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::filter::fold_text;
use crate::num::Num as _;
use crate::uri::LocationId;
use crate::vpath::{validate_name, VPath};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub const SCHEMA_VERSION: i32 = 1;
pub const QUERY_LIMIT: usize = 2000;
const TRIGRAM_MIN: usize = 3;
const WIDE_SHARE: usize = 8;

const SCHEMA: &str = "
CREATE TABLE root (
  id INTEGER PRIMARY KEY,
  location_id TEXT NOT NULL,
  path BLOB NOT NULL,
  pass INTEGER NOT NULL DEFAULT 1,
  state TEXT NOT NULL DEFAULT 'pending',
  dir_version BLOB,
  checked_pass INTEGER NOT NULL DEFAULT 0,
  checked_ms INTEGER,
  error TEXT,
  UNIQUE(location_id, path)
);
CREATE TABLE node (
  id INTEGER PRIMARY KEY,
  root INTEGER NOT NULL REFERENCES root(id) ON DELETE CASCADE,
  parent BLOB NOT NULL,
  name BLOB NOT NULL,
  fold TEXT NOT NULL,
  kind INTEGER NOT NULL,
  flags INTEGER NOT NULL DEFAULT 0,
  size INTEGER,
  mtime_ms INTEGER,
  dir_version BLOB,
  checked_pass INTEGER NOT NULL DEFAULT 0,
  UNIQUE(root, parent, name)
);
CREATE INDEX node_todo ON node(root, checked_pass) WHERE kind = 1;
CREATE VIRTUAL TABLE node_fts USING fts5(
  fold, content='node', content_rowid='id',
  tokenize='trigram case_sensitive 1', detail='none', columnsize=0);
CREATE TRIGGER node_ai AFTER INSERT ON node BEGIN
  INSERT INTO node_fts(rowid, fold) VALUES (new.id, new.fold);
END;
CREATE TRIGGER node_ad AFTER DELETE ON node BEGIN
  INSERT INTO node_fts(node_fts, rowid, fold) VALUES ('delete', old.id, old.fold);
END;
CREATE TRIGGER node_au AFTER UPDATE OF fold ON node BEGIN
  INSERT INTO node_fts(node_fts, rowid, fold) VALUES ('delete', old.id, old.fold);
  INSERT INTO node_fts(rowid, fold) VALUES (new.id, new.fold);
END;
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootState {
    Pending,
    Crawling,
    Ready,
    Failed,
}

impl RootState {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Crawling => "crawling",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "crawling" => Self::Crawling,
            "ready" => Self::Ready,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootInfo {
    pub id: i64,
    pub location: LocationId,
    pub path: VPath,
    pub pass: i64,
    pub state: RootState,
    pub names: i64,
    pub checked_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: VPath,
    pub version: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedEntry {
    pub root: i64,
    pub folder: VPath,
    pub entry: Entry,
}

#[derive(Clone)]
pub struct IndexStore {
    conn: Arc<Mutex<Connection>>,
    ready: Arc<Mutex<HashMap<i64, RootInfo>>>,
    hidden: Arc<Mutex<HashMap<i64, HiddenFolders>>>,
    changes: Arc<Mutex<HashMap<String, u64>>>,
    path: PathBuf,
}

crate::opaque_debug!(IndexStore);

pub type HiddenFolders = Arc<HashSet<Vec<u8>>>;

type KnownRoot = (i64, String, Vec<u8>, i64);

fn kind_code(kind: Kind) -> i64 {
    match kind {
        Kind::File => 0,
        Kind::Dir => 1,
        Kind::Symlink => 2,
        Kind::Special => 3,
        Kind::Unknown => 4,
    }
}

fn kind_of(code: i64) -> Kind {
    match code {
        0 => Kind::File,
        1 => Kind::Dir,
        2 => Kind::Symlink,
        3 => Kind::Special,
        _ => Kind::Unknown,
    }
}

#[allow(clippy::needless_pass_by_value)]
fn sql(e: rusqlite::Error) -> Error {
    let full = matches!(
        &e,
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DiskFull
    );
    if full {
        Error::new(ErrorKind::NoSpace, "the search index has no room to grow")
    } else {
        Error::new(ErrorKind::Io, format!("search index: {e}"))
    }
}

fn mark_one(
    conn: &Connection,
    root: i64,
    root_path: &VPath,
    folder: &VPath,
    pass: i64,
    version: Option<&[u8]>,
) -> Result<()> {
    if folder == root_path {
        conn.execute(
            "UPDATE root SET checked_pass = ?2, dir_version = ?3 WHERE id = ?1",
            params![root, pass, version],
        )
        .map_err(sql)?;
        return Ok(());
    }
    let (Some(parent), Some(name)) = (folder.parent(), folder.name()) else {
        return Ok(());
    };
    conn.execute(
        "UPDATE node SET checked_pass = ?4, dir_version = ?5 WHERE root = ?1 AND parent = ?2 AND name = ?3",
        params![root, parent.as_bytes(), name, pass, version],
    )
    .map_err(sql)?;
    Ok(())
}

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA secure_delete = OFF;
         PRAGMA journal_size_limit = 4194304;
         PRAGMA foreign_keys = ON;",
    )
}

fn fresh(path: &Path) -> rusqlite::Result<Connection> {
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        std::fs::remove_file(PathBuf::from(p)).ok();
    }
    let conn = Connection::open(path)?;
    configure(&conn)?;
    conn.execute_batch(SCHEMA)?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(conn)
}

fn reopen(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    configure(&conn)?;
    let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != SCHEMA_VERSION {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let ok: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if ok != "ok" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(conn)
}

fn ready_where(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> Result<HashMap<i64, RootInfo>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT r.id, r.location_id, r.path, r.pass, r.state, r.checked_ms,
                    (SELECT COUNT(*) FROM node n WHERE n.root = r.id)
             FROM root r WHERE r.checked_ms IS NOT NULL AND {filter}"
        ))
        .map_err(sql)?;
    let rows = stmt.query_map(args, IndexStore::root_row).map_err(sql)?;
    let mut out = HashMap::new();
    for row in rows {
        let root = row.map_err(sql)?;
        out.insert(root.id, root);
    }
    Ok(out)
}

fn known_roots(conn: &Connection) -> rusqlite::Result<Vec<KnownRoot>> {
    let mut stmt = conn.prepare("SELECT id, location_id, path, pass FROM root")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    rows.collect()
}

fn owns(conn: &Connection, root: i64, pass: i64) -> Result<bool> {
    conn.query_row(
        "SELECT pass = ?2 FROM root WHERE id = ?1",
        params![root, pass],
        |r| r.get(0),
    )
    .optional()
    .map(|own| own.unwrap_or(false))
    .map_err(sql)
}

fn tops_up_in(conn: &Connection, root: i64) -> Result<bool> {
    conn.query_row(
        "SELECT state = 'ready' AND (checked_pass < pass OR EXISTS (
           SELECT 1 FROM node WHERE node.root = root.id AND kind = 1 AND checked_pass < root.pass))
         FROM root WHERE id = ?1",
        params![root],
        |r| r.get(0),
    )
    .optional()
    .map(|t| t.unwrap_or(false))
    .map_err(sql)
}

fn ready_roots(conn: &Connection) -> Result<HashMap<i64, RootInfo>> {
    ready_where(conn, "1", [])
}

fn hidden_in(conn: &Connection, root: i64) -> Result<HashSet<Vec<u8>>> {
    let mut stmt = conn
        .prepare("SELECT parent, name FROM node WHERE root = ?1 AND kind = 1 AND (flags & ?2) != 0")
        .map_err(sql)?;
    let rows = stmt
        .query_map(params![root, i64::from(EntryFlags::HIDDEN.bits())], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .map_err(sql)?;
    let mut out = HashSet::new();
    for row in rows {
        let (parent, name) = row.map_err(sql)?;
        if let Ok(folder) = VPath::parse(&parent).and_then(|p| p.join(&name)) {
            out.insert(folder.into_bytes());
        }
    }
    Ok(out)
}

fn hidden_folder(entry: &Entry) -> bool {
    entry.kind == Kind::Dir && entry.flags.contains(EntryFlags::HIDDEN)
}

#[derive(Default)]
struct HiddenChange {
    gone: Vec<VPath>,
    shown: Vec<Vec<u8>>,
    hidden: Vec<Vec<u8>>,
}

impl HiddenChange {
    fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.shown.is_empty() && self.hidden.is_empty()
    }

    fn apply(self, set: &mut HashSet<Vec<u8>>) {
        for folder in &self.gone {
            set.retain(|h| VPath::parse(h).map_or(true, |h| !h.starts_with(folder)));
        }
        for folder in &self.shown {
            set.remove(folder);
        }
        set.extend(self.hidden);
    }
}

fn drop_gone(
    tx: &Connection,
    root: i64,
    folder: &VPath,
    old: &[(Vec<u8>, i64, i64)],
    fresh: &HashMap<&[u8], &Entry>,
    hiding: &mut HiddenChange,
) -> Result<()> {
    for (name, kind, flags) in old {
        let now = fresh.get(name.as_slice());
        let gone = now.is_none_or(|e| kind_code(e.kind) != *kind);
        let was_hidden = *kind == 1 && flags & i64::from(EntryFlags::HIDDEN.bits()) != 0;
        let child = folder.join(name).ok();
        if was_hidden && !now.is_some_and(|e| hidden_folder(e)) {
            if let Some(child) = &child {
                hiding.shown.push(child.as_bytes().to_vec());
            }
        }
        if !gone {
            continue;
        }
        if let (1, Some(child)) = (*kind, child) {
            let (low, high) = subtree_bounds(&child);
            tx.execute(
                "DELETE FROM node WHERE root = ?1 AND (parent = ?2 OR (parent >= ?3 AND parent < ?4))",
                params![root, child.as_bytes(), low, high],
            )
            .map_err(sql)?;
            hiding.gone.push(child);
        }
        tx.execute(
            "DELETE FROM node WHERE root = ?1 AND parent = ?2 AND name = ?3",
            params![root, folder.as_bytes(), name],
        )
        .map_err(sql)?;
    }
    Ok(())
}

fn needle_glob(fold: &str) -> String {
    let mut out = String::from("*");
    for c in fold.chars() {
        match c {
            '*' | '?' | '[' => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out.push('*');
    out
}

const HOLDING_SQL: &str = "SELECT n.id, n.parent, n.name, n.root FROM node_fts f
     CROSS JOIN node n ON n.id = f.rowid WHERE f.fold GLOB ?1";

fn names_sql(below: &VPath) -> &'static str {
    if below.is_root() {
        "SELECT id, parent, name FROM node WHERE root = ?1"
    } else {
        "SELECT id, parent, name FROM node WHERE root = ?1 AND parent >= ?2 AND parent < ?3"
    }
}

#[must_use]
pub fn wide_after(names: i64) -> usize {
    usize::try_from(names).unwrap_or(0) / WIDE_SHARE
}

fn blob<'a>(row: &'a rusqlite::Row<'_>, column: usize) -> Result<&'a [u8]> {
    row.get_ref(column)
        .map_err(sql)?
        .as_blob()
        .map_err(|e| sql(e.into()))
}

fn subtree_bounds(folder: &VPath) -> (Vec<u8>, Vec<u8>) {
    let mut low = folder.as_bytes().to_vec();
    if !folder.is_root() {
        low.push(b'/');
    }
    let mut high = low.clone();
    if let Some(last) = high.last_mut() {
        *last = (*last).saturating_add(1);
    }
    (low, high)
}

#[allow(clippy::significant_drop_tightening)]
impl IndexStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = match reopen(path) {
            Ok(c) => c,
            Err(_) => fresh(path).map_err(sql)?,
        };
        let ready = ready_roots(&conn)?;
        let hidden = ready
            .keys()
            .map(|id| Ok((*id, Arc::new(hidden_in(&conn, *id)?))))
            .collect::<Result<HashMap<_, _>>>()?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            ready: Arc::new(Mutex::new(ready)),
            hidden: Arc::new(Mutex::new(hidden)),
            changes: Arc::default(),
            path: path.to_path_buf(),
        })
    }

    pub fn rebuild(&self) -> Result<()> {
        let mut conn = self.lock();
        let roots = known_roots(&conn).unwrap_or_default();
        *conn = fresh(&self.path).map_err(sql)?;
        self.ready().clear();
        for (id, location, path, pass) in roots {
            conn.execute(
                "INSERT INTO root(id, location_id, path, pass) VALUES (?1, ?2, ?3, ?4 + 1)",
                params![id, location, path, pass],
            )
            .map_err(sql)?;
        }
        self.hidden().clear();
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        match self.conn.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn ready(&self) -> MutexGuard<'_, HashMap<i64, RootInfo>> {
        match self.ready.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn hidden(&self) -> MutexGuard<'_, HashMap<i64, HiddenFolders>> {
        match self.hidden.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn settle(&self, conn: &Connection, root: i64) -> Result<()> {
        let done = ready_where(conn, "r.id = ?1", params![root])?;
        let hidden = Arc::new(hidden_in(conn, root)?);
        self.hidden().insert(root, hidden);
        self.ready().extend(done);
        Ok(())
    }

    #[must_use]
    pub fn ready_root(&self, location: &str, path: &VPath) -> Option<RootInfo> {
        self.ready()
            .values()
            .find(|r| r.location == location && &r.path == path)
            .cloned()
    }

    pub fn root(&self, location: &str, path: &VPath) -> Result<RootInfo> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO root(location_id, path) VALUES (?1, ?2) ON CONFLICT(location_id, path) DO NOTHING",
            params![location, path.as_bytes()],
        )
        .map_err(sql)?;
        Self::root_where(
            &conn,
            "location_id = ?1 AND path = ?2",
            params![location, path.as_bytes()],
        )?
        .ok_or_else(|| Error::new(ErrorKind::Internal, "index root vanished"))
    }

    pub fn roots(&self) -> Result<Vec<RootInfo>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT r.id, r.location_id, r.path, r.pass, r.state, r.checked_ms,
                        (SELECT COUNT(*) FROM node n WHERE n.root = r.id)
                 FROM root r ORDER BY r.id",
            )
            .map_err(sql)?;
        let rows = stmt.query_map([], Self::root_row).map_err(sql)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)
    }

    fn root_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RootInfo> {
        let path: Vec<u8> = r.get(2)?;
        let state: String = r.get(4)?;
        Ok(RootInfo {
            id: r.get(0)?,
            location: r.get(1)?,
            path: VPath::parse(&path).unwrap_or_else(|_| VPath::root()),
            pass: r.get(3)?,
            state: RootState::parse(&state),
            checked_ms: r.get(5)?,
            names: r.get(6)?,
        })
    }

    fn root_where(conn: &Connection, filter: &str, args: impl rusqlite::Params) -> Result<Option<RootInfo>> {
        conn.query_row(
            &format!(
                "SELECT r.id, r.location_id, r.path, r.pass, r.state, r.checked_ms,
                        (SELECT COUNT(*) FROM node n WHERE n.root = r.id)
                 FROM root r WHERE {filter}"
            ),
            args,
            Self::root_row,
        )
        .optional()
        .map_err(sql)
    }

    pub fn root_info(&self, id: i64) -> Result<Option<RootInfo>> {
        Self::root_where(&self.lock(), "r.id = ?1", params![id])
    }

    pub fn remove_root(&self, id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM node WHERE root = ?1", params![id])
            .map_err(sql)?;
        conn.execute("DELETE FROM root WHERE id = ?1", params![id])
            .map_err(sql)?;
        self.ready().remove(&id);
        self.hidden().remove(&id);
        Ok(())
    }

    pub fn set_state(&self, root: i64, state: RootState, error: Option<&str>) -> Result<()> {
        self.lock()
            .execute(
                "UPDATE root SET state = ?2, error = ?3 WHERE id = ?1",
                params![root, state.name(), error],
            )
            .map_err(sql)?;
        Ok(())
    }

    pub fn is_current(&self, root: i64, pass: i64) -> Result<bool> {
        owns(&self.lock(), root, pass)
    }

    pub fn fail_pass(&self, root: i64, pass: i64, error: &str) -> Result<bool> {
        let failed = self
            .lock()
            .execute(
                "UPDATE root SET state = 'failed', error = ?3 WHERE id = ?1 AND pass = ?2",
                params![root, pass, error],
            )
            .map_err(sql)?;
        Ok(failed > 0)
    }

    pub fn begin_pass(&self, root: i64) -> Result<i64> {
        self.begin_pass_or_top_up(root).map(|(pass, _)| pass)
    }

    pub fn begin_pass_or_top_up(&self, root: i64) -> Result<(i64, bool)> {
        let conn = self.lock();
        let topping_up = tops_up_in(&conn, root)?;
        conn.execute(
            "UPDATE root SET pass = pass + 1 WHERE id = ?1 AND checked_pass >= pass
               AND NOT EXISTS (SELECT 1 FROM node WHERE root = ?1 AND kind = 1 AND checked_pass < root.pass)",
            params![root],
        )
        .map_err(sql)?;
        let pass = conn
            .query_row("SELECT pass FROM root WHERE id = ?1", params![root], |r| r.get(0))
            .map_err(sql)?;
        drop(conn);
        Ok((pass, topping_up))
    }

    pub fn finish_pass(&self, root: i64, pass: i64, now_ms: i64) -> Result<bool> {
        let conn = self.lock();
        let finished = conn
            .execute(
                "UPDATE root SET state = 'ready', checked_ms = ?3, error = NULL WHERE id = ?1 AND pass = ?2",
                params![root, pass, now_ms],
            )
            .map_err(sql)?;
        if finished > 0 {
            self.settle(&conn, root)?;
        }
        Ok(finished > 0)
    }

    pub fn finish_top_up(&self, root: i64, pass: i64) -> Result<bool> {
        let conn = self.lock();
        let finished = conn
            .execute(
                "UPDATE root SET state = 'ready', error = NULL WHERE id = ?1 AND pass = ?2",
                params![root, pass],
            )
            .map_err(sql)?;
        if finished > 0 {
            self.settle(&conn, root)?;
        }
        Ok(finished > 0)
    }

    pub fn tops_up(&self, root: i64) -> Result<bool> {
        tops_up_in(&self.lock(), root)
    }

    pub fn forget_versions(&self, root: i64) -> Result<()> {
        let mut conn = self.lock();
        let conn = conn.transaction().map_err(sql)?;
        for forget in [
            "UPDATE root SET checked_pass = 0, dir_version = NULL WHERE id = ?1",
            "UPDATE node SET checked_pass = 0, dir_version = NULL WHERE root = ?1 AND kind = 1",
        ] {
            conn.execute(forget, params![root]).map_err(sql)?;
        }
        conn.commit().map_err(sql)
    }

    pub fn mark_changed(&self, location: &str, folders: &[VPath]) -> Result<bool> {
        let mut conn = self.lock();
        let conn = conn.transaction().map_err(sql)?;
        let roots: Vec<(i64, Vec<u8>)> = {
            let mut stmt = conn
                .prepare("SELECT id, path FROM root WHERE location_id = ?1")
                .map_err(sql)?;
            let rows = stmt
                .query_map(params![location], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(sql)?;
            rows.collect::<rusqlite::Result<_>>().map_err(sql)?
        };
        let mut changed = 0_usize;
        for (root, path) in roots {
            let root_path = VPath::parse(&path).unwrap_or_else(|_| VPath::root());
            for folder in folders.iter().filter(|f| f.starts_with(&root_path)) {
                changed = changed.saturating_add(
                    if folder == &root_path {
                        conn.execute(
                            "UPDATE root SET checked_pass = 0, dir_version = NULL WHERE id = ?1",
                            params![root],
                        )
                    } else {
                        let (Some(parent), Some(name)) = (folder.parent(), folder.name()) else {
                            continue;
                        };
                        conn.execute(
                            "UPDATE node SET checked_pass = 0, dir_version = NULL
                         WHERE root = ?1 AND parent = ?2 AND name = ?3 AND kind = 1",
                            params![root, parent.as_bytes(), name],
                        )
                    }
                    .map_err(sql)?,
                );
            }
        }
        conn.commit().map_err(sql)?;
        if changed > 0 {
            let mut counts = self.changes_lock();
            let n = counts.entry(location.to_owned()).or_default();
            *n = n.wrapping_add(1);
        }
        Ok(changed > 0)
    }

    fn changes_lock(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        match self.changes.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    #[must_use]
    pub fn changes(&self, location: &str) -> u64 {
        self.changes_lock().get(location).copied().unwrap_or(0)
    }

    #[must_use]
    pub fn hidden_folders(&self, root: i64) -> HiddenFolders {
        self.hidden().get(&root).cloned().unwrap_or_default()
    }

    pub fn root_folder(&self, root: i64) -> Result<(Folder, i64)> {
        let conn = self.lock();
        conn.query_row(
            "SELECT path, dir_version, checked_pass FROM root WHERE id = ?1",
            params![root],
            |r| {
                let path: Vec<u8> = r.get(0)?;
                Ok((
                    Folder {
                        path: VPath::parse(&path).unwrap_or_else(|_| VPath::root()),
                        version: r.get(1)?,
                    },
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .map_err(sql)
    }

    pub fn pending_folders(&self, root: i64, pass: i64, limit: usize) -> Result<Vec<Folder>> {
        let conn = self.lock();
        loop {
            let mut stmt = conn
                .prepare(
                    "SELECT parent, name, dir_version FROM node
                     WHERE root = ?1 AND kind = 1 AND checked_pass < ?2 ORDER BY length(parent), id LIMIT ?3",
                )
                .map_err(sql)?;
            let rows = stmt
                .query_map(params![root, pass, limit.to_i64()], |r| {
                    let parent: Vec<u8> = r.get(0)?;
                    let name: Vec<u8> = r.get(1)?;
                    Ok((parent, name, r.get::<_, Option<Vec<u8>>>(2)?))
                })
                .map_err(sql)?;
            let mut out = Vec::new();
            let mut unusable: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            for row in rows {
                let (parent, name, version) = row.map_err(sql)?;
                match VPath::parse(&parent).and_then(|p| p.join(&name)) {
                    Ok(path) => out.push(Folder { path, version }),
                    Err(_) => unusable.push((parent, name)),
                }
            }
            drop(stmt);
            for (parent, name) in &unusable {
                conn.execute(
                    "UPDATE node SET checked_pass = ?2 WHERE root = ?1 AND parent = ?3 AND name = ?4",
                    params![root, pass, parent, name],
                )
                .map_err(sql)?;
            }
            if !out.is_empty() || unusable.is_empty() {
                return Ok(out);
            }
        }
    }

    pub fn mark_checked(
        &self,
        root: i64,
        root_path: &VPath,
        folder: &VPath,
        pass: i64,
        version: Option<&[u8]>,
    ) -> Result<bool> {
        self.mark_checked_many(
            root,
            root_path,
            pass,
            &[(folder.clone(), version.map(<[u8]>::to_vec))],
        )
    }

    pub fn mark_checked_many(
        &self,
        root: i64,
        root_path: &VPath,
        pass: i64,
        folders: &[(VPath, Option<Vec<u8>>)],
    ) -> Result<bool> {
        self.mark_checked_since(root, root_path, pass, None, folders)
    }

    pub fn mark_checked_since(
        &self,
        root: i64,
        root_path: &VPath,
        pass: i64,
        seen: Option<(&str, u64)>,
        folders: &[(VPath, Option<Vec<u8>>)],
    ) -> Result<bool> {
        let mut conn = self.lock();
        if !owns(&conn, root, pass)? {
            return Ok(false);
        }
        let moved = seen.is_some_and(|(location, seen)| seen != self.changes(location));
        if folders.is_empty() || moved {
            return Ok(true);
        }
        let tx = conn.transaction().map_err(sql)?;
        for (folder, version) in folders {
            mark_one(&tx, root, root_path, folder, pass, version.as_deref())?;
        }
        tx.commit().map_err(sql)?;
        Ok(true)
    }

    pub fn mark_subtree_checked(&self, root: i64, folder: &VPath, pass: i64) -> Result<usize> {
        let conn = self.lock();
        if folder.is_root() {
            return conn
                .execute(
                    "UPDATE node SET checked_pass = ?2 WHERE root = ?1 AND kind = 1 AND checked_pass < ?2",
                    params![root, pass],
                )
                .map_err(sql);
        }
        let (low, high) = subtree_bounds(folder);
        conn.execute(
            "UPDATE node SET checked_pass = ?2 WHERE root = ?1 AND kind = 1 AND checked_pass < ?2
             AND (parent = ?3 OR (parent >= ?4 AND parent < ?5))",
            params![root, pass, folder.as_bytes(), low, high],
        )
        .map_err(sql)
    }

    pub fn children(&self, root: i64, folder: &VPath) -> Result<Vec<Entry>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT name, kind, flags, size, mtime_ms FROM node WHERE root = ?1 AND parent = ?2")
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![root, folder.as_bytes()], Self::entry_row)
            .map_err(sql)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)
    }

    fn entry_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
        let name: Vec<u8> = r.get(0)?;
        let mut e = Entry::new(&name, kind_of(r.get(1)?));
        e.flags = EntryFlags::from_bits_truncate(r.get::<_, i64>(2)?.to_u16());
        e.size = r.get::<_, Option<i64>>(3)?.and_then(|s| u64::try_from(s).ok());
        e.modified = r.get::<_, Option<i64>>(4)?.map(ms_to_system_time);
        Ok(e)
    }

    pub fn replace_folder(&self, root: i64, folder: &VPath, entries: &[Entry]) -> Result<()> {
        self.replace_in(root, None, folder, entries).map(drop)
    }

    pub fn replace_listed(&self, root: i64, pass: i64, folder: &VPath, entries: &[Entry]) -> Result<bool> {
        self.replace_in(root, Some(pass), folder, entries)
    }

    fn replace_in(&self, root: i64, pass: Option<i64>, folder: &VPath, entries: &[Entry]) -> Result<bool> {
        let mut conn = self.lock();
        if let Some(pass) = pass {
            if !owns(&conn, root, pass)? {
                return Ok(false);
            }
        }
        let tx = conn.transaction().map_err(sql)?;
        let mut hiding = HiddenChange::default();
        {
            let mut existing = tx
                .prepare("SELECT name, kind, flags FROM node WHERE root = ?1 AND parent = ?2")
                .map_err(sql)?;
            let old: Vec<(Vec<u8>, i64, i64)> = existing
                .query_map(params![root, folder.as_bytes()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(sql)?
                .collect::<rusqlite::Result<_>>()
                .map_err(sql)?;
            let entries: Vec<&Entry> = entries
                .iter()
                .filter(|e| validate_name(&e.name).is_ok())
                .collect();
            let fresh: HashMap<&[u8], &Entry> = entries.iter().map(|e| (e.name.as_slice(), *e)).collect();
            drop_gone(&tx, root, folder, &old, &fresh, &mut hiding)?;
            let mut upsert = tx
                .prepare(
                    "INSERT INTO node(root, parent, name, fold, kind, flags, size, mtime_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(root, parent, name) DO UPDATE SET
                       flags = excluded.flags, size = excluded.size, mtime_ms = excluded.mtime_ms",
                )
                .map_err(sql)?;
            let last = entries.iter().filter(|e| {
                fresh
                    .get(e.name.as_slice())
                    .is_some_and(|f| std::ptr::eq(*f, **e))
            });
            for e in last {
                if hidden_folder(e) {
                    if let Ok(child) = folder.join(&e.name) {
                        hiding.hidden.push(child.into_bytes());
                    }
                }
                upsert
                    .execute(params![
                        root,
                        folder.as_bytes(),
                        e.name,
                        fold_text(&e.display_name()),
                        kind_code(e.kind),
                        i64::from(e.flags.bits()),
                        e.size.and_then(|s| i64::try_from(s).ok()),
                        e.modified.map(system_time_to_ms),
                    ])
                    .map_err(sql)?;
            }
        }
        tx.commit().map_err(sql)?;
        if !hiding.is_empty() {
            if let Some(set) = self.hidden().get_mut(&root) {
                hiding.apply(Arc::make_mut(set));
            }
        }
        Ok(true)
    }

    pub fn names_each(
        &self,
        root: i64,
        below: &VPath,
        literal: &str,
        wide_after: usize,
        mut each: impl FnMut(i64, &[u8], &[u8]) -> bool,
    ) -> Result<()> {
        let fold = fold_text(literal.trim());
        let (low, high) = subtree_bounds(below);
        let inside =
            |parent: &[u8]| below.is_root() || parent == below.as_bytes() || parent.starts_with(&low);
        let conn = self.lock();
        let mut given: HashSet<i64> = HashSet::new();
        if fold.chars().count() >= TRIGRAM_MIN {
            let mut stmt = conn.prepare(HOLDING_SQL).map_err(sql)?;
            let mut rows = stmt.query(params![needle_glob(&fold)]).map_err(sql)?;
            let mut holding = 0usize;
            loop {
                let Some(row) = rows.next().map_err(sql)? else {
                    return Ok(());
                };
                holding = holding.saturating_add(1);
                if holding > wide_after {
                    break;
                }
                let parent = blob(row, 1)?;
                if row.get::<_, i64>(3).map_err(sql)? != root || !inside(parent) {
                    continue;
                }
                let id = row.get(0).map_err(sql)?;
                given.insert(id);
                if !each(id, parent, blob(row, 2)?) {
                    return Ok(());
                }
            }
        }
        let mut stmt = conn.prepare(names_sql(below)).map_err(sql)?;
        let mut rows = if below.is_root() {
            stmt.query(params![root])
        } else {
            stmt.query(params![root, below.as_bytes(), high])
        }
        .map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            let id = row.get(0).map_err(sql)?;
            let parent = blob(row, 1)?;
            if !inside(parent) || given.contains(&id) {
                continue;
            }
            if !each(id, parent, blob(row, 2)?) {
                break;
            }
        }
        Ok(())
    }

    pub fn modified_times(&self, root: i64) -> Result<HashMap<i64, i64>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, mtime_ms FROM node WHERE root = ?1 AND mtime_ms IS NOT NULL")
            .map_err(sql)?;
        let times = stmt
            .query_map(params![root], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?;
        times.collect::<rusqlite::Result<_>>().map_err(sql)
    }

    pub fn entries(&self, ids: &[i64]) -> Result<HashMap<i64, IndexedEntry>> {
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, root, parent, name, kind, flags, size, mtime_ms FROM node WHERE id IN ({list})"
            ))
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let mut out = HashMap::with_capacity(ids.len());
        while let Some(r) = rows.next().map_err(sql)? {
            let parent: Vec<u8> = r.get(2).map_err(sql)?;
            let Ok(folder) = VPath::parse(&parent) else {
                continue;
            };
            let name: Vec<u8> = r.get(3).map_err(sql)?;
            let mut entry = Entry::new(&name, kind_of(r.get(4).map_err(sql)?));
            entry.flags = EntryFlags::from_bits_truncate(r.get::<_, i64>(5).map_err(sql)?.to_u16());
            entry.size = r
                .get::<_, Option<i64>>(6)
                .map_err(sql)?
                .and_then(|s| u64::try_from(s).ok());
            entry.modified = r.get::<_, Option<i64>>(7).map_err(sql)?.map(ms_to_system_time);
            out.insert(
                r.get(0).map_err(sql)?,
                IndexedEntry {
                    root: r.get(1).map_err(sql)?,
                    folder,
                    entry,
                },
            );
        }
        Ok(out)
    }

    #[cfg(test)]
    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn hold_until(
        &self,
        held: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        let _conn = self.lock();
        held.send(()).ok();
        release.recv().ok();
    }

    #[cfg(test)]
    pub(crate) fn add_stored_folder(&self, root: i64, parent: &[u8], name: &[u8]) {
        self.lock()
            .execute(
                "INSERT INTO node(root, parent, name, fold, kind) VALUES (?1, ?2, ?3, '', 1)",
                params![root, parent, name],
            )
            .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn stop_growing(&self) {
        let conn = self.lock();
        let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
        conn.pragma_update(None, "max_page_count", pages).unwrap();
    }

    #[cfg(test)]
    pub(crate) fn grow_again(&self) {
        self.lock()
            .pragma_update(None, "max_page_count", 1_073_741_823i64)
            .unwrap();
    }

    #[must_use]
    pub fn integrity_ok(&self) -> bool {
        self.lock()
            .execute("INSERT INTO node_fts(node_fts) VALUES ('integrity-check')", [])
            .is_ok()
    }
}

#[cfg(test)]
pub(crate) fn names_containing(store: &IndexStore, root: i64, text: &str) -> Vec<String> {
    let needle = fold_text(text);
    let mut ids = Vec::new();
    store
        .names_each(root, &VPath::root(), text, usize::MAX, |id, _, name| {
            if fold_text(&String::from_utf8_lossy(name)).contains(&needle) {
                ids.push(id);
            }
            true
        })
        .unwrap();
    store
        .entries(&ids)
        .unwrap()
        .into_values()
        .map(|found| found.folder.join(&found.entry.name).unwrap().display())
        .collect()
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    fn store() -> (tempfile::TempDir, IndexStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = IndexStore::open(&dir.path().join("names.db")).unwrap();
        (dir, s)
    }

    fn vp(s: &str) -> VPath {
        VPath::parse(s.as_bytes()).unwrap()
    }

    fn file(name: &str) -> Entry {
        let mut e = Entry::new(name.as_bytes(), Kind::File);
        e.size = Some(3);
        e.modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        e
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name.as_bytes(), Kind::Dir)
    }

    fn found(s: &IndexStore, roots: &[i64], text: &str) -> Vec<String> {
        let mut out: Vec<String> = roots
            .iter()
            .flat_map(|root| names_containing(s, *root, text))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_root_is_ready_once_its_first_pass_finished_until_removed_or_rebuilt() {
        let (dir, s) = store();
        let a = s.root("a", &VPath::root()).unwrap();
        let b = s.root("b", &VPath::root()).unwrap();
        assert_eq!(s.ready_root("a", &VPath::root()), None, "never crawled");
        s.finish_pass(a.id, a.pass, 7).unwrap();
        s.finish_pass(b.id, b.pass, 8).unwrap();
        let ready = s.ready_root("a", &VPath::root()).unwrap();
        assert_eq!((ready.id, ready.checked_ms), (a.id, Some(7)));
        assert_eq!(s.ready_root("a", &vp("sub")), None);
        let reopened = IndexStore::open(&dir.path().join("names.db")).unwrap();
        assert_eq!(reopened.ready_root("b", &VPath::root()).map(|r| r.id), Some(b.id));
        s.remove_root(a.id).unwrap();
        assert_eq!(s.ready_root("a", &VPath::root()), None);
        assert!(s.ready_root("b", &VPath::root()).is_some());
        s.rebuild().unwrap();
        assert_eq!(s.ready_root("b", &VPath::root()), None);
    }

    #[test]
    fn a_ready_root_knows_how_many_names_it_holds() {
        let (tmp, s) = store();
        let r = s.root("user-documents", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[file("a.txt"), file("b.txt"), dir("c")])
            .unwrap();
        s.finish_pass(r.id, r.pass, 7).unwrap();
        assert_eq!(s.ready_root("user-documents", &VPath::root()).unwrap().names, 3);
        let reopened = IndexStore::open(&tmp.path().join("names.db")).unwrap();
        assert_eq!(
            reopened
                .ready_root("user-documents", &VPath::root())
                .unwrap()
                .names,
            3
        );
    }

    #[test]
    fn names_no_path_can_hold_are_left_out_of_a_folder() {
        let (_d, s) = store();
        let r = s.root("nv-ftp", &VPath::root()).unwrap();
        let odd = ["x\0y", "x/y", ".", ".."].map(|n| Entry::new(n.as_bytes(), Kind::Dir));
        let mut listing = vec![file("ok.txt")];
        listing.extend(odd);
        s.replace_folder(r.id, &VPath::root(), &listing).unwrap();
        let names: Vec<Vec<u8>> = s
            .children(r.id, &VPath::root())
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec![b"ok.txt".to_vec()]);
    }

    #[test]
    fn a_rebuilt_store_keeps_each_place_under_its_number() {
        let (_d, s) = store();
        let a = s.root("a", &VPath::root()).unwrap();
        let b = s.root("b", &VPath::root()).unwrap();
        s.replace_folder(b.id, &VPath::root(), &[file("kept.txt")])
            .unwrap();
        s.finish_pass(b.id, b.pass, 7).unwrap();
        s.rebuild().unwrap();
        let after = s.root("b", &VPath::root()).unwrap();
        assert_eq!(
            (after.id, after.state, after.names, after.checked_ms),
            (b.id, RootState::Pending, 0, None)
        );
        let c = s.root("c", &VPath::root()).unwrap();
        assert!(![a.id, b.id].contains(&c.id), "a new place gets a new number");
    }

    #[test]
    fn links_and_special_files_keep_their_kind() {
        let (_d, s) = store();
        let r = s.root("a", &VPath::root()).unwrap();
        let entries = [
            file("f"),
            dir("d"),
            Entry::new(b"l", Kind::Symlink),
            Entry::new(b"p", Kind::Special),
            Entry::new(b"u", Kind::Unknown),
        ];
        s.replace_folder(r.id, &VPath::root(), &entries).unwrap();
        let mut kinds: Vec<(Vec<u8>, Kind)> = s
            .children(r.id, &VPath::root())
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.kind))
            .collect();
        kinds.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            kinds,
            vec![
                (b"d".to_vec(), Kind::Dir),
                (b"f".to_vec(), Kind::File),
                (b"l".to_vec(), Kind::Symlink),
                (b"p".to_vec(), Kind::Special),
                (b"u".to_vec(), Kind::Unknown),
            ]
        );
    }

    #[test]
    fn the_index_file_logs_ahead_and_checks_its_links() {
        let (_d, s) = store();
        let conn = s.lock();
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        drop(conn);
        assert_eq!((mode.as_str(), keys), ("wal", 1));
    }

    #[test]
    fn a_finished_top_up_shows_the_new_count_of_names() {
        let (_d, s) = store();
        let r = s.root("a", &VPath::root()).unwrap();
        let pass = s.begin_pass(r.id).unwrap();
        assert!(s
            .replace_listed(r.id, pass, &VPath::root(), &[file("one")])
            .unwrap());
        assert!(s
            .mark_checked(r.id, &VPath::root(), &VPath::root(), pass, None)
            .unwrap());
        assert!(s.finish_pass(r.id, pass, 7).unwrap());
        assert_eq!(s.ready_root("a", &VPath::root()).unwrap().names, 1);
        assert!(s.mark_changed("a", &[VPath::root()]).unwrap());
        let (pass, topping_up) = s.begin_pass_or_top_up(r.id).unwrap();
        assert!(topping_up);
        assert!(s
            .replace_listed(r.id, pass, &VPath::root(), &[file("one"), file("two")])
            .unwrap());
        assert!(s
            .mark_checked(r.id, &VPath::root(), &VPath::root(), pass, None)
            .unwrap());
        assert!(s.finish_top_up(r.id, pass).unwrap());
        assert_eq!(s.ready_root("a", &VPath::root()).unwrap().names, 2);
    }

    #[test]
    fn a_ready_root_with_nothing_left_to_check_does_not_top_up() {
        let (_d, s) = store();
        let r = s.root("a", &VPath::root()).unwrap();
        let pass = s.begin_pass(r.id).unwrap();
        assert!(s
            .mark_checked(r.id, &VPath::root(), &VPath::root(), pass, None)
            .unwrap());
        assert!(s.finish_pass(r.id, pass, 7).unwrap());
        assert!(!s.tops_up(r.id).unwrap());
        assert!(s.mark_changed("a", &[VPath::root()]).unwrap());
        assert!(s.tops_up(r.id).unwrap());
    }

    #[test]
    fn the_integrity_check_notices_a_damaged_name_table() {
        let (_d, s) = store();
        let r = s.root("a", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[file("budget.ods")])
            .unwrap();
        assert!(s.integrity_ok());
        s.lock()
            .execute("DELETE FROM node_fts_data WHERE id > 10", [])
            .unwrap();
        assert!(!s.integrity_ok());
    }

    #[test]
    fn a_crawl_from_before_a_rebuild_writes_nothing() {
        let (_d, s) = store();
        let r = s.root("a", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[dir("sub")]).unwrap();
        let old = s.begin_pass(r.id).unwrap();
        s.rebuild().unwrap();
        s.replace_folder(r.id, &VPath::root(), &[dir("sub")]).unwrap();
        let marked = s
            .mark_checked_many(
                r.id,
                &VPath::root(),
                old,
                &[
                    (VPath::root(), Some(b"m1".to_vec())),
                    (vp("sub"), Some(b"m1".to_vec())),
                ],
            )
            .unwrap();
        assert!(!marked, "the old crawl hears that its pass is over");
        assert!(!s.replace_listed(r.id, old, &vp("sub"), &[dir("stale")]).unwrap());
        assert!(s.children(r.id, &vp("sub")).unwrap().is_empty());
        assert!(!s.finish_top_up(r.id, old).unwrap());
        assert!(!s.finish_pass(r.id, old, 7).unwrap());
        assert_eq!(s.ready_root("a", &VPath::root()), None);
        assert_eq!(s.root_info(r.id).unwrap().unwrap().checked_ms, None);
        let pass = s.begin_pass(r.id).unwrap();
        assert!(pass > old);
        let (top, checked) = s.root_folder(r.id).unwrap();
        assert_eq!((top.version, checked), (None, 0));
        assert_eq!(
            s.pending_folders(r.id, pass, 10).unwrap(),
            vec![Folder {
                path: vp("sub"),
                version: None
            }]
        );
        assert!(s.replace_listed(r.id, pass, &vp("sub"), &[dir("fresh")]).unwrap());
        assert!(s
            .mark_checked(r.id, &VPath::root(), &vp("sub"), pass, None)
            .unwrap());
        assert!(s.finish_pass(r.id, pass, 9).unwrap());
        assert_eq!(s.ready_root("a", &VPath::root()).unwrap().checked_ms, Some(9));
    }

    #[test]
    fn a_ready_place_hides_folders_as_soon_as_a_listing_flags_them() {
        let (_d, s) = store();
        let r = s.root("nv-smb", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[dir("Open"), dir("Bin")])
            .unwrap();
        s.finish_pass(r.id, r.pass, 7).unwrap();
        let shown = |folders: &[&str]| {
            let mut want: Vec<Vec<u8>> = folders.iter().map(|f| vp(f).into_bytes()).collect();
            want.sort();
            let mut got: Vec<Vec<u8>> = s.hidden_folders(r.id).iter().cloned().collect();
            got.sort();
            assert_eq!(got, want);
        };
        shown(&[]);
        let mut bin = dir("Bin");
        bin.flags |= EntryFlags::HIDDEN;
        let mut odd = file("odd.txt");
        odd.flags |= EntryFlags::HIDDEN;
        s.replace_folder(r.id, &VPath::root(), &[dir("Open"), bin.clone(), odd])
            .unwrap();
        shown(&["Bin"]);
        let mut inner = dir("Inner");
        inner.flags |= EntryFlags::HIDDEN;
        s.replace_folder(r.id, &vp("Open"), &[inner, dir("Plain")])
            .unwrap();
        shown(&["Bin", "Open/Inner"]);
        s.replace_folder(r.id, &vp("Open"), &[dir("Inner"), dir("Plain")])
            .unwrap();
        shown(&["Bin"]);
        let mut deep = dir("Deep");
        deep.flags |= EntryFlags::HIDDEN;
        s.replace_folder(r.id, &vp("Open/Plain"), &[deep]).unwrap();
        shown(&["Bin", "Open/Plain/Deep"]);
        s.replace_folder(r.id, &VPath::root(), &[bin, file("Open")])
            .unwrap();
        shown(&["Bin"]);
        s.replace_folder(r.id, &VPath::root(), &[file("Bin")]).unwrap();
        shown(&[]);
        let mut twice = dir("Twice");
        twice.flags |= EntryFlags::HIDDEN;
        s.replace_folder(r.id, &VPath::root(), &[twice, dir("Twice")])
            .unwrap();
        shown(&[]);
        let flags: Vec<EntryFlags> = s
            .children(r.id, &VPath::root())
            .unwrap()
            .into_iter()
            .map(|e| e.flags)
            .collect();
        assert_eq!(
            flags,
            vec![EntryFlags::empty()],
            "the last of a twice-listed name counts"
        );
    }

    #[test]
    fn a_batch_of_only_unusable_folders_does_not_hide_the_ones_after_it() {
        let (_d, s) = store();
        let r = s.root("a", &VPath::root()).unwrap();
        for bad in [&b"x\0a"[..], b"x\0b", b"x\0c"] {
            s.add_stored_folder(r.id, b"", bad);
        }
        s.replace_folder(r.id, &vp("deep"), &[dir("good")]).unwrap();
        let pass = s.begin_pass(r.id).unwrap();
        assert_eq!(
            s.pending_folders(r.id, pass, 2).unwrap(),
            vec![Folder {
                path: vp("deep/good"),
                version: None
            }]
        );
    }

    #[test]
    fn names_are_found_by_any_part_accents_and_case_ignored() {
        let (_d, s) = store();
        let r = s.root("user-documents", &VPath::root()).unwrap();
        s.replace_folder(
            r.id,
            &VPath::root(),
            &[file("Café Budget.ods"), dir("Uni"), file("a.txt")],
        )
        .unwrap();
        s.replace_folder(
            r.id,
            &vp("/Uni"),
            &[
                file("budget-2026.pdf"),
                file("x*y?.md"),
                file("xay1.md"),
                file("abc[1].txt"),
                file("abc1.txt"),
            ],
        )
        .unwrap();
        assert_eq!(
            found(&s, &[r.id], "budget"),
            vec!["Café Budget.ods", "Uni/budget-2026.pdf"]
        );
        assert_eq!(found(&s, &[r.id], "cafe"), vec!["Café Budget.ods"]);
        assert_eq!(found(&s, &[r.id], "UN"), vec!["Uni"], "short needles scan");
        assert_eq!(
            found(&s, &[r.id], "x*y?"),
            vec!["Uni/x*y?.md"],
            "glob characters are literal"
        );
        assert_eq!(
            found(&s, &[r.id], "c[1]"),
            vec!["Uni/abc[1].txt"],
            "brackets are literal"
        );
        assert!(found(&s, &[], "budget").is_empty());
        assert!(s.integrity_ok());
    }

    fn scanned(s: &IndexStore, root: i64, below: &VPath, literal: &str) -> Vec<String> {
        scanned_past(s, root, below, literal, usize::MAX)
    }

    fn scanned_past(
        s: &IndexStore,
        root: i64,
        below: &VPath,
        literal: &str,
        wide_after: usize,
    ) -> Vec<String> {
        let mut out = Vec::new();
        s.names_each(root, below, literal, wide_after, |_, parent, name| {
            out.push(format!(
                "{}/{}",
                String::from_utf8_lossy(parent),
                String::from_utf8_lossy(name)
            ));
            true
        })
        .unwrap();
        out.sort();
        out
    }

    fn tree() -> (tempfile::TempDir, IndexStore, i64) {
        let (d, s) = store();
        let r = s.root("l", &VPath::root()).unwrap();
        let other = s.root("other", &VPath::root()).unwrap();
        s.replace_folder(
            r.id,
            &VPath::root(),
            &[
                dir("Uni"),
                dir("Uni-old"),
                dir("Uni.bak"),
                dir("Unix"),
                file("notes.txt"),
            ],
        )
        .unwrap();
        s.replace_folder(r.id, &vp("/Uni"), &[file("thesis.txt"), dir("Deep")])
            .unwrap();
        s.replace_folder(r.id, &vp("/Uni/Deep"), &[file("deep notes.md")])
            .unwrap();
        s.replace_folder(r.id, &vp("/Uni-old"), &[file("old notes.txt")])
            .unwrap();
        s.replace_folder(r.id, &vp("/Uni.bak"), &[file("bak notes.txt")])
            .unwrap();
        s.replace_folder(r.id, &vp("/Unix"), &[file("unix notes.txt")])
            .unwrap();
        s.replace_folder(other.id, &VPath::root(), &[dir("Uni"), file("other notes.txt")])
            .unwrap();
        s.replace_folder(other.id, &vp("/Uni"), &[file("other thesis.txt")])
            .unwrap();
        (d, s, r.id)
    }

    #[test]
    fn a_name_scan_gives_every_name_of_the_root_and_none_of_another() {
        let (_d, s, root) = tree();
        assert_eq!(
            scanned(&s, root, &VPath::root(), ""),
            [
                "/Uni",
                "/Uni-old",
                "/Uni.bak",
                "/Unix",
                "/notes.txt",
                "Uni-old/old notes.txt",
                "Uni.bak/bak notes.txt",
                "Uni/Deep",
                "Uni/Deep/deep notes.md",
                "Uni/thesis.txt",
                "Unix/unix notes.txt",
            ]
        );
    }

    #[test]
    fn a_name_scan_below_a_folder_leaves_out_folders_that_only_start_alike() {
        let (_d, s, root) = tree();
        let below = ["Uni/Deep", "Uni/Deep/deep notes.md", "Uni/thesis.txt"];
        assert_eq!(scanned(&s, root, &vp("/Uni"), ""), below);
        assert_eq!(
            scanned(&s, root, &vp("/Uni"), "no"),
            below,
            "a short literal scans"
        );
        assert_eq!(
            scanned(&s, root, &vp("/Uni"), "notes"),
            ["Uni/Deep/deep notes.md"]
        );
        assert_eq!(
            scanned(&s, root, &vp("/Uni/Deep"), ""),
            ["Uni/Deep/deep notes.md"]
        );
        assert!(scanned(&s, root, &vp("/Un"), "").is_empty());
    }

    #[test]
    fn a_literal_of_three_letters_narrows_the_scan_to_names_that_hold_it() {
        let (_d, s, root) = tree();
        assert_eq!(
            scanned(&s, root, &VPath::root(), "NOTES"),
            [
                "/notes.txt",
                "Uni-old/old notes.txt",
                "Uni.bak/bak notes.txt",
                "Uni/Deep/deep notes.md",
                "Unix/unix notes.txt",
            ]
        );
        assert_eq!(
            scanned(&s, root, &VPath::root(), " uni "),
            ["/Uni", "/Uni-old", "/Uni.bak", "/Unix", "Unix/unix notes.txt"]
        );
        assert_eq!(scanned(&s, root, &VPath::root(), "un").len(), 11);
        assert!(scanned(&s, root, &VPath::root(), "nowhere").is_empty());
    }

    #[test]
    #[allow(clippy::significant_drop_tightening)]
    fn the_name_scan_reads_only_the_name_index() {
        let (_d, s, _) = tree();
        let conn = s.lock();
        for (below, args) in [(VPath::root(), 1), (vp("/Uni"), 3)] {
            let plan: Vec<String> = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {}", names_sql(&below)))
                .unwrap()
                .query_map(rusqlite::params_from_iter(0..args), |row| row.get(3))
                .unwrap()
                .map(|detail| detail.unwrap())
                .collect();
            assert_eq!(plan.len(), 1, "{plan:?}");
            assert!(plan[0].contains("USING COVERING INDEX"), "{plan:?}");
        }
    }

    #[test]
    fn a_name_scan_ends_when_told_to() {
        let (_d, s, root) = tree();
        for (literal, wide_after) in [("", usize::MAX), ("notes", usize::MAX), ("notes", 0), ("uni", 3)] {
            for end in [1, 2, 4] {
                let mut seen = 0;
                s.names_each(root, &VPath::root(), literal, wide_after, |_, _, _| {
                    seen += 1;
                    seen < end
                })
                .unwrap();
                assert_eq!(seen, end, "{literal:?} {wide_after}");
            }
        }
    }

    #[test]
    fn a_literal_too_many_names_hold_ends_in_the_scan_and_gives_each_name_once() {
        let (_d, s, root) = tree();
        let all = scanned(&s, root, &VPath::root(), "");
        let holding = scanned(&s, root, &VPath::root(), "uni");
        assert_eq!(holding.len(), 5);
        assert!(all.len() > holding.len());
        assert_eq!(scanned_past(&s, root, &VPath::root(), "uni", 6), holding);
        for wide_after in 0..6 {
            assert_eq!(
                scanned_past(&s, root, &VPath::root(), "uni", wide_after),
                all,
                "{wide_after}"
            );
        }
        let below = scanned(&s, root, &vp("/Uni"), "");
        assert_eq!(below.len(), 3);
        assert_eq!(scanned_past(&s, root, &vp("/Uni"), "uni", 4), below);
        assert_eq!(
            scanned_past(&s, root, &vp("/Unix"), "uni", 6),
            ["Unix/unix notes.txt"]
        );
    }

    #[test]
    fn names_of_other_roots_that_hold_the_literal_count_as_well() {
        let (_d, s, root) = tree();
        let other = s.root("other", &VPath::root()).unwrap().id;
        assert_ne!(other, root);
        assert_eq!(scanned(&s, root, &VPath::root(), "uni").len(), 5);
        assert_eq!(scanned_past(&s, other, &VPath::root(), "uni", 6), ["/Uni"]);
        assert_eq!(
            scanned_past(&s, other, &VPath::root(), "uni", 5),
            ["/Uni", "/other notes.txt", "Uni/other thesis.txt"]
        );
    }

    #[test]
    fn a_literal_counts_as_wide_past_an_eighth_of_the_roots_names() {
        assert_eq!(wide_after(0), 0);
        assert_eq!(wide_after(7), 0);
        assert_eq!(wide_after(8), 1);
        assert_eq!(wide_after(100_000), 12_500);
        assert_eq!(wide_after(-1), 0);
    }

    #[test]
    #[allow(clippy::significant_drop_tightening)]
    fn a_scan_by_literal_asks_the_trigram_table_first() {
        let (_d, s, _) = tree();
        let conn = s.lock();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {HOLDING_SQL}"))
            .unwrap()
            .query_map(rusqlite::params!["*notes*"], |row| row.get(3))
            .unwrap()
            .map(|detail| detail.unwrap())
            .collect();
        assert_eq!(plan.len(), 2, "{plan:?}");
        assert!(plan[0].contains("f VIRTUAL TABLE"), "{plan:?}");
        assert!(plan[1].contains("n USING INTEGER PRIMARY KEY"), "{plan:?}");
    }

    #[test]
    fn entries_come_back_whole_under_their_ids() {
        let (_d, s, root) = tree();
        let mut ids = BTreeMap::new();
        s.names_each(root, &VPath::root(), "", usize::MAX, |id, _, name| {
            ids.insert(String::from_utf8_lossy(name).into_owned(), id);
            true
        })
        .unwrap();
        let (thesis, deep) = (ids["thesis.txt"], ids["Deep"]);
        let got = s.entries(&[thesis, deep, i64::MAX]).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[&thesis].root, root);
        assert_eq!(got[&thesis].folder, vp("/Uni"));
        assert_eq!(got[&thesis].entry, file("thesis.txt"));
        assert_eq!(got[&deep].folder, vp("/Uni"));
        assert_eq!(got[&deep].entry, dir("Deep"));
        assert!(s.entries(&[]).unwrap().is_empty());
    }

    #[test]
    fn replacing_a_folder_keeps_only_what_it_lists_and_drops_vanished_subtrees() {
        let (_d, s) = store();
        let r = s.root("l", &VPath::root()).unwrap();
        s.replace_folder(
            r.id,
            &VPath::root(),
            &[dir("Old"), file("keep.txt"), file("gone.txt")],
        )
        .unwrap();
        s.replace_folder(r.id, &vp("/Old"), &[dir("Deep"), file("old-note.txt")])
            .unwrap();
        s.replace_folder(r.id, &vp("/Old/Deep"), &[file("deep-note.txt")])
            .unwrap();
        s.replace_folder(r.id, &vp("/Older"), &[file("older-note.txt")])
            .unwrap();
        s.replace_folder(r.id, &VPath::root(), &[file("keep.txt"), file("new.txt")])
            .unwrap();
        assert_eq!(
            found(&s, &[r.id], "note"),
            vec!["Older/older-note.txt"],
            "a sibling with a longer name survives"
        );
        assert_eq!(
            found(&s, &[r.id], ".txt"),
            vec!["Older/older-note.txt", "keep.txt", "new.txt"]
        );
        assert_eq!(s.children(r.id, &VPath::root()).unwrap().len(), 2);
        assert!(s.integrity_ok());
    }

    #[test]
    fn a_folder_turned_file_loses_its_subtree() {
        let (_d, s) = store();
        let r = s.root("l", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[dir("x")]).unwrap();
        s.replace_folder(r.id, &vp("/x"), &[file("inside.txt")]).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[file("x")]).unwrap();
        assert!(found(&s, &[r.id], "inside").is_empty());
        assert_eq!(found(&s, &[r.id], "x"), vec!["x"]);
    }

    #[test]
    fn roots_are_kept_apart_and_removable() {
        let (_d, s) = store();
        let a = s.root("a", &VPath::root()).unwrap();
        let b = s.root("b", &VPath::root()).unwrap();
        assert_eq!(
            s.root("a", &VPath::root()).unwrap().id,
            a.id,
            "the same root twice is one root"
        );
        s.replace_folder(a.id, &VPath::root(), &[file("note-a")]).unwrap();
        s.replace_folder(b.id, &VPath::root(), &[file("note-b")]).unwrap();
        assert_eq!(found(&s, &[a.id], "note"), vec!["note-a"]);
        assert_eq!(found(&s, &[a.id, b.id], "note"), vec!["note-a", "note-b"]);
        s.remove_root(a.id).unwrap();
        assert_eq!(found(&s, &[a.id, b.id], "note"), vec!["note-b"]);
        assert_eq!(s.roots().unwrap().len(), 1);
    }

    #[test]
    fn passes_track_checked_folders_and_only_restart_once_done() {
        let (_d, s) = store();
        let r = s.root("l", &VPath::root()).unwrap();
        assert_eq!(
            s.begin_pass(r.id).unwrap(),
            1,
            "nothing checked yet: the first pass goes on"
        );
        s.replace_folder(r.id, &VPath::root(), &[dir("a"), dir("b")])
            .unwrap();
        s.mark_checked(r.id, &VPath::root(), &VPath::root(), 1, Some(b"v1"))
            .unwrap();
        let todo: Vec<String> = s
            .pending_folders(r.id, 1, 10)
            .unwrap()
            .iter()
            .map(|f| f.path.display())
            .collect();
        assert_eq!(todo, vec!["a", "b"]);
        s.mark_checked(r.id, &VPath::root(), &vp("/a"), 1, Some(b"va"))
            .unwrap();
        assert_eq!(s.begin_pass(r.id).unwrap(), 1, "an unfinished pass resumes");
        let todo = s.pending_folders(r.id, 1, 10).unwrap();
        assert_eq!(todo.len(), 1);
        assert_eq!(todo[0].path.display(), "b");
        s.mark_checked(r.id, &VPath::root(), &vp("/b"), 1, None).unwrap();
        assert_eq!(
            s.begin_pass(r.id).unwrap(),
            2,
            "a finished pass starts the next one"
        );
        let (root, checked) = s.root_folder(r.id).unwrap();
        assert_eq!((root.version.as_deref(), checked), (Some(&b"v1"[..]), 1));
        let again: Vec<(String, Option<Vec<u8>>)> = s
            .pending_folders(r.id, 2, 10)
            .unwrap()
            .into_iter()
            .map(|f| (f.path.display(), f.version))
            .collect();
        assert_eq!(
            again,
            vec![("a".to_owned(), Some(b"va".to_vec())), ("b".to_owned(), None)]
        );
    }

    #[test]
    fn a_damaged_or_older_index_is_rebuilt_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("names.db");
        {
            let s = IndexStore::open(&path).unwrap();
            let r = s.root("l", &VPath::root()).unwrap();
            s.replace_folder(r.id, &VPath::root(), &[file("kept")]).unwrap();
        }
        let s = IndexStore::open(&path).unwrap();
        assert_eq!(s.roots().unwrap().len(), 1, "a sound index is reopened as it is");
        drop(s);
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        assert!(
            IndexStore::open(&path).unwrap().roots().unwrap().is_empty(),
            "another schema is rebuilt"
        );
        let s = IndexStore::open(&path).unwrap();
        let r = s.root("l", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[file("kept")]).unwrap();
        drop(s);
        std::fs::write(&path, b"this is not a database at all, not even close........").unwrap();
        for suffix in ["-wal", "-shm"] {
            std::fs::remove_file(dir.path().join(format!("names.db{suffix}"))).ok();
        }
        let s = IndexStore::open(&path).unwrap();
        assert!(s.roots().unwrap().is_empty(), "garbage is replaced");
        let r = s.root("l", &VPath::root()).unwrap();
        s.replace_folder(r.id, &VPath::root(), &[file("fresh")]).unwrap();
        assert_eq!(found(&s, &[r.id], "fresh"), vec!["fresh"]);
    }

    #[test]
    fn a_full_disk_reads_as_no_space() {
        let (_d, s) = store();
        let r = s.root("l", &VPath::root()).unwrap();
        s.lock().pragma_update(None, "max_page_count", 40).unwrap();
        let names: Vec<Entry> = (0..20_000)
            .map(|i| file(&format!("file-{i:05}-with-a-long-name.txt")))
            .collect();
        let err = s.replace_folder(r.id, &VPath::root(), &names).unwrap_err();
        assert_eq!(err.kind, ErrorKind::NoSpace);
        assert!(
            found(&s, &[r.id], "file-00001").is_empty(),
            "a failed folder leaves nothing half written"
        );
    }
}
