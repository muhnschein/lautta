// SPDX-License-Identifier: LGPL-2.1-or-later

mod copying;

pub use copying::{weigh, Watch, Weight};

use crate::db::Db;
use crate::error::{Error, ErrorKind, Result};
use crate::ops::names::numbered;
use crate::provider::local::copy::Stop;
use crate::provider::local::restoring_sibling;
use crate::room::{Claim, Need, Room, PHONE};
use crate::sys;
use crate::uri::Uri;
use copying::{copy_tree, look, Look};
use rusqlite::params;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_RETENTION_DAYS: u32 = 30;
const PARTIAL_PREFIX: &str = ".lautta-partial-";
const SECS_PER_DAY: i64 = 86_400;
const NAME_ATTEMPTS: usize = 8;
const RESTORE_NAME_TRIES: u32 = 1000;
const ITEM_COLUMNS: &str = "id, original_uri, trashed_at, stored_name, is_dir, size";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashItem {
    pub id: i64,
    pub original_uri: Uri,
    pub trashed_at: i64,
    pub stored_name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub dir: PathBuf,
}

impl TrashItem {
    #[must_use]
    pub fn stored_path(&self) -> PathBuf {
        self.dir.join(&self.stored_name)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Moved<T> {
    Done(T),
    NeedsCopy,
}

#[derive(Default)]
struct Underway {
    partials: HashSet<PathBuf>,
    restoring: HashSet<i64>,
    leaving: HashSet<PathBuf>,
}

type RenameFn = fn(&Path, &Path) -> Result<()>;
type SyncFn = Arc<dyn Fn(&Path) -> Result<()> + Send + Sync>;
type StatFn = fn(&Path) -> std::io::Result<sys::FileStat>;

#[derive(Clone)]
pub struct Trash {
    dir: PathBuf,
    db: Db,
    turn: Arc<Mutex<()>>,
    underway: Arc<Mutex<Underway>>,
    rename: RenameFn,
    room: Room,
    sync: SyncFn,
    stat: StatFn,
}

crate::opaque_debug!(Trash);

#[must_use]
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn unique_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{ms:013x}-{:x}-{n:x}", std::process::id())
}

pub struct Space {
    room: Room,
    dir: PathBuf,
}

crate::opaque_debug!(Space);

impl Space {
    fn look(&self) -> Result<(u64, u64)> {
        self.room.space(std::fs::File::open(&self.dir)?.as_fd())
    }

    pub fn may_fit(&self, bytes: u64) -> Result<bool> {
        let dir = std::fs::File::open(&self.dir)?;
        self.room
            .may_fit(PHONE, dir.as_fd(), Need::until_the_original_goes(bytes))
    }

    pub async fn try_claim(&self, bytes: u64) -> Result<Option<Arc<Claim>>> {
        let need = Need::until_the_original_goes(bytes);
        self.room.try_claim(PHONE, need, || async { self.look() }).await
    }

    pub async fn claim(&self, bytes: u64) -> Result<Arc<Claim>> {
        let need = Need::until_the_original_goes(bytes);
        self.room.claim(PHONE, need, || async { self.look() }).await
    }
}

fn nearest_folder(path: &Path) -> &Path {
    path.ancestors().skip(1).find(|dir| dir.is_dir()).unwrap_or(path)
}

fn is_real_dir(path: &Path) -> bool {
    sys::stat(path, false).is_ok_and(|st| st.is_dir())
}

fn exists(path: &Path) -> bool {
    sys::stat(path, false).is_ok()
}

impl Trash {
    #[must_use]
    pub fn new(dir: PathBuf, db: Db) -> Self {
        Self {
            dir,
            db,
            turn: Arc::default(),
            underway: Arc::default(),
            rename: move_without_replace,
            room: Room::default(),
            sync: Arc::new(|path| Ok(sys::sync_entry(path)?)),
            stat: |path| sys::stat(path, false),
        }
    }

    #[must_use]
    pub fn sharing(self, room: Room) -> Self {
        Self { room, ..self }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn guard(&self, path: &Path) -> Result<()> {
        if path.starts_with(&self.dir) || self.dir.starts_with(path) {
            return Err(Error::new(
                ErrorKind::InvalidArgument,
                "the trash cannot be moved into itself",
            ));
        }
        Ok(())
    }

    fn underway(&self) -> MutexGuard<'_, Underway> {
        self.underway.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_restoring(&self, id: i64) -> bool {
        self.underway().restoring.contains(&id)
    }

    fn make_dir(&self) -> Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        Ok(())
    }

