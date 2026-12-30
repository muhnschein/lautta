// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::db::Db;
use crate::entry::{system_time_to_ms, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::paths::AppPaths;
use crate::provider::{no_progress, Lane, Provider, ReadOptions};
use crate::room::Room;
use crate::transfer::clock::Clock;
use crate::uri::Uri;
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub const EXPIRY_MS: i64 = 24 * 60 * 60 * 1000;

pub type WorkingCopyId = i64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopy {
    pub id: WorkingCopyId,
    pub remote: Uri,
    pub local_path: PathBuf,
    pub local_size: u64,
    pub local_mtime_ms: i64,
    pub fetched_ms: i64,
}

#[must_use]
pub fn locally_changed(c: &WorkingCopy, size: u64, mtime_ms: i64) -> bool {
    c.local_mtime_ms != mtime_ms || c.local_size != size
}

#[must_use]
pub fn is_expired(c: &WorkingCopy, changed: bool, now_ms: i64) -> bool {
    !changed && now_ms.saturating_sub(c.fetched_ms) >= EXPIRY_MS
}

#[derive(Clone)]
pub struct WorkingCopies {
    db: Db,
    paths: AppPaths,
    clock: Arc<dyn Clock>,
    opening: Opening,
    room: Room,
}

crate::opaque_debug!(WorkingCopies);

#[derive(Clone, Default)]
struct Opening(Arc<Mutex<HashMap<String, Queue>>>);

struct Queue {
    slot: Arc<tokio::sync::Mutex<Option<WorkingCopy>>>,
    users: usize,
}

struct Turn {
    opening: Opening,
    key: String,
    slot: Arc<tokio::sync::Mutex<Option<WorkingCopy>>>,
}

impl Opening {
    fn map(&self) -> MutexGuard<'_, HashMap<String, Queue>> {
        match self.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn join(&self, key: String) -> Turn {
        let mut map = self.map();
        let q = map.entry(key.clone()).or_insert_with(|| Queue {
            slot: Arc::default(),
            users: 0,
        });
        q.users = q.users.saturating_add(1);
        Turn {
            opening: self.clone(),
            key,
            slot: Arc::clone(&q.slot),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut map = self.opening.map();
        if let Some(q) = map.get_mut(&self.key) {
            q.users = q.users.saturating_sub(1);
            if q.users == 0 {
                map.remove(&self.key);
            }
        }
    }
}

type Cancel<'a> = std::pin::Pin<&'a mut (dyn Future<Output = ()> + Send)>;

async fn until<T>(cancel: Cancel<'_>, work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel => Err(Error::kind(ErrorKind::Canceled)),
        done = work => done,
    }
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
}

pub fn local_stamp(path: &Path) -> Result<(u64, i64)> {
    let m = std::fs::metadata(path)?;
    let ms = m.modified().map_or(0, system_time_to_ms);
    Ok((m.len(), ms))
}

fn refresh_path(file: &Path) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(file.file_name().unwrap_or_default());
    name.push(".refresh");
    file.with_file_name(name)
}

fn name_of(remote: &Uri) -> Result<Vec<u8>> {
    remote
        .name()
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "the location root is not a file"))
}

struct Unfinished(Option<PathBuf>);

impl Unfinished {
    fn done(mut self) {
        self.0 = None;
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            std::fs::remove_dir_all(path).ok(); // NOSONAR
        }
    }
}