    fn can_go(&self, path: &Path) -> Result<sys::FileStat> {
        let st = sys::stat(path, false)?;
        self.guard(path)?;
        if self.underway().leaving.contains(path) {
            return Err(being_trashed());
        }
        self.make_dir()?;
        Ok(st)
    }

    pub fn needs_copy(&self, path: &Path) -> Result<bool> {
        self.can_go(path)?;
        let onto_the_folder = (self.rename)(path, &self.dir);
        Ok(onto_the_folder.is_err_and(|e| e.kind == ErrorKind::CrossesDevice))
    }

    pub fn move_in(&self, path: &Path, original_uri: &Uri, size: u64) -> Result<Moved<TrashItem>> {
        let st = self.can_go(path)?;
        let item = self.new_item(original_uri, st.is_dir(), size);
        match self.store(item, &|to| (self.rename)(path, to)) {
            Err(e) if e.kind == ErrorKind::CrossesDevice => Ok(Moved::NeedsCopy),
            stored => stored.map(Moved::Done),
        }
    }

    fn ensure_room(&self, bytes: u64) -> Result<()> {
        self.make_dir()?;
        self.room
            .ensure_free(std::fs::File::open(&self.dir)?.as_fd(), bytes)
    }

    pub fn space(&self) -> Result<Space> {
        self.make_dir()?;
        Ok(self.space_in(&self.dir))
    }

    #[must_use]
    pub fn space_at(&self, dest: &Path) -> Space {
        self.space_in(nearest_folder(dest))
    }

    fn space_in(&self, dir: &Path) -> Space {
        Space {
            room: self.room.clone(),
            dir: dir.to_owned(),
        }
    }

    pub fn copy_in(&self, path: &Path, original_uri: &Uri, watch: &Watch) -> Result<CopiedIn> {
        let st = sys::stat(path, false)?;
        self.guard(path)?;
        if !path.parent().is_some_and(sys::can_change) {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the folder of the item cannot be changed",
            ));
        }
        let leaving = Leaving::new(self, path)?;
        let look = look(path, &watch.stop)?;
        let bytes = look.bytes;
        self.ensure_room(bytes)?;
        let partial = Partial::new(self, self.dir.join(unique_name(PARTIAL_PREFIX)));
        copy_tree(path, &partial.path, bytes, watch)?;
        (self.sync)(&partial.path)?;
        Ok(CopiedIn {
            item: self.new_item(original_uri, st.is_dir(), bytes),
            look,
            leaving,
            partial,
            stop: Arc::clone(&watch.stop),
        })
    }

    fn new_item(&self, original_uri: &Uri, is_dir: bool, bytes: u64) -> TrashItem {
        TrashItem {
            id: 0,
            original_uri: original_uri.clone(),
            trashed_at: now_secs(),
            size: Some(bytes),
            stored_name: String::new(),
            is_dir,
            dir: self.dir.clone(),
        }
    }

    fn store(&self, mut item: TrashItem, place: &dyn Fn(&Path) -> Result<()>) -> Result<TrashItem> {
        let _turn = self.turn();
        for _ in 0..NAME_ATTEMPTS {
            item.stored_name = unique_name("");
            let id = self.insert_row(&item)?;
            match place(&item.stored_path()) {
                Ok(()) => return Ok(TrashItem { id, ..item }),
                Err(e) => {
                    self.delete_row(id).ok();
                    if e.kind != ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
            }
        }
        Err(Error::new(ErrorKind::Internal, "no unique trash name"))
    }

    fn insert_row(&self, item: &TrashItem) -> Result<i64> {
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO trash_items(original_uri, trashed_at, stored_name, is_dir, size) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                item.original_uri.to_string(),
                item.trashed_at,
                item.stored_name,
                item.is_dir,
                item.size.and_then(|s| i64::try_from(s).ok()),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn list(&self) -> Result<Vec<TrashItem>> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM trash_items ORDER BY trashed_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map([], row_to_raw)?;
        let mut out = Vec::new();
        for raw in rows {
            match raw?.into_item(self) {
                Ok(item) => out.push(item),
                Err(e) => log::warn!("skipping unreadable trash row: {e}"),
            }
        }
        Ok(out)
    }

    #[must_use]
    pub fn holds_something(&self) -> bool {
        self.list().is_ok_and(|items| !items.is_empty())
    }

    pub fn get(&self, id: i64) -> Result<TrashItem> {
        let conn = self.db.lock();
        let raw = conn
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM trash_items WHERE id = ?1"),
                params![id],
                row_to_raw,
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Error::new(ErrorKind::NotFound, "no such trash item"),
                other => other.into(),
            })?;
        drop(conn);
        raw.into_item(self)
    }

    fn delete_row(&self, id: i64) -> Result<()> {
        self.db
            .lock()
            .execute("DELETE FROM trash_items WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn move_back(&self, id: i64, resolve: &dyn Fn(&Uri) -> Option<PathBuf>) -> Result<Moved<PathBuf>> {
        let _turn = self.turn();
        let (item, dest) = self.way_back(id, resolve)?;
        let stored = item.stored_path();
        match place_beside(&dest, item.is_dir, &|to| (self.rename)(&stored, to)) {
            Err(e) if e.kind == ErrorKind::CrossesDevice => Ok(Moved::NeedsCopy),
            Err(e) => Err(e),
            Ok(at) => {
                self.delete_row(id)?;
                Ok(Moved::Done(at))
            }
        }
    }

    pub fn copy_back(
        &self,
        id: i64,
        resolve: &dyn Fn(&Uri) -> Option<PathBuf>,
        watch: &Watch,
    ) -> Result<CopiedBack> {
        let (restoring, item, dest) = {
            let _turn = self.turn();
            let (item, dest) = self.way_back(id, resolve)?;
            (Restoring::new(self, id), item, dest)
        };
        let stored = item.stored_path();
        let bytes = weigh(&stored, &watch.stop)?.bytes;
        let into = std::fs::File::open(dest.parent().unwrap_or(&dest))?;
        self.room.ensure_free(into.as_fd(), bytes)?;
        let partial = Partial::new(self, restoring_sibling(&dest));
        copy_tree(&stored, &partial.path, bytes, watch)?;
        (self.sync)(&partial.path)?;
        Ok(CopiedBack {
            item,
            dest,
            partial,
            restoring,
            stop: Arc::clone(&watch.stop),
        })
    }

    fn way_back(&self, id: i64, resolve: &dyn Fn(&Uri) -> Option<PathBuf>) -> Result<(TrashItem, PathBuf)> {
        if self.is_restoring(id) {
            return Err(being_restored());
        }
        let item = self.get(id)?;
        let dest = resolve(&item.original_uri)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "the original location is not available"))?;
        if self.is_gone(&item.stored_path())? {
            self.delete_row(id)?;
            return Err(Error::new(ErrorKind::NotFound, "the trashed item is gone"));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok((item, dest))
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        let _turn = self.turn();
        if self.is_restoring(id) {
            return Err(being_restored());
        }
        self.delete_unlocked(id)
    }

    fn delete_unlocked(&self, id: i64) -> Result<()> {
        let item = self.get(id)?;
        remove_stored(&item.stored_path())?;
        self.room.look_again();
        self.delete_row(id)
    }

    pub fn empty(&self, keep: &HashSet<i64>) -> Result<usize> {
        let _turn = self.turn();
        let removed = self.delete_all(&self.list()?, keep);
        let mut known: HashSet<PathBuf> = self.list()?.iter().map(TrashItem::stored_path).collect();
        known.extend(self.underway().partials.iter().cloned());
        remove_strays(&self.dir, &known)?;
        removed
    }

    pub fn purge_before(&self, cutoff: i64, keep: &HashSet<i64>) -> Result<usize> {
        let _turn = self.turn();
        let mut old = self.list()?;
        old.retain(|i| i.trashed_at < cutoff);
        self.delete_all(&old, keep)
    }

    fn delete_all(&self, items: &[TrashItem], keep: &HashSet<i64>) -> Result<usize> {
        let mut first_error = None;
        let mut removed = 0_usize;
        let stays = |id: &i64| keep.contains(id) || self.is_restoring(*id);
        for item in items.iter().filter(|i| !stays(&i.id)) {
            match self.delete_unlocked(item.id) {
                Ok(()) => removed = removed.saturating_add(1),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        first_error.map_or(Ok(removed), Err)
    }

    pub fn purge_older_than(&self, days: u32) -> Result<usize> {
        self.purge_before(
            now_secs().saturating_sub(i64::from(days).saturating_mul(SECS_PER_DAY)),
            &HashSet::new(),
        )
    }

    pub fn purge_expired(&self) -> Result<usize> {
        self.purge_older_than(DEFAULT_RETENTION_DAYS)
    }

    pub fn total_size(&self) -> Result<u64> {
        Ok(self.list()?.iter().filter_map(|i| i.size).sum())
    }

    pub fn tidy(&self) -> Result<()> {
        let _turn = self.turn();
        remove_partials(&self.dir, &self.underway().partials)?;
        for item in self.list()? {
            match self.is_gone(&item.stored_path()) {
                Ok(true) => self.delete_row(item.id)?,
                Ok(false) => {}
                Err(e) => log::warn!("a trash item could not be checked: {e}"),
            }
        }
        Ok(())
    }

    fn is_gone(&self, stored: &Path) -> Result<bool> {
        match (self.stat)(stored) {
            Ok(_) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e.into()),
        }
    }
}