fn unique_dir(base: &Path, now_ms: i64) -> Result<PathBuf> {
    std::fs::create_dir_all(base)?;
    for n in 0..1000u32 {
        let stamp = u64::try_from(now_ms).unwrap_or(0) ^ (u64::from(n) << 40);
        let dir = base.join(format!("{stamp:x}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::new(ErrorKind::AlreadyExists, "no free working folder"))
}

impl WorkingCopies {
    pub fn new(db: Db, paths: AppPaths, clock: Arc<dyn Clock>) -> Self {
        Self {
            db,
            paths,
            clock,
            opening: Opening::default(),
            room: Room::default(),
        }
    }

    pub async fn open_for_view(&self, provider: &dyn Provider, remote: &Uri) -> Result<WorkingCopy> {
        self.open_for_view_until(provider, remote, std::future::pending())
            .await
    }

    pub async fn open_for_view_until(
        &self,
        provider: &dyn Provider,
        remote: &Uri,
        cancel: impl Future<Output = ()> + Send,
    ) -> Result<WorkingCopy> {
        let cancel = std::pin::pin!(cancel);
        let mut cancel: Cancel<'_> = cancel;
        let turn = self.opening.join(remote.to_string());
        let mut made = until(cancel.as_mut(), async { Ok(turn.slot.lock().await) }).await?;
        if let Some(c) = made.as_ref() {
            return Ok(c.clone());
        }
        let c = self.open_now(provider, remote, cancel.as_mut()).await?;
        *made = Some(c.clone());
        drop(made);
        Ok(c)
    }

    async fn open_now(
        &self,
        provider: &dyn Provider,
        remote: &Uri,
        mut cancel: Cancel<'_>,
    ) -> Result<WorkingCopy> {
        let entry = until(
            cancel.as_mut(),
            provider.stat(&remote.path, true, Lane::Interactive),
        )
        .await?;
        if entry.kind == Kind::Dir {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        let name = name_of(remote)?;
        let now = self.clock.now_ms();
        let base = self.paths.opened_dir();
        let (dir, path, file) = blocking(move || {
            let dir = unique_dir(&base, now)?;
            let path = dir.join(OsStr::from_bytes(&name));
            let file = std::fs::OpenOptions::new() // NOSONAR
                .write(true)
                .create_new(true)
                .open(&path)?;
            Ok((dir, path, file))
        })
        .await?;
        let unfinished = Unfinished(Some(dir));
        let file = self.with_room(file, entry.size.unwrap_or(0)).await?;
        download(provider, remote, file, &path, entry.size, cancel).await?;
        if let Some(unedited) = self.reuse(remote, &path).await? {
            blocking(move || Ok(std::fs::rename(path, unedited.local_path)?)).await?; // NOSONAR
            return self.refetched(unedited.id).await;
        }
        let made = self.insert(remote, &path).await?;
        unfinished.done();
        Ok(made)
    }

    async fn with_room(&self, file: std::fs::File, size: u64) -> Result<std::fs::File> {
        let room = self.room.clone();
        blocking(move || room.ensure(file.as_fd(), size).map(|()| file)).await
    }

    async fn reuse(&self, remote: &Uri, downloaded: &Path) -> Result<Option<WorkingCopy>> {
        let Some(c) = self.find(remote).await? else {
            return Ok(None);
        };
        if c.local_path == downloaded {
            self.delete_row(c.id).await?;
            return Ok(None);
        }
        let (path, stored) = (c.local_path.clone(), c.clone());
        let edited = blocking(move || {
            Ok(match local_stamp(&path) {
                Ok((size, mtime)) => Some(locally_changed(&stored, size, mtime)),
                Err(e) if e.kind == ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            })
        });
        if edited.await? == Some(false) {
            Ok(Some(c))
        } else {
            self.delete_row(c.id).await?;
            Ok(None)
        }
    }

    pub async fn get(&self, id: WorkingCopyId) -> Result<WorkingCopy> {
        let db = self.db.clone();
        blocking(move || {
            query_one(&db.lock(), "WHERE id=?", params![id])?
                .ok_or_else(|| Error::new(ErrorKind::NotFound, "no such working copy"))
        })
        .await
    }

    pub async fn find(&self, remote: &Uri) -> Result<Option<WorkingCopy>> {
        let (db, uri) = (self.db.clone(), remote.to_string());
        blocking(move || query_one(&db.lock(), "WHERE remote_uri=?", params![uri])).await
    }

    pub async fn list(&self) -> Result<Vec<WorkingCopy>> {
        let db = self.db.clone();
        blocking(move || query_all(&db.lock())).await
    }

    pub async fn expire(&self) -> Result<Vec<WorkingCopy>> {
        let now = self.clock.now_ms();
        let mut gone = Vec::new();
        for c in self.list().await? {
            let path = c.local_path.clone();
            let changed = match blocking(move || local_stamp(&path)).await {
                Ok((size, mtime)) => locally_changed(&c, size, mtime),
                Err(_) => false,
            };
            if is_expired(&c, changed, now) {
                self.remove(c.id).await?;
                gone.push(c);
            }
        }
        Ok(gone)
    }

    pub async fn remove(&self, id: WorkingCopyId) -> Result<()> {
        let c = self.get(id).await?;
        self.discard_files(&c.local_path).await;
        self.delete_row(id).await
    }

    async fn discard_files(&self, file: &Path) {
        let (file, root) = (file.to_owned(), self.paths.opened_dir());
        let removed = blocking(move || {
            std::fs::remove_file(refresh_path(&file)).ok(); // NOSONAR
            std::fs::remove_file(&file).ok(); // NOSONAR
            if let Some(dir) = file.parent().filter(|d| d.parent() == Some(root.as_path())) {
                std::fs::remove_dir(dir).ok(); // NOSONAR
            }
            Ok(())
        })
        .await;
        if let Err(e) = removed {
            log::debug!("could not remove working file: {e}");
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn insert(&self, remote: &Uri, local: &Path) -> Result<WorkingCopy> {
        let (db, uri, path) = (self.db.clone(), remote.to_string(), local.to_owned());
        let (size, mtime) = {
            let p = path.clone();
            blocking(move || local_stamp(&p)).await?
        };
        let now = self.clock.now_ms();
        blocking(move || {
            let conn = db.lock();
            conn.execute(
                "INSERT INTO working_copies(remote_uri,local_path,local_size,local_mtime_ms,fetched_ms) \
                 VALUES (?,?,?,?,?)",
                params![
                    uri,
                    path.as_os_str().as_bytes(),
                    i64::try_from(size).unwrap_or(i64::MAX),
                    mtime,
                    now,
                ],
            )?;
            let id = conn.last_insert_rowid();
            query_one(&conn, "WHERE id=?", params![id])?
                .ok_or_else(|| Error::new(ErrorKind::Internal, "row vanished"))
        })
        .await
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn refetched(&self, id: WorkingCopyId) -> Result<WorkingCopy> {
        let c = self.get(id).await?;
        let path = c.local_path.clone();
        let (size, mtime) = blocking(move || local_stamp(&path)).await?;
        let (db, now) = (self.db.clone(), self.clock.now_ms());
        blocking(move || {
            let conn = db.lock();
            conn.execute(
                "UPDATE working_copies SET local_size=?,local_mtime_ms=?,fetched_ms=? WHERE id=?",
                params![i64::try_from(size).unwrap_or(i64::MAX), mtime, now, id],
            )?;
            query_one(&conn, "WHERE id=?", params![id])?
                .ok_or_else(|| Error::new(ErrorKind::Internal, "row vanished"))
        })
        .await
    }

    async fn delete_row(&self, id: WorkingCopyId) -> Result<()> {
        let db = self.db.clone();
        blocking(move || {
            db.lock().execute("DELETE FROM working_copies WHERE id=?", [id])?;
            Ok(())
        })
        .await
    }
}

const COLUMNS: &str = "id,remote_uri,local_path,local_size,local_mtime_ms,fetched_ms";

fn read_row(r: &Row<'_>) -> Result<WorkingCopy> {
    let uri: String = r.get(1)?;
    let path: Vec<u8> = r.get(2)?;
    Ok(WorkingCopy {
        id: r.get(0)?,
        remote: Uri::parse(&uri)?,
        local_path: PathBuf::from(OsString::from_vec(path)),
        local_size: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
        local_mtime_ms: r.get(4)?,
        fetched_ms: r.get(5)?,
    })
}

fn query_one(conn: &Connection, clause: &str, args: impl rusqlite::Params) -> Result<Option<WorkingCopy>> {
    let sql = format!("SELECT {COLUMNS} FROM working_copies {clause}");
    let row = conn.query_row(&sql, args, |r| Ok(read_row(r))).optional()?;
    row.transpose()
}

fn query_all(conn: &Connection) -> Result<Vec<WorkingCopy>> {
    let sql = format!("SELECT {COLUMNS} FROM working_copies ORDER BY id");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(read_row(r)?);
    }
    Ok(out)
}

async fn download(
    provider: &dyn Provider,
    remote: &Uri,
    file: std::fs::File,
    local: &Path,
    expected: Option<u64>,
    cancel: Cancel<'_>,
) -> Result<()> {
    let fd = OwnedFd::from(file);
    until(
        cancel,
        provider.download_into(&remote.path, fd, ReadOptions::default(), no_progress()),
    )
    .await?;
    let path = local.to_owned();
    let (size, _) = blocking(move || local_stamp(&path)).await?;
    if expected.is_some_and(|e| e != size) {
        return Err(Error::new(ErrorKind::Io, "the download ended early"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::ms_to_system_time;
    use crate::provider::memory::MemoryProvider;
    use crate::transfer::clock::ManualClock;
    use crate::vpath::VPath;

    const T0: i64 = 1_700_000_000_000;

    struct Rig {
        wc: WorkingCopies,
        remote: MemoryProvider,
        clock: Arc<ManualClock>,
        home: tempfile::TempDir,
    }

    fn rig() -> Rig {
        let home = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(T0);
        let wc = WorkingCopies::new(
            Db::open_in_memory().unwrap(),
            AppPaths::new(home.path()),
            Arc::<ManualClock>::clone(&clock),
        );
        Rig {
            wc,
            remote: MemoryProvider::default(),
            clock,
            home,
        }
    }

    fn uri(p: &str) -> Uri {
        Uri::new("nv-srv", VPath::parse(p.as_bytes()).unwrap())
    }

    fn write_local(c: &WorkingCopy, data: &[u8], mtime_ms: i64) {
        std::fs::write(&c.local_path, data).unwrap();
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&c.local_path)
            .unwrap();
        f.set_modified(ms_to_system_time(mtime_ms)).unwrap();
    }

    fn copy() -> WorkingCopy {
        WorkingCopy {
            id: 1,
            remote: uri("a"),
            local_path: PathBuf::new(),
            local_size: 5,
            local_mtime_ms: 10,
            fetched_ms: 1000,
        }
    }

    #[test]
    fn expiry_rules() {
        let c = copy();
        assert!(!is_expired(&c, false, 1000 + EXPIRY_MS - 1));
        assert!(is_expired(&c, false, 1000 + EXPIRY_MS));
        assert!(!is_expired(&c, true, 1000 + EXPIRY_MS), "changed copies are kept");
    }

    #[test]
    fn copies_expire_after_one_day() {
        let c = copy();
        assert!(!is_expired(&c, false, 1000 + 86_399_999));
        assert!(is_expired(&c, false, 1000 + 86_400_000));
    }

    #[test]
    fn a_thousand_opens_in_one_millisecond_each_get_their_own_folder() {
        let home = tempfile::tempdir().unwrap();
        let mut made = std::collections::HashSet::new();
        for _ in 0..1000 {
            assert!(made.insert(unique_dir(home.path(), T0).unwrap()));
        }
        assert_eq!(
            unique_dir(home.path(), T0).unwrap_err().kind,
            ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn a_folder_that_cannot_be_made_reports_why() {
        let home = tempfile::tempdir().unwrap();
        let mut base = home.path().to_path_buf();
        while base.as_os_str().len() < 4080 {
            let room = 4090 - base.as_os_str().len();
            base.push("d".repeat(room.min(200)));
        }
        let err = unique_dir(&base, T0).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidName);
    }

    #[test]
    fn local_change_detection() {
        let c = copy();
        assert!(!locally_changed(&c, 5, 10));
        assert!(locally_changed(&c, 6, 10));
        assert!(locally_changed(&c, 5, 11));
    }

    #[tokio::test]
    async fn open_for_view_downloads_into_the_opened_folder() {
        let r = rig();
        r.remote.add_file("docs/notes.txt", b"hello", 5000);
        let c =
            r.wc.open_for_view(&r.remote, &uri("docs/notes.txt"))
                .await
                .unwrap();
        assert_eq!(std::fs::read(&c.local_path).unwrap(), b"hello");
        assert_eq!(c.local_path.file_name().unwrap(), "notes.txt");
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert_eq!(c.local_path.parent().unwrap().parent().unwrap(), opened);
        let (size, mtime) = local_stamp(&c.local_path).unwrap();
        assert_eq!((c.local_size, c.local_mtime_ms), (size, mtime));
        assert_eq!(c.fetched_ms, T0);
        assert_eq!(r.wc.get(c.id).await.unwrap(), c);
        assert_eq!(r.wc.find(&uri("docs/notes.txt")).await.unwrap(), Some(c.clone()));
        assert_eq!(r.wc.list().await.unwrap(), vec![c]);
    }

    #[tokio::test]
    async fn open_rejects_folders_and_roots_and_cleans_up_failures() {
        let r = rig();
        r.remote.add_dir("d");
        let e = r.wc.open_for_view(&r.remote, &uri("d")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::IsADirectory);
        let e = r.wc.open_for_view(&r.remote, &uri("")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::IsADirectory);
        r.remote.add_file("f", b"x", 1);
        r.remote
            .fail_next("download_into", "f", Error::kind(ErrorKind::TimedOut));
        let e = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::TimedOut);
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert_eq!(std::fs::read_dir(opened).unwrap().count(), 0, "no leftovers");
        assert!(r.wc.list().await.unwrap().is_empty());
    }

    async fn cancel_while_downloading(r: &Rig, path: &str) -> Result<WorkingCopy> {
        cancel_while(r, "download_into", path).await
    }

    async fn cancel_while(r: &Rig, op: &str, path: &str) -> Result<WorkingCopy> {
        let hold = r.remote.hold_next(op, path);
        let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
        let (wc, remote, at) = (r.wc.clone(), r.remote.clone(), uri(path));
        let task = tokio::spawn(async move {
            let until = async move {
                cancelled.await.ok();
            };
            wc.open_for_view_until(&remote, &at, until).await
        });
        hold.reached.await.unwrap();
        cancel.send(()).unwrap();
        let done = tokio::time::timeout(std::time::Duration::from_secs(10), task).await;
        drop(hold.release);
        done.expect("a cancelled open ends").unwrap()
    }

    #[tokio::test]
    async fn a_cancelled_open_stops_its_download_and_leaves_nothing() {
        let r = rig();
        r.remote.add_file("disk.iso", &[7u8; 5000], 1000);
        let e = cancel_while_downloading(&r, "disk.iso").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Canceled);
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert_eq!(std::fs::read_dir(opened).unwrap().count(), 0, "no leftovers");
        assert!(r.wc.list().await.unwrap().is_empty());
        let again = r.wc.open_for_view(&r.remote, &uri("disk.iso")).await.unwrap();
        assert_eq!(std::fs::read(&again.local_path).unwrap(), vec![7u8; 5000]);
    }

    #[tokio::test]
    async fn a_cancelled_refresh_keeps_the_copy_it_had() {
        let r = rig();
        r.remote.add_file("pic.jpg", b"v1", 1000);
        let v1 = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap();
        r.remote.add_file("pic.jpg", b"version two", 2000);
        let e = cancel_while_downloading(&r, "pic.jpg").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Canceled);
        assert_eq!(std::fs::read(&v1.local_path).unwrap(), b"v1");
        let dir = v1.local_path.parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1, "no refresh leftovers");
        assert_eq!(r.wc.list().await.unwrap(), vec![v1]);
    }

    #[tokio::test]
    async fn a_cancel_while_asking_the_server_ends_at_once() {
        let r = rig();
        r.remote.add_file("slow.bin", b"data", 1000);
        let e = cancel_while(&r, "stat", "slow.bin").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Canceled);
        assert_eq!(downloads(&r), 0);
        assert!(r.wc.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_cancel_while_asking_the_server_before_a_refresh_keeps_the_copy() {
        let r = rig();
        r.remote.add_file("pic.jpg", b"v1", 1000);
        let v1 = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap();
        r.remote.add_file("pic.jpg", b"version two", 2000);
        let e = cancel_while(&r, "stat", "pic.jpg").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Canceled);
        assert_eq!(downloads(&r), 1);
        assert_eq!(std::fs::read(&v1.local_path).unwrap(), b"v1");
    }

    #[tokio::test]
    async fn a_cancel_while_waiting_behind_another_open_ends_at_once() {
        let r = rig();
        r.remote.add_file("f", b"data", 1000);
        let hold = r.remote.hold_next("stat", "f");
        let first = spawn_open(&r, "f");
        unhung(hold.reached).await.unwrap();
        let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
        let u = uri("f");
        let until = async move {
            cancelled.await.ok();
        };
        let mut second = std::pin::pin!(r.wc.open_for_view_until(&r.remote, &u, until));
        assert!(futures_util::FutureExt::now_or_never(second.as_mut()).is_none());
        cancel.send(()).unwrap();
        assert_eq!(unhung(second).await.unwrap_err().kind, ErrorKind::Canceled);
        drop(hold.release);
        first.abort();
    }

    #[tokio::test]
    async fn a_cancel_that_never_comes_lets_the_open_finish() {
        let r = rig();
        r.remote.add_file("notes.txt", b"hello", 1000);
        let c =
            r.wc.open_for_view_until(&r.remote, &uri("notes.txt"), std::future::pending())
                .await
                .unwrap();
        assert_eq!(std::fs::read(&c.local_path).unwrap(), b"hello");
    }

    #[tokio::test]
    async fn an_open_dropped_mid_download_leaves_no_partial_copy() {
        let r = rig();
        r.remote.add_file("movie.mkv", b"frames", 1);
        let hold = r.remote.hold_next("download_into", "movie.mkv");
        let wc = r.wc.clone();
        let remote = r.remote.clone();
        let opening = tokio::spawn(async move { wc.open_for_view(&remote, &uri("movie.mkv")).await });
        hold.reached.await.unwrap();
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert_eq!(
            std::fs::read_dir(&opened).unwrap().count(),
            1,
            "the copy is being made"
        );
        opening.abort();
        assert!(opening.await.unwrap_err().is_cancelled());
        assert_eq!(std::fs::read_dir(&opened).unwrap().count(), 0, "no leftovers");
        assert!(r.wc.list().await.unwrap().is_empty());
        drop(hold.release);
    }

    #[tokio::test]
    async fn opening_again_downloads_again_and_restarts_the_clock() {
        let r = rig();
        r.remote.add_file("pic.jpg", b"v1", 1000);
        let v = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap();
        r.remote.add_file("pic.jpg", b"version two", 2000);
        r.clock.advance(EXPIRY_MS - 10);
        let again = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap();
        assert_eq!((again.id, &again.local_path), (v.id, &v.local_path));
        assert_eq!(std::fs::read(&again.local_path).unwrap(), b"version two");
        assert_eq!(again.local_size, 11);
        assert_eq!(again.fetched_ms, T0 + EXPIRY_MS - 10);
        r.clock.advance(20);
        assert!(r.wc.expire().await.unwrap().is_empty());
        r.clock.advance(EXPIRY_MS);
        assert_eq!(r.wc.expire().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn expiry_keeps_files_saved_next_to_the_opened_copy() {
        let r = rig();
        r.remote.add_file("report.odt", b"hello", 5000);
        let c = r.wc.open_for_view(&r.remote, &uri("report.odt")).await.unwrap();
        let dir = c.local_path.parent().unwrap().to_owned();
        std::fs::write(dir.join("edited.txt"), b"mine").unwrap();
        std::fs::write(refresh_path(&c.local_path), b"half").unwrap();
        r.clock.advance(EXPIRY_MS);
        assert_eq!(r.wc.expire().await.unwrap().len(), 1);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["edited.txt"], "only the opened copy and its marker go");
        assert_eq!(std::fs::read(dir.join("edited.txt")).unwrap(), b"mine");
    }

    #[tokio::test]
    async fn expiry_removes_the_folder_of_an_opened_copy_left_alone() {
        let r = rig();
        r.remote.add_file("report.odt", b"hello", 5000);
        let c = r.wc.open_for_view(&r.remote, &uri("report.odt")).await.unwrap();
        r.clock.advance(EXPIRY_MS);
        assert_eq!(r.wc.expire().await.unwrap().len(), 1);
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert!(!c.local_path.parent().unwrap().exists());
        assert!(opened.exists(), "the Opened folder itself stays");
        assert!(r.wc.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn opening_again_keeps_edits_made_to_the_opened_copy() {
        let r = rig();
        r.remote.add_file("docs/notes.txt", b"hello", 5000);
        let c =
            r.wc.open_for_view(&r.remote, &uri("docs/notes.txt"))
                .await
                .unwrap();
        write_local(&c, b"hello, edited", T0 + 60_000);
        let again =
            r.wc.open_for_view(&r.remote, &uri("docs/notes.txt"))
                .await
                .unwrap();
        assert_eq!(
            std::fs::read(&c.local_path).unwrap(),
            b"hello, edited",
            "the edited copy is kept"
        );
        assert_ne!(again.local_path, c.local_path);
        assert_eq!(std::fs::read(&again.local_path).unwrap(), b"hello");
        let rows: Vec<PathBuf> =
            r.wc.list()
                .await
                .unwrap()
                .into_iter()
                .map(|w| w.local_path)
                .collect();
        assert_eq!(
            rows,
            std::slice::from_ref(&again.local_path),
            "the edited copy is no longer managed"
        );
        r.clock.advance(2 * EXPIRY_MS);
        r.wc.expire().await.unwrap();
        assert!(c.local_path.exists(), "expiry never removes the edited copy");
    }

    #[tokio::test]
    async fn an_edit_saved_while_the_file_downloads_again_is_kept() {
        let r = rig();
        r.remote.add_file("a.txt", b"v1", 1);
        let c = r.wc.open_for_view(&r.remote, &uri("a.txt")).await.unwrap();
        r.remote.add_file("a.txt", b"v2", 2);
        let hold = r.remote.hold_next("download_into", "a.txt");
        let task = spawn_open(&r, "a.txt");
        unhung(hold.reached).await.unwrap();
        write_local(&c, b"my edits", T0 + 1000);
        hold.release.send(()).unwrap();
        let fresh = unhung(task).await.unwrap().unwrap();
        assert_eq!(std::fs::read(&c.local_path).unwrap(), b"my edits");
        assert_eq!(std::fs::read(&fresh.local_path).unwrap(), b"v2");
        assert_eq!(r.wc.list().await.unwrap(), [fresh]);
        r.clock.advance(2 * EXPIRY_MS);
        r.wc.expire().await.unwrap();
        assert!(c.local_path.exists(), "expiry never removes the edited copy");
    }

    #[tokio::test]
    async fn an_app_that_still_has_the_file_open_can_save_after_it_was_opened_again() {
        let r = rig();
        r.remote.add_file("a.txt", b"v1", 1);
        let first = r.wc.open_for_view(&r.remote, &uri("a.txt")).await.unwrap();
        let again = r.wc.open_for_view(&r.remote, &uri("a.txt")).await.unwrap();
        assert_eq!(again.local_path, first.local_path);
        write_local(&first, b"my edits", T0 + 1000);
        assert_eq!(std::fs::read(&again.local_path).unwrap(), b"my edits");
        assert_eq!(std::fs::read_dir(r.wc.paths.opened_dir()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_file_with_the_longest_name_opens_again() {
        let r = rig();
        let name = "x".repeat(255);
        r.remote.add_file(&name, b"old", 1);
        r.wc.open_for_view(&r.remote, &uri(&name)).await.unwrap();
        r.remote.add_file(&name, b"new", 2);
        let again = r.wc.open_for_view(&r.remote, &uri(&name)).await.unwrap();
        assert_eq!(std::fs::read(&again.local_path).unwrap(), b"new");
    }

    #[tokio::test]
    async fn a_refresh_that_fails_leaves_the_previous_copy_whole() {
        let r = rig();
        r.remote.add_file("pic.jpg", b"v1", 1000);
        let v = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap();
        r.remote.add_file("pic.jpg", b"version two", 2000);
        r.remote
            .fail_next("download_into", "pic.jpg", Error::kind(ErrorKind::ConnectionLost));
        let err = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
        assert_eq!(std::fs::read(&v.local_path).unwrap(), b"v1");
        let dir: Vec<_> = std::fs::read_dir(v.local_path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(dir, [v.local_path.file_name().unwrap().to_owned()], "no leftover");
    }

    #[tokio::test]
    async fn a_refresh_dropped_mid_download_leaves_the_previous_copy_whole() {
        let r = rig();
        r.remote.add_file("pic.jpg", b"v1", 1000);
        let v = r.wc.open_for_view(&r.remote, &uri("pic.jpg")).await.unwrap();
        r.remote.add_file("pic.jpg", b"version two", 2000);
        let hold = r.remote.hold_next("download_into", "pic.jpg");
        let wc = r.wc.clone();
        let remote = r.remote.clone();
        let opening = tokio::spawn(async move { wc.open_for_view(&remote, &uri("pic.jpg")).await });
        hold.reached.await.unwrap();
        let folder = v.local_path.parent().unwrap();
        let opened = || std::fs::read_dir(r.wc.paths.opened_dir()).unwrap().count();
        assert_eq!(opened(), 2, "the refresh is being made");
        opening.abort();
        assert!(opening.await.unwrap_err().is_cancelled());
        assert_eq!(opened(), 1, "no leftover folder");
        assert_eq!(std::fs::read(&v.local_path).unwrap(), b"v1");
        let dir: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(dir, [v.local_path.file_name().unwrap().to_owned()], "no leftover");
        drop(hold.release);
    }

    #[tokio::test]
    async fn expiry_removes_after_24_hours_unless_changed() {
        let r = rig();
        for n in ["a", "b"] {
            r.remote.add_file(n, b"x", 1000);
        }
        let a = r.wc.open_for_view(&r.remote, &uri("a")).await.unwrap();
        let b = r.wc.open_for_view(&r.remote, &uri("b")).await.unwrap();
        write_local(&b, b"changed by another app", 4000);
        r.clock.advance(EXPIRY_MS - 1);
        assert!(r.wc.expire().await.unwrap().is_empty());
        r.clock.advance(1);
        let gone: Vec<WorkingCopyId> = r.wc.expire().await.unwrap().iter().map(|c| c.id).collect();
        assert_eq!(gone, vec![a.id]);
        assert!(!a.local_path.exists() && !a.local_path.parent().unwrap().exists());
        assert!(b.local_path.exists());
        assert_eq!(r.wc.list().await.unwrap().len(), 1, "the changed copy stays");
    }

    #[tokio::test]
    async fn a_stale_row_without_its_file_is_replaced() {
        let r = rig();
        r.remote.add_file("f", b"x", 1);
        let c = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        std::fs::remove_dir_all(c.local_path.parent().unwrap()).unwrap();
        let fresh = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        assert!(fresh.local_path.exists(), "downloaded again");
        assert_eq!(r.wc.list().await.unwrap(), vec![fresh]);
    }

    #[tokio::test]
    async fn a_new_download_is_never_taken_for_the_lost_copy_at_the_same_path() {
        let r = rig();
        r.remote.add_file("f", b"x", 1);
        let c = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        let elsewhere = r.home.path().join("f");
        let kept = r.wc.reuse(&uri("f"), &elsewhere).await.unwrap();
        assert_eq!(kept, Some(c.clone()));
        let lost = r.wc.reuse(&uri("f"), &c.local_path).await.unwrap();
        assert_eq!(lost, None);
        assert_eq!(r.wc.list().await.unwrap(), vec![]);
    }

    #[tokio::test]
    async fn a_lost_copy_makes_way_for_a_download_at_another_path() {
        let r = rig();
        r.remote.add_file("f", b"x", 1);
        let c = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        std::fs::remove_file(&c.local_path).unwrap();
        let elsewhere = r.home.path().join("f");
        assert_eq!(r.wc.reuse(&uri("f"), &elsewhere).await.unwrap(), None);
        assert_eq!(r.wc.list().await.unwrap(), vec![]);
    }

    #[tokio::test]
    async fn an_opened_copy_that_cannot_be_checked_is_kept() {
        let r = rig();
        r.remote.add_file("f", b"x", 1);
        let c = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        let folder = c.local_path.parent().unwrap();
        std::fs::remove_dir_all(folder).unwrap();
        std::fs::write(folder, b"").unwrap();
        let err = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotADirectory);
        assert_eq!(r.wc.list().await.unwrap(), vec![c]);
    }

    fn spawn_open(r: &Rig, path: &str) -> tokio::task::JoinHandle<Result<WorkingCopy>> {
        let (wc, remote, u) = (r.wc.clone(), r.remote.clone(), uri(path));
        tokio::spawn(async move { wc.open_for_view(&remote, &u).await })
    }

    fn downloads(r: &Rig) -> usize {
        let calls = r.remote.calls();
        calls.iter().filter(|c| c.starts_with("download_into ")).count()
    }

    async fn unhung<T>(step: impl Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(10), step)
            .await
            .expect("step hangs")
    }

    #[tokio::test]
    async fn a_file_that_would_fill_the_phone_is_not_opened() {
        let mut r = rig();
        r.remote.add_file("clip.mp4", b"12345", 1000);
        let with_free = |free: u64| {
            Room::new(
                10,
                Arc::new(move |_| {
                    Ok(crate::sys::VfsInfo {
                        free,
                        total: 1 << 40,
                        used: 0,
                        read_only: false,
                        name_max: 255,
                    })
                }),
            )
        };
        r.wc.room = with_free(14);
        let e = r.wc.open_for_view(&r.remote, &uri("clip.mp4")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NoSpace);
        assert_eq!(downloads(&r), 0);
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert_eq!(std::fs::read_dir(opened).unwrap().count(), 0, "nothing is left");
        r.wc.room = with_free(15);
        r.wc.open_for_view(&r.remote, &uri("clip.mp4")).await.unwrap();
    }

    #[tokio::test]
    async fn overlapping_opens_of_one_file_download_it_once() {
        let r = rig();
        r.remote.add_file("clip.mp4", b"v1", 1000);
        let hold = r.remote.hold_next("stat", "clip.mp4");
        let first = spawn_open(&r, "clip.mp4");
        unhung(hold.reached).await.unwrap();
        let u = uri("clip.mp4");
        let mut second = std::pin::pin!(r.wc.open_for_view(&r.remote, &u));
        assert!(
            futures_util::FutureExt::now_or_never(second.as_mut()).is_none(),
            "queued behind first"
        );
        hold.release.send(()).unwrap();
        let a = unhung(first).await.unwrap().unwrap();
        let b = unhung(second).await.unwrap();
        assert_eq!(b, a, "same copy");
        assert_eq!(downloads(&r), 1);
        assert_eq!(r.wc.list().await.unwrap(), vec![a.clone()]);
        let opened = AppPaths::new(r.home.path()).opened_dir();
        assert_eq!(std::fs::read_dir(opened).unwrap().count(), 1);
        r.remote.add_file("clip.mp4", b"version two", 2000);
        let later = r.wc.open_for_view(&r.remote, &u).await.unwrap();
        assert_eq!(std::fs::read(&later.local_path).unwrap(), b"version two");
        assert_eq!(
            (later.id, downloads(&r)),
            (a.id, 2),
            "open after them downloads again"
        );
    }

    #[tokio::test]
    async fn an_open_queued_behind_a_failed_one_downloads_for_the_rest_of_the_queue() {
        let r = rig();
        r.remote.add_file("f", b"v1", 1000);
        let old = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        r.remote.add_file("f", b"version two", 2000);
        r.remote
            .fail_next("download_into", "f", Error::kind(ErrorKind::TimedOut));
        let hold = r.remote.hold_next("stat", "f");
        let first = spawn_open(&r, "f");
        unhung(hold.reached).await.unwrap();
        let u = uri("f");
        let mut second = std::pin::pin!(r.wc.open_for_view(&r.remote, &u));
        assert!(
            futures_util::FutureExt::now_or_never(second.as_mut()).is_none(),
            "queued behind first"
        );
        let second_hold = r.remote.hold_next("stat", "f");
        hold.release.send(()).unwrap();
        assert_eq!(
            unhung(first).await.unwrap().unwrap_err().kind,
            ErrorKind::TimedOut
        );
        unhung(async {
            tokio::select! {
                _ = second.as_mut() => panic!("second open must wait in its stat"),
                got = second_hold.reached => got.unwrap(),
            }
        })
        .await;
        let mut third = std::pin::pin!(r.wc.open_for_view(&r.remote, &u));
        assert!(
            futures_util::FutureExt::now_or_never(third.as_mut()).is_none(),
            "queued behind second"
        );
        second_hold.release.send(()).unwrap();
        let b = unhung(second).await.unwrap();
        assert_eq!(unhung(third).await.unwrap(), b, "same copy");
        assert_eq!(std::fs::read(&b.local_path).unwrap(), b"version two");
        assert_eq!((b.id, b.local_size), (old.id, 11), "refreshed in place");
        assert_eq!(downloads(&r), 3, "first copy, failed one, then one for both");
        assert_eq!(r.wc.list().await.unwrap(), vec![b]);
    }

    #[tokio::test]
    async fn an_open_queued_behind_a_cancelled_one_downloads_itself() {
        let r = rig();
        r.remote.add_file("f", b"data", 1000);
        let hold = r.remote.hold_next("stat", "f");
        let first = spawn_open(&r, "f");
        unhung(hold.reached).await.unwrap();
        let u = uri("f");
        let mut second = std::pin::pin!(r.wc.open_for_view(&r.remote, &u));
        assert!(
            futures_util::FutureExt::now_or_never(second.as_mut()).is_none(),
            "queued behind first"
        );
        first.abort();
        assert!(unhung(first).await.unwrap_err().is_cancelled());
        let b = unhung(second).await.unwrap();
        assert_eq!(std::fs::read(&b.local_path).unwrap(), b"data");
        assert_eq!(downloads(&r), 1);
        assert_eq!(r.wc.list().await.unwrap(), vec![b]);
    }

    #[tokio::test]
    async fn remove_deletes_everything() {
        let r = rig();
        r.remote.add_file("f", b"x", 1);
        let c = r.wc.open_for_view(&r.remote, &uri("f")).await.unwrap();
        r.wc.remove(c.id).await.unwrap();
        assert!(!c.local_path.exists());
        assert_eq!(r.wc.get(c.id).await.unwrap_err().kind, ErrorKind::NotFound);
    }
}