pub(crate) fn being_restored() -> Error {
    Error::new(ErrorKind::Locked, "the item is being restored")
}

fn being_trashed() -> Error {
    Error::new(ErrorKind::Locked, "the item is being moved to the trash")
}

struct Leaving {
    trash: Trash,
    from: PathBuf,
}

impl Leaving {
    fn new(trash: &Trash, from: &Path) -> Result<Self> {
        if !trash.underway().leaving.insert(from.to_owned()) {
            return Err(being_trashed());
        }
        Ok(Self {
            trash: trash.clone(),
            from: from.to_owned(),
        })
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.trash.underway().leaving.remove(&self.from);
    }
}

struct Partial {
    trash: Trash,
    path: PathBuf,
}

impl Partial {
    fn new(trash: &Trash, path: PathBuf) -> Self {
        trash.underway().partials.insert(path.clone());
        Self {
            trash: trash.clone(),
            path,
        }
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if let Err(e) = remove_stored(&self.path) {
            log::warn!("a half-made copy stays: {e}");
        }
        self.trash.underway().partials.remove(&self.path);
    }
}

struct Restoring {
    trash: Trash,
    id: i64,
}

impl Restoring {
    fn new(trash: &Trash, id: i64) -> Self {
        trash.underway().restoring.insert(id);
        Self {
            trash: trash.clone(),
            id,
        }
    }
}

impl Drop for Restoring {
    fn drop(&mut self) {
        self.trash.underway().restoring.remove(&self.id);
    }
}

pub struct CopiedIn {
    item: TrashItem,
    look: Look,
    leaving: Leaving,
    partial: Partial,
    stop: Arc<Stop>,
}

crate::opaque_debug!(CopiedIn);

impl CopiedIn {
    pub fn finish(self) -> Result<TrashItem> {
        let trash = &self.partial.trash;
        let item = trash.store(self.item, &|to| move_without_replace(&self.partial.path, to))?;
        let stored = item.stored_path();
        let from = &self.leaving.from;
        let safe = (trash.sync)(&stored).and_then(|()| {
            let same = look(from, &self.stop)? == self.look;
            same.then_some(())
                .ok_or_else(|| Error::new(ErrorKind::Locked, "the item changed meanwhile"))
        });
        if let Err(e) = safe {
            let _turn = trash.turn();
            remove_tree(&stored).ok();
            trash.delete_row(item.id).ok();
            return Err(e);
        }
        remove_tree(from)?;
        Ok(item)
    }
}

pub struct CopiedBack {
    item: TrashItem,
    dest: PathBuf,
    partial: Partial,
    restoring: Restoring,
    stop: Arc<Stop>,
}

crate::opaque_debug!(CopiedBack);

impl CopiedBack {
    pub fn finish(self) -> Result<PathBuf> {
        let trash = &self.restoring.trash;
        let at = place_beside(&self.dest, self.item.is_dir, &|to| {
            move_without_replace(&self.partial.path, to)
        })?;
        let safe = (trash.sync)(&at).and_then(|()| Ok(self.stop.check()?));
        if let Err(e) = safe {
            remove_tree(&at).ok();
            return Err(e);
        }
        trash.delete_row(self.item.id)?;
        if let Err(e) = remove_stored(&self.item.stored_path()) {
            log::warn!("a restored trash item stays in the trash folder: {e}");
        }
        Ok(at)
    }
}

fn place_beside(dest: &Path, is_dir: bool, place: &dyn Fn(&Path) -> Result<()>) -> Result<PathBuf> {
    match place(dest) {
        Err(e) if e.kind == ErrorKind::AlreadyExists => {}
        placed => return placed.map(|()| dest.to_owned()),
    }
    let (Some(parent), Some(name)) = (dest.parent(), dest.file_name()) else {
        return Err(Error::kind(ErrorKind::AlreadyExists));
    };
    for n in 2..RESTORE_NAME_TRIES {
        let candidate = parent.join(OsStr::from_bytes(&numbered(name.as_bytes(), n, is_dir)));
        match place(&candidate) {
            Err(e) if e.kind == ErrorKind::AlreadyExists => {}
            placed => return placed.map(|()| candidate),
        }
    }
    Err(Error::new(ErrorKind::AlreadyExists, "no free name to restore to"))
}

fn remove_partials(dir: &Path, underway: &HashSet<PathBuf>) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry
            .file_name()
            .as_bytes()
            .starts_with(PARTIAL_PREFIX.as_bytes())
            && !underway.contains(&path)
        {
            remove_stored(&path)?;
        }
    }
    Ok(())
}

fn remove_strays(dir: &Path, known: &HashSet<PathBuf>) -> Result<()> {
    if !is_real_dir(dir) {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if !known.contains(&path) {
            remove_stored(&path)?;
        }
    }
    Ok(())
}

struct RawRow {
    id: i64,
    uri: String,
    trashed_at: i64,
    stored_name: String,
    is_dir: bool,
    size: Option<i64>,
}

impl RawRow {
    fn into_item(self, trash: &Trash) -> Result<TrashItem> {
        Ok(TrashItem {
            id: self.id,
            original_uri: Uri::parse(&self.uri)?,
            trashed_at: self.trashed_at,
            stored_name: self.stored_name,
            is_dir: self.is_dir,
            size: self.size.and_then(|s| u64::try_from(s).ok()),
            dir: trash.dir.clone(),
        })
    }
}

fn row_to_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok(RawRow {
        id: r.get(0)?,
        uri: r.get(1)?,
        trashed_at: r.get(2)?,
        stored_name: r.get(3)?,
        is_dir: r.get(4)?,
        size: r.get(5)?,
    })
}

fn move_without_replace(from: &Path, to: &Path) -> Result<()> {
    move_without_replace_with(from, to, sys::rename_noreplace)
}

fn move_without_replace_with(
    from: &Path,
    to: &Path,
    noreplace: fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    match noreplace(from, to) {
        Ok(()) => Ok(()),
        Err(e) if sys::is_flag_unsupported(&e) => {
            if exists(to) {
                return Err(Error::kind(ErrorKind::AlreadyExists));
            }
            std::fs::rename(from, to).map_err(Into::into)
        }
        Err(e) => Err(e.into()),
    }
}

fn remove_stored(path: &Path) -> Result<()> {
    remove_stored_with(path, remove_tree)
}

fn remove_stored_with(path: &Path, remove: fn(&Path) -> Result<()>) -> Result<()> {
    match remove(path) {
        Err(e) if e.kind == ErrorKind::PermissionDenied => {
            open_up(path)?;
            remove(path)
        }
        other => other,
    }
}

fn open_up(path: &Path) -> Result<()> {
    let st = sys::stat(path, false)?;
    if !st.is_dir() {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(st.permissions() | 0o700))?;
    for entry in std::fs::read_dir(path)? {
        open_up(&entry?.path())?;
    }
    Ok(())
}

pub fn remove_tree(path: &Path) -> Result<()> {
    let st = match sys::stat(path, false) {
        Ok(st) => st,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if st.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
