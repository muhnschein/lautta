// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use crate::num::Num as _;
use crate::provider::local::copy::{Stop, StopOnDrop};
use std::ffi::OsStr;
use std::os::unix::fs::symlink;
use std::time::Duration;

struct Env {
    root: tempfile::TempDir,
    loc: PathBuf,
    trash: Trash,
}

fn env() -> Env {
    let root = tempfile::tempdir().unwrap();
    let loc = root.path().join("home/Documents");
    std::fs::create_dir_all(&loc).unwrap();
    let trash = Trash::new(root.path().join("data/trash"), Db::open_in_memory().unwrap());
    Env { root, loc, trash }
}

fn both() -> [Env; 2] {
    let plain = env();
    let mut sandboxed = env();
    sandboxed.trash = sandboxed.trash.clone().across_mounts();
    [plain, sandboxed]
}

impl Trash {
    fn trash(&self, path: &Path, original: &Uri) -> Result<TrashItem> {
        match self.move_in(path, original, weigh(path, &Stop::default())?.bytes)? {
            Moved::Done(item) => Ok(item),
            Moved::NeedsCopy => self.copy_in(path, original, &Watch::default())?.finish(),
        }
    }

    fn restore(&self, id: i64, resolve: &dyn Fn(&Uri) -> Option<PathBuf>) -> Result<PathBuf> {
        match self.move_back(id, resolve)? {
            Moved::Done(at) => Ok(at),
            Moved::NeedsCopy => self.copy_back(id, resolve, &Watch::default())?.finish(),
        }
    }

    fn across_mounts(self) -> Self {
        Self {
            rename: |_, _| Err(Error::kind(ErrorKind::CrossesDevice)),
            ..self
        }
    }

    pub(crate) fn with_free(self, free: u64, asked: &Arc<Mutex<Vec<PathBuf>>>) -> Self {
        let asked = Arc::clone(asked);
        let probe: crate::room::SpaceProbe = Arc::new(move |fd| {
            use std::os::fd::AsRawFd;
            let dir = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
            asked.lock().unwrap().push(dir);
            Ok(sys::VfsInfo {
                free,
                total: 1 << 40,
                used: 0,
                read_only: false,
                name_max: 255,
            })
        });
        Self {
            room: Room::new(0, probe),
            ..self
        }
    }
}

type Synced = Arc<Mutex<Vec<(PathBuf, bool)>>>;

impl Trash {
    fn syncing_while_watching(self, original: PathBuf) -> (Self, Synced) {
        let synced = Synced::default();
        let seen = Arc::clone(&synced);
        let trash = Self {
            sync: Arc::new(move |path| {
                seen.lock().unwrap().push((path.to_path_buf(), original.exists()));
                Ok(())
            }),
            ..self
        };
        (trash, synced)
    }
}

impl Env {
    fn put(&self, name: &str, data: &str) -> PathBuf {
        let f = self.loc.join(name);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, data).unwrap();
        f
    }

    fn trash(&self, path: &Path, name: &str) -> Result<TrashItem> {
        self.trash.trash(path, &uri(name))
    }

    fn sandboxed(&self) -> Trash {
        self.trash.clone().across_mounts()
    }

    fn resolve(&self) -> impl Fn(&Uri) -> Option<PathBuf> + '_ {
        |u: &Uri| Some(self.loc.join(OsStr::from_bytes(u.path.as_bytes())))
    }

    fn row_with_a_bin(&self, stored: &str, name: &str) -> i64 {
        let conn = self.trash.db.lock();
        conn.execute(
            "INSERT INTO trash_items(original_uri, trashed_at, stored_name, is_dir, size, bin) \
             VALUES (?1, 1000, ?2, 0, 1, ?3)",
            params![
                uri(name).to_string(),
                stored,
                self.loc.join(".lautta-trash").as_os_str().as_bytes()
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }
}

fn uri(path: &str) -> Uri {
    Uri::parse(&format!("lautta://user-documents/{path}")).unwrap()
}

fn count(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn mtime(path: &Path) -> SystemTime {
    std::fs::symlink_metadata(path).unwrap().modified().unwrap()
}

fn is_root() -> bool {
    sys::effective_ids().0 == 0
}

fn project(dir: &Path) -> SystemTime {
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/f"), "content").unwrap();
    std::fs::write(dir.join("one"), "123").unwrap();
    std::fs::set_permissions(dir.join("sub/f"), std::fs::Permissions::from_mode(0o640)).unwrap();
    std::fs::set_permissions(dir.join("sub"), std::fs::Permissions::from_mode(0o750)).unwrap();
    symlink("sub/f", dir.join("link")).unwrap();
    let when = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    sys::set_mtime(&dir.join("sub/f"), when).unwrap();
    sys::set_mtime(&dir.join("sub"), when + Duration::from_mins(1)).unwrap();
    sys::set_mtime(dir, when + Duration::from_mins(2)).unwrap();
    when
}

fn assert_project(dir: &Path, when: SystemTime) {
    assert_eq!(std::fs::read(dir.join("sub/f")).unwrap(), b"content");
    assert_eq!(std::fs::read(dir.join("one")).unwrap(), b"123");
    assert_eq!(mode(&dir.join("sub/f")), 0o640);
    assert_eq!(mode(&dir.join("sub")), 0o750);
    assert_eq!(mtime(&dir.join("sub/f")), when);
    assert_eq!(mtime(&dir.join("sub")), when + Duration::from_mins(1));
    assert_eq!(mtime(dir), when + Duration::from_mins(2), "folder times are kept");
    assert_eq!(std::fs::read_link(dir.join("link")).unwrap(), Path::new("sub/f"));
}

fn fifo(path: &Path) {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
}

fn other_device(near: &Path) -> Option<tempfile::TempDir> {
    let dir = tempfile::tempdir_in("/dev/shm").ok()?;
    (!sys::same_device(dir.path(), near).unwrap_or(true)).then_some(dir)
}

#[test]
fn trashing_moves_the_item_into_the_trash_folder() {
    let e = env();
    let f = e.put("report.txt", "twelve bytes");
    let item = e.trash(&f, "report.txt").unwrap();
    assert!(!f.exists());
    assert_eq!(item.dir, e.trash.dir());
    assert_eq!(item.stored_path(), e.trash.dir().join(&item.stored_name));
    assert_eq!(std::fs::read(item.stored_path()).unwrap(), b"twelve bytes");
    assert_eq!(item.original_uri, uri("report.txt"));
    assert_eq!(item.size, Some(12));
    assert!(!item.is_dir);
    assert!((now_secs() - item.trashed_at).abs() < 60);
    assert_eq!(e.trash.list().unwrap(), vec![item.clone()]);
    assert_eq!(e.trash.get(item.id).unwrap(), item);
    assert_eq!(mode(e.trash.dir()), 0o700, "the trash folder is private");
    assert_eq!(
        names(&e.loc),
        Vec::<String>::new(),
        "nothing is left in the location"
    );
}

#[test]
fn trashing_across_mounts_copies_the_item_then_removes_it() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = trash.trash(&d, &uri("Project")).unwrap();
    assert!(!d.exists(), "moved, not copied");
    assert!(item.is_dir);
    assert_eq!(
        item.size,
        Some(10 + "sub/f".len() as u64),
        "file bytes and the link's own size"
    );
    assert_project(&item.stored_path(), when);
    assert_eq!(
        names(trash.dir()),
        [item.stored_name.as_str()],
        "no temporary copy is left"
    );
    assert_eq!(trash.list().unwrap(), vec![item]);
}

const PROJECT_BYTES: u64 = 15;

#[test]
fn trashing_across_mounts_copies_only_what_fits_beside_the_trash() {
    let e = env();
    let asked = Arc::default();
    let d = e.loc.join("Project");
    let when = project(&d);
    let short = e.sandboxed().with_free(PROJECT_BYTES - 1, &asked);
    let err = short.trash(&d, &uri("Project")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NoSpace);
    assert_project(&d, when);
    assert_eq!(count(short.dir()), 0, "nothing is copied");
    assert!(short.list().unwrap().is_empty());
    assert_eq!(*asked.lock().unwrap(), [short.dir().canonicalize().unwrap()]);
    let room = e.sandboxed().with_free(PROJECT_BYTES, &asked);
    room.trash(&d, &uri("Project")).unwrap();
    assert!(!d.exists(), "exactly fits");
}

#[test]
fn trashing_on_one_mount_needs_no_room() {
    let e = env();
    let asked = Arc::default();
    let trash = e.trash.clone().with_free(0, &asked);
    let f = e.put("big", "data");
    trash.trash(&f, &uri("big")).unwrap();
    assert!(!f.exists());
    assert!(asked.lock().unwrap().is_empty());
}

#[test]
fn restore_across_mounts_copies_only_what_fits_beside_the_original() {
    let e = env();
    let asked = Arc::default();
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = e.sandboxed().trash(&d, &uri("Project")).unwrap();
    let short = e.sandboxed().with_free(PROJECT_BYTES - 1, &asked);
    let err = short.restore(item.id, &e.resolve()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NoSpace);
    assert_eq!(count(&e.loc), 0, "nothing is copied back");
    assert_eq!(short.list().unwrap(), vec![item.clone()]);
    assert_project(&item.stored_path(), when);
    assert_eq!(*asked.lock().unwrap(), [e.loc.canonicalize().unwrap()]);
}

#[test]
fn trashing_across_mounts_keeps_a_link_a_link() {
    let e = env();
    let trash = e.sandboxed();
    let target = e.loc.join("target-dir");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), "x").unwrap();
    let link = e.loc.join("link");
    symlink(&target, &link).unwrap();
    let item = trash.trash(&link, &uri("link")).unwrap();
    assert!(!item.is_dir, "a link to a folder is not a folder");
    assert!(target.join("keep").exists(), "the link's target stays");
    std::fs::symlink_metadata(&link).unwrap_err();
    assert_eq!(std::fs::read_link(item.stored_path()).unwrap(), target);
}

#[test]
fn a_failed_copy_leaves_the_original_and_no_partial_copy() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("d");
    let when = project(&d);
    std::fs::create_dir(d.join("z")).unwrap();
    std::fs::write(d.join("z/a"), "a").unwrap();
    fifo(&d.join("z/pipe"));
    sys::set_mtime(&d, when + Duration::from_mins(2)).unwrap();
    let err = trash.trash(&d, &uri("d")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported, "special files are not copied");
    assert_project(&d, when);
    assert!(d.join("z/pipe").exists() && d.join("z/a").exists());
    assert_eq!(count(trash.dir()), 0, "the partial copy is removed");
    assert!(trash.list().unwrap().is_empty());
}

#[test]
fn an_item_that_could_not_be_removed_after_the_copy_is_not_copied() {
    if is_root() {
        return;
    }
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("d");
    std::fs::create_dir_all(d.join("ro")).unwrap();
    std::fs::write(d.join("ro/f"), "x").unwrap();
    std::fs::set_permissions(d.join("ro"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let err = trash.trash(&d, &uri("d")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(d.join("ro/f")).unwrap(), b"x");
    assert_eq!(count(trash.dir()), 0);
    let f = d.join("ro/f");
    assert_eq!(
        trash.trash(&f, &uri("d/ro/f")).unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    assert!(f.exists());
    std::fs::create_dir(d.join("empty")).unwrap();
    std::fs::set_permissions(d.join("empty"), std::fs::Permissions::from_mode(0o555)).unwrap();
    trash.trash(&d.join("empty"), &uri("d/empty")).unwrap();
    std::fs::set_permissions(d.join("ro"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(trash.list().unwrap().len(), 1);
}

#[test]
fn a_read_only_folder_in_the_trash_does_not_stop_the_purge() {
    if is_root() {
        return;
    }
    let e = env();
    e.trash(&e.put("older.txt", "x"), "older.txt").unwrap();
    let sub = e.put("tree/sub/f.txt", "x").parent().unwrap().to_path_buf();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
    let tree = e.trash(&e.loc.join("tree"), "tree").unwrap();
    let purged = e.trash.purge_before(i64::MAX, &HashSet::new());
    let stored_sub = tree.stored_path().join("sub");
    if stored_sub.exists() {
        std::fs::set_permissions(&stored_sub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(purged.unwrap(), 2);
    assert!(e.trash.list().unwrap().is_empty());
    assert_eq!(count(e.trash.dir()), 0);
}

#[test]
fn a_purge_goes_on_past_an_item_it_cannot_remove() {
    if is_root() {
        return;
    }
    let e = env();
    let older = e.trash(&e.put("older.txt", "x"), "older.txt").unwrap();
    let locked = e.trash.dir().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("item"), "x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    {
        let conn = e.trash.db.lock();
        conn.execute(
            "UPDATE trash_items SET trashed_at = 500 WHERE id = ?1",
            params![older.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO trash_items(original_uri, trashed_at, stored_name, is_dir, size) \
             VALUES (?1, 1000, 'locked/item', 0, 1)",
            params![uri("stuck.txt").to_string()],
        )
        .unwrap();
    }
    let err = e.trash.purge_before(i64::MAX, &HashSet::new()).unwrap_err();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(err.kind, ErrorKind::PermissionDenied);
    assert!(!older.stored_path().exists(), "the older item went");
    let left: Vec<String> = e
        .trash
        .list()
        .unwrap()
        .into_iter()
        .map(|i| i.stored_name)
        .collect();
    assert_eq!(left, ["locked/item"]);
}

#[test]
fn same_names_get_distinct_stored_names() {
    let e = env();
    let mut names = Vec::new();
    for i in 0..5 {
        let f = e.put("same.txt", &format!("v{i}"));
        names.push(e.trash(&f, "same.txt").unwrap().stored_name);
    }
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 5);
    assert_eq!(e.trash.list().unwrap().len(), 5);
}

#[test]
fn non_utf8_names_are_fine() {
    let e = env();
    let f = e.loc.join(OsStr::from_bytes(b"\xff\xfe"));
    std::fs::write(&f, "x").unwrap();
    let u = Uri::new("user-documents", crate::vpath::VPath::parse(b"\xff\xfe").unwrap());
    let item = e.sandboxed().trash(&f, &u).unwrap();
    assert_eq!(e.trash.list().unwrap()[0].original_uri, u);
    assert_eq!(e.trash.restore(item.id, &e.resolve()).unwrap(), f);
    assert!(f.exists());
}

#[test]
fn missing_source_is_not_found_and_leaves_no_row() {
    let e = env();
    let err = e.trash(&e.loc.join("ghost"), "ghost").unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(e.trash.list().unwrap().is_empty());
}

#[test]
fn the_trash_cannot_swallow_itself() {
    let e = env();
    e.trash(&e.put("first", "x"), "first").unwrap();
    let inside = e.trash.dir().join("x");
    std::fs::write(&inside, "x").unwrap();
    for p in [
        e.trash.dir().to_path_buf(),
        inside,
        e.trash.dir().parent().unwrap().to_path_buf(),
    ] {
        let err = e.trash(&p, "x").unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidArgument, "{p:?}");
        assert!(p.exists());
    }
    assert_eq!(e.trash.list().unwrap().len(), 1);
}

#[test]
fn a_refused_trash_row_never_frees_the_original_name() {
    let mut watched = env();
    watched.trash.rename = |_, _| panic!("the original name could be taken before the row exists");
    for e in both().into_iter().chain([watched]) {
        e.trash
            .db
            .lock()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON trash_items BEGIN SELECT RAISE(ABORT, 'full'); END;",
            )
            .unwrap();
        let f = e.put("f", "x");
        let error = e.trash(&f, "f").unwrap_err();
        assert!(error.message.contains("full"), "{error:?}");
        assert_eq!(std::fs::read(&f).unwrap(), b"x");
        assert!(e.trash.list().unwrap().is_empty());
        assert_eq!(count(e.trash.dir()), 0, "no copy without a row");
    }
}

#[test]
fn list_is_newest_first() {
    let e = env();
    let mut ids = Vec::new();
    for (i, name) in ["a", "b", "c"].iter().enumerate() {
        let item = e.trash(&e.put(name, "x"), name).unwrap();
        e.trash
            .db
            .lock()
            .execute(
                "UPDATE trash_items SET trashed_at = ?1 WHERE id = ?2",
                params![1000 + i.to_i64(), item.id],
            )
            .unwrap();
        ids.push(item.id);
    }
    let listed: Vec<i64> = e.trash.list().unwrap().iter().map(|i| i.id).collect();
    assert_eq!(listed, [ids[2], ids[1], ids[0]]);
}

#[test]
fn unreadable_rows_are_skipped_in_the_listing() {
    let e = env();
    e.trash(&e.put("f", "x"), "f").unwrap();
    e.trash
        .db
        .lock()
        .execute(
            "INSERT INTO trash_items(original_uri, trashed_at, stored_name, is_dir) VALUES ('not a uri', 1, 'zz', 0)",
            [],
        )
        .unwrap();
    assert_eq!(e.trash.list().unwrap().len(), 1);
}

#[test]
fn restore_puts_the_item_back() {
    let e = env();
    let f = e.put("doc.txt", "precious");
    let item = e.trash(&f, "doc.txt").unwrap();
    let dest = e.trash.restore(item.id, &e.resolve()).unwrap();
    assert_eq!(dest, f);
    assert_eq!(std::fs::read(&f).unwrap(), b"precious");
    assert!(e.trash.list().unwrap().is_empty());
    assert_eq!(count(e.trash.dir()), 0);
}

#[test]
fn restore_across_mounts_copies_the_tree_back_then_removes_it() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = trash.trash(&d, &uri("Project")).unwrap();
    assert_eq!(trash.restore(item.id, &e.resolve()).unwrap(), d);
    assert_project(&d, when);
    assert!(!item.stored_path().exists(), "moved, not copied");
    assert!(trash.list().unwrap().is_empty());
    assert_eq!(names(&e.loc), ["Project"], "no temporary copy is left");
}

#[test]
#[allow(clippy::significant_drop_tightening)]
fn trashing_across_mounts_puts_the_copy_on_storage_before_removing_the_item() {
    let e = env();
    let d = e.loc.join("Project");
    project(&d);
    let (trash, synced) = e.sandboxed().syncing_while_watching(d.clone());
    let item = trash.trash(&d, &uri("Project")).unwrap();
    let synced = synced.lock().unwrap();
    assert_eq!(synced.len(), 2, "the slow part comes before the copy counts");
    assert!(is_partial(&synced[0].0));
    assert_eq!(synced[1], (item.stored_path(), true));
    assert!(!d.exists());
}

fn is_partial(path: &Path) -> bool {
    path.file_name()
        .unwrap()
        .as_bytes()
        .starts_with(PARTIAL_PREFIX.as_bytes())
}

#[test]
fn a_trash_copy_that_cannot_reach_storage_keeps_the_item() {
    for early in [true, false] {
        let e = env();
        let f = e.put("a.txt", "data");
        let trash = Trash {
            sync: Arc::new(move |path| {
                if is_partial(path) == early {
                    Err(Error::kind(ErrorKind::Io))
                } else {
                    Ok(())
                }
            }),
            ..e.sandboxed()
        };
        let err = trash.trash(&f, &uri("a.txt")).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert_eq!(std::fs::read(&f).unwrap(), b"data");
        assert_eq!(count(trash.dir()), 0, "the copy is cleaned up");
        assert!(trash.list().unwrap().is_empty());
    }
}

fn stopped_once_synced(trash: Trash, whole: PathBuf) -> (Trash, Watch) {
    let watch = Watch::default();
    let stop = Arc::clone(&watch.stop);
    let trash = Trash {
        sync: Arc::new(move |path| {
            if !is_partial(path) && whole.exists() {
                drop(StopOnDrop(Arc::clone(&stop)));
            }
            Ok(())
        }),
        ..trash
    };
    (trash, watch)
}

#[test]
fn a_cancel_after_the_copy_into_the_trash_keeps_the_item_and_no_copy() {
    let e = env();
    let d = e.loc.join("Project");
    let when = project(&d);
    let (trash, watch) = stopped_once_synced(e.sandboxed(), d.clone());
    let copied = trash.copy_in(&d, &uri("Project"), &watch).unwrap();
    assert_eq!(copied.finish().unwrap_err().kind, ErrorKind::Canceled);
    assert_project(&d, when);
    assert_eq!(count(trash.dir()), 0);
    assert!(trash.list().unwrap().is_empty());
}

#[test]
fn a_cancel_after_the_copy_out_of_the_trash_keeps_it_there_only() {
    let e = env();
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = e.sandboxed().trash(&d, &uri("Project")).unwrap();
    let (trash, watch) = stopped_once_synced(e.sandboxed(), d);
    let copied = trash.copy_back(item.id, &e.resolve(), &watch).unwrap();
    assert_eq!(copied.finish().unwrap_err().kind, ErrorKind::Canceled);
    assert_eq!(count(&e.loc), 0);
    assert_project(&item.stored_path(), when);
    assert_eq!(trash.list().unwrap().len(), 1);
}

#[test]
fn an_item_on_its_way_to_the_trash_does_not_go_twice() {
    let e = env();
    let trash = e.sandboxed();
    let f = e.put("film.mp4", "data");
    let to = uri("film.mp4");
    let copied = trash.copy_in(&f, &to, &Watch::default()).unwrap();
    assert_eq!(trash.move_in(&f, &to, 4).unwrap_err().kind, ErrorKind::Locked);
    assert_eq!(trash.needs_copy(&f).unwrap_err().kind, ErrorKind::Locked);
    let again = trash.copy_in(&f, &to, &Watch::default()).err().unwrap();
    assert_eq!(again.kind, ErrorKind::Locked);
    drop(copied);
    trash.trash(&f, &to).unwrap();
    assert_eq!(trash.list().unwrap().len(), 1, "a stopped copy lets it go again");
}

#[test]
fn something_new_in_place_of_an_item_being_trashed_is_not_lost() {
    let changes: [fn(&Path); 5] = [
        |d| std::fs::write(d.join("sub/old.jpg"), "new").unwrap(),
        |d| {
            let other = d.join("other");
            std::fs::write(&other, "new").unwrap();
            sys::set_mtime(&other, UNIX_EPOCH).unwrap();
            std::fs::rename(other, d.join("sub/old.jpg")).unwrap();
        },
        |d| std::fs::write(d.join("sub/new.jpg"), "new").unwrap(),
        |d| std::fs::write(d.join("empty"), "").unwrap(),
        |d| {
            std::fs::remove_dir_all(d).unwrap();
            std::fs::write(d, "another one").unwrap();
        },
    ];
    for change in changes {
        let e = env();
        let trash = e.sandboxed();
        let old = e.put("Album/sub/old.jpg", "old");
        sys::set_mtime(&old, UNIX_EPOCH).unwrap();
        let d = e.loc.join("Album");
        let copied = trash.copy_in(&d, &uri("Album"), &Watch::default()).unwrap();
        change(&d);
        assert_eq!(copied.finish().unwrap_err().kind, ErrorKind::Locked);
        assert!(d.exists());
        assert!(trash.list().unwrap().is_empty());
        assert_eq!(count(trash.dir()), 0);
    }
}

#[test]
fn items_to_keep_outlast_emptying_and_the_retention() {
    let e = env();
    for name in ["a.txt", "b.txt"] {
        e.trash(&e.put(name, name), name).unwrap();
    }
    let kept = e.trash.list().unwrap()[0].id;
    let keep = HashSet::from([kept]);
    assert_eq!(e.trash.purge_before(i64::MAX, &keep).unwrap(), 1);
    assert_eq!(e.trash.empty(&keep).unwrap(), 0);
    let left = e.trash.list().unwrap();
    assert_eq!(left.iter().map(|i| i.id).collect::<Vec<_>>(), [kept]);
    assert!(left[0].stored_path().exists());
}

#[test]
#[allow(clippy::significant_drop_tightening)]
fn restore_across_mounts_puts_the_copy_on_storage_before_emptying_the_trash() {
    let e = env();
    let d = e.loc.join("Project");
    project(&d);
    let item = e.sandboxed().trash(&d, &uri("Project")).unwrap();
    let (trash, synced) = e.sandboxed().syncing_while_watching(item.stored_path());
    trash.restore(item.id, &e.resolve()).unwrap();
    let synced = synced.lock().unwrap();
    assert_eq!(synced.len(), 2, "the slow part comes before the copy counts");
    assert_ne!(synced[0].0, d);
    assert_eq!(synced[1], (d, true));
    assert!(!item.stored_path().exists());
}

#[test]
fn syncing_a_tree_passes_over_links_even_dangling_ones() {
    let e = env();
    let d = e.loc.join("Project");
    project(&d);
    symlink("missing", d.join("sub/dangling")).unwrap();
    sys::sync_entry(&d).unwrap();
}

#[test]
fn restore_never_overwrites() {
    for e in both() {
        let f = e.put("doc.txt", "old");
        let item = e.trash(&f, "doc.txt").unwrap();
        std::fs::write(&f, "new occupant").unwrap();
        let back = e.trash.restore(item.id, &e.resolve()).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"new occupant");
        assert_eq!(std::fs::read(&back).unwrap(), b"old");
        assert_eq!(names(&e.loc), ["doc 2.txt", "doc.txt"]);
    }
}

#[test]
fn restore_beside_a_new_item_of_the_same_name_keeps_both() {
    for e in both() {
        let f = e.put("doc.tar.gz", "old");
        let item = e.trash(&f, "doc.tar.gz").unwrap();
        std::fs::write(&f, "new occupant").unwrap();
        e.put("doc 2.tar.gz", "earlier copy");
        let dest = e.trash.restore(item.id, &e.resolve()).unwrap();
        assert_eq!(dest, e.loc.join("doc 3.tar.gz"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(std::fs::read(&f).unwrap(), b"new occupant");
        assert_eq!(
            std::fs::read(e.loc.join("doc 2.tar.gz")).unwrap(),
            b"earlier copy"
        );
        assert!(e.trash.list().unwrap().is_empty());
        assert!(!item.stored_path().exists());

        let d = e.loc.join("Holiday.2024");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("a.jpg"), "1").unwrap();
        let folder = e.trash(&d, "Holiday.2024").unwrap();
        std::fs::create_dir(&d).unwrap();
        let back = e.trash.restore(folder.id, &e.resolve()).unwrap();
        assert_eq!(back, e.loc.join("Holiday.2024 2"));
        assert_eq!(std::fs::read(back.join("a.jpg")).unwrap(), b"1");
        assert_eq!(names(&d), Vec::<String>::new());
    }
}

#[test]
fn restore_beside_works_for_the_longest_name_a_file_can_have() {
    for e in both() {
        let name = format!("{}.txt", "a".repeat(251));
        let path = e.put(&name, "old");
        let item = e.trash(&path, &name).unwrap();
        e.put(&name, "new");
        let restored = e.trash.restore(item.id, &e.resolve()).unwrap();
        assert_eq!(
            restored,
            path.with_file_name(format!("{} 2.txt", "a".repeat(249)))
        );
        assert_eq!(std::fs::read(restored).unwrap(), b"old");
        assert_eq!(std::fs::read(path).unwrap(), b"new");
    }
}

#[test]
fn restore_beside_reports_what_stops_it_other_than_a_taken_name() {
    let e = env();
    let f = e.put("doc.txt", "old");
    let item = e.trash(&f, "doc.txt").unwrap();
    std::fs::write(&f, "new occupant").unwrap();
    let trash = Trash {
        rename: |from, to| {
            if to.ends_with("doc 2.txt") {
                Err(Error::kind(ErrorKind::PermissionDenied))
            } else {
                move_without_replace(from, to)
            }
        },
        ..e.trash.clone()
    };
    let err = trash.restore(item.id, &e.resolve()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::PermissionDenied);
    assert_eq!(names(&e.loc), ["doc.txt"]);
    assert_eq!(trash.list().unwrap().len(), 1, "still in the trash");
}

#[test]
fn restore_recreates_missing_folders_and_reports_missing_locations() {
    for e in both() {
        let f = e.put("gone-dir/deeper/f", "x");
        let item = e.trash(&f, "gone-dir/deeper/f").unwrap();
        std::fs::remove_dir_all(e.loc.join("gone-dir")).unwrap();
        let none = e.trash.restore(item.id, &|_| None).unwrap_err();
        assert_eq!(none.kind, ErrorKind::NotFound);
        assert_eq!(e.trash.list().unwrap().len(), 1);
        assert_eq!(e.trash.restore(item.id, &e.resolve()).unwrap(), f);
        assert_eq!(std::fs::read(&f).unwrap(), b"x");
    }
}

#[test]
fn a_failed_restore_copy_keeps_the_item_in_the_trash() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("d");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(d.join("a"), "a").unwrap();
    let item = trash.trash(&d, &uri("d")).unwrap();
    fifo(&item.stored_path().join("pipe"));
    let err = trash.restore(item.id, &e.resolve()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert_eq!(count(&e.loc), 0, "the failed copy is cleaned up");
    assert_eq!(trash.list().unwrap(), vec![item.clone()]);
    assert_eq!(std::fs::read(item.stored_path().join("a")).unwrap(), b"a");
}

#[test]
fn restore_of_a_vanished_item_drops_the_stale_row() {
    let e = env();
    let f = e.put("f", "x");
    let item = e.trash(&f, "f").unwrap();
    std::fs::remove_file(item.stored_path()).unwrap();
    let err = e.trash.restore(item.id, &e.resolve()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(e.trash.list().unwrap().is_empty());
    assert_eq!(e.trash.get(item.id).unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn restore_across_real_mounts() {
    let e = env();
    let shm = other_device(&e.loc).expect("host tests need /dev/shm on its own device");
    let trash = Trash::new(shm.path().join("trash"), e.trash.db.clone());
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = trash.trash(&d, &uri("Project")).unwrap();
    assert!(!d.exists());
    assert_project(&item.stored_path(), when);
    trash.restore(item.id, &e.resolve()).unwrap();
    assert_project(&d, when);
    assert_eq!(count(trash.dir()), 0);
}

#[test]
fn delete_removes_content_and_row() {
    let e = env();
    let d = e.loc.join("d");
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("sub/f"), "x").unwrap();
    let item = e.trash(&d, "d").unwrap();
    e.trash.delete(item.id).unwrap();
    assert_eq!(count(e.trash.dir()), 0);
    assert!(e.trash.list().unwrap().is_empty());
    assert_eq!(e.trash.delete(item.id).unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn deleting_never_follows_symlinks_out_of_the_trash() {
    let e = env();
    let outside = e.loc.join("precious");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("file"), "keep me").unwrap();
    let d = e.loc.join("d");
    std::fs::create_dir(&d).unwrap();
    symlink(&outside, d.join("escape")).unwrap();
    symlink(outside.join("file"), d.join("filelink")).unwrap();
    let item = e.sandboxed().trash(&d, &uri("d")).unwrap();
    e.trash.delete(item.id).unwrap();
    assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"keep me");
    assert!(!item.stored_path().exists());
}

#[test]
fn remove_tree_handles_all_kinds() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f");
    std::fs::write(&f, "x").unwrap();
    remove_tree(&f).unwrap();
    remove_tree(&f).unwrap();
    let l = d.path().join("l");
    symlink("/nonexistent", &l).unwrap();
    remove_tree(&l).unwrap();
    std::fs::symlink_metadata(&l).unwrap_err();
    std::fs::create_dir_all(d.path().join("t/u")).unwrap();
    remove_tree(&d.path().join("t")).unwrap();
    assert!(!d.path().join("t").exists());
}

#[test]
fn remove_tree_reports_a_path_it_cannot_look_at() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f");
    std::fs::write(&f, "x").unwrap();
    assert_eq!(
        remove_tree(&f.join("inside")).unwrap_err().kind,
        ErrorKind::NotADirectory
    );
}

#[test]
fn empty_clears_items_and_strays() {
    let e = env();
    e.trash(&e.put("a", "x"), "a").unwrap();
    e.sandboxed().trash(&e.put("b", "x"), &uri("b")).unwrap();
    std::fs::write(e.trash.dir().join("stray-from-a-crash"), "x").unwrap();
    std::fs::create_dir(e.trash.dir().join(format!("{PARTIAL_PREFIX}1"))).unwrap();
    assert_eq!(e.trash.empty(&HashSet::new()).unwrap(), 2);
    assert!(e.trash.list().unwrap().is_empty());
    assert_eq!(count(e.trash.dir()), 0);
    assert!(e.loc.is_dir());
    assert_eq!(e.trash.empty(&HashSet::new()).unwrap(), 0);
}

#[test]
fn empty_never_sweeps_through_a_planted_link() {
    let e = env();
    let elsewhere = e.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let mine = elsewhere.join("mine.txt");
    std::fs::write(&mine, "keep").unwrap();
    std::fs::create_dir_all(e.trash.dir().parent().unwrap()).unwrap();
    symlink(&elsewhere, e.trash.dir()).unwrap();
    assert_eq!(e.trash.empty(&HashSet::new()).unwrap(), 0);
    assert_eq!(std::fs::read(&mine).unwrap(), b"keep");
}

fn age(e: &Env, id: i64, days: i64) {
    e.trash
        .db
        .lock()
        .execute(
            "UPDATE trash_items SET trashed_at = ?1 WHERE id = ?2",
            params![now_secs() - days * SECS_PER_DAY, id],
        )
        .unwrap();
}

#[test]
fn purge_removes_only_expired_items() {
    let e = env();
    let old = e.trash(&e.put("old", "x"), "old").unwrap();
    let old2 = e.sandboxed().trash(&e.put("old2", "x"), &uri("old2")).unwrap();
    let borderline = e.trash(&e.put("borderline", "x"), "borderline").unwrap();
    let fresh = e.trash(&e.put("fresh", "x"), "fresh").unwrap();
    for id in [old.id, old2.id] {
        age(&e, id, 31);
    }
    age(&e, borderline.id, 29);
    assert_eq!(e.trash.purge_expired().unwrap(), 2);
    let left: Vec<String> = e
        .trash
        .list()
        .unwrap()
        .iter()
        .map(|i| i.original_uri.to_string())
        .collect();
    assert_eq!(left.len(), 2);
    assert!(!left.iter().any(|u| u.contains("/old")));
    assert!(!old.stored_path().exists());
    assert!(!old2.stored_path().exists());
    assert!(borderline.stored_path().exists());
    assert_eq!(e.trash.purge_older_than(7).unwrap(), 1);
    assert_eq!(
        e.trash.purge_before(fresh.trashed_at, &HashSet::new()).unwrap(),
        0,
        "an item from the cutoff second is not older"
    );
    assert_eq!(
        e.trash
            .purge_before(fresh.trashed_at + 1, &HashSet::new())
            .unwrap(),
        1
    );
}

#[test]
fn total_size_adds_up() {
    let e = env();
    assert_eq!(e.trash.total_size().unwrap(), 0);
    e.trash(&e.put("f", "1234"), "f").unwrap();
    let d = e.loc.join("d");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(d.join("x"), "123456").unwrap();
    e.sandboxed().trash(&d, &uri("d")).unwrap();
    assert_eq!(e.trash.total_size().unwrap(), 10);
}

#[test]
fn tidy_removes_half_made_copies_only() {
    let e = env();
    let kept = e.trash(&e.put("kept", "x"), "kept").unwrap();
    std::fs::create_dir_all(e.trash.dir().join(format!("{PARTIAL_PREFIX}1/sub"))).unwrap();
    std::fs::write(e.trash.dir().join("no-row"), "x").unwrap();
    e.trash.tidy().unwrap();
    let mut expected = vec![kept.stored_name, "no-row".to_owned()];
    expected.sort();
    assert_eq!(names(e.trash.dir()), expected, "only half-made copies go");
    e.trash.tidy().unwrap();
    assert_eq!(names(e.trash.dir()), expected, "a second pass changes nothing");
}

#[test]
fn tidy_of_a_trash_folder_that_does_not_exist_is_fine() {
    let e = env();
    e.trash.tidy().unwrap();
    assert!(!e.trash.dir().exists());
}

#[test]
fn tidy_reports_a_trash_folder_it_cannot_read() {
    let e = env();
    std::fs::create_dir_all(e.trash.dir().parent().unwrap()).unwrap();
    std::fs::write(e.trash.dir(), "not a folder").unwrap();
    assert_eq!(e.trash.tidy().unwrap_err().kind, ErrorKind::NotADirectory);
}

#[test]
fn a_row_that_names_a_bin_is_an_item_of_the_trash_folder() {
    let e = env();
    let id = e.row_with_a_bin("s-old", "old");
    let item = e.trash.get(id).unwrap();
    assert_eq!(item.dir, e.trash.dir());
    assert_eq!(item.stored_path(), e.trash.dir().join("s-old"));
    assert_eq!(e.trash.list().unwrap(), vec![item]);
    let err = e.trash.restore(id, &e.resolve()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(e.trash.list().unwrap().is_empty(), "the stale row went");
    let other = e.row_with_a_bin("s-old2", "old2");
    e.trash.delete(other).unwrap();
    assert!(e.trash.list().unwrap().is_empty());
}

#[test]
fn what_a_bin_left_in_a_location_is_not_touched() {
    let e = env();
    let bin = e.loc.join(".lautta-trash");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("s-old"), "keep").unwrap();
    e.row_with_a_bin("s-old", "old");
    e.trash(&e.put("new", "x"), "new").unwrap();
    e.trash.tidy().unwrap();
    e.trash.empty(&HashSet::new()).unwrap();
    assert_eq!(std::fs::read(bin.join("s-old")).unwrap(), b"keep");
}

#[test]
fn the_size_is_taken_before_the_item_leaves_its_folder() {
    let e = env();
    let f = e.put("grows.txt", "1234");
    let trash = Trash {
        rename: |from, to| {
            move_without_replace(from, to)?;
            std::fs::write(to, "123456789").map_err(Into::into)
        },
        ..e.trash
    };
    let item = trash.trash(&f, &uri("grows.txt")).unwrap();
    assert_eq!(item.size, Some(4));
    assert_eq!(trash.list().unwrap()[0].size, Some(4));
}

fn stopped_while_trashing(e: &Env, path: &Path, rename: RenameFn) -> Trash {
    let stopping = Trash {
        rename,
        ..e.trash.clone()
    };
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stopping.trash(path, &uri("note.txt"))
    }));
    assert!(stopped.is_err(), "the stop happened");
    let reopened = Trash::new(e.trash.dir().to_owned(), e.trash.db.clone());
    reopened.tidy().unwrap();
    reopened
}

#[test]
fn a_stop_right_after_the_move_into_the_trash_keeps_the_item_in_recently_deleted() {
    let e = env();
    let path = e.put("note.txt", "only copy");
    let reopened = stopped_while_trashing(&e, &path, |from, to| {
        move_without_replace(from, to)?;
        panic!("stopped after the move")
    });
    assert!(!path.exists());
    let items = reopened.list().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].original_uri, uri("note.txt"));
    assert_eq!(reopened.restore(items[0].id, &e.resolve()).unwrap(), path);
    assert_eq!(std::fs::read(&path).unwrap(), b"only copy");
}

#[test]
fn a_stop_right_before_the_move_into_the_trash_leaves_the_item_in_its_folder_only() {
    let e = env();
    let path = e.put("note.txt", "only copy");
    let reopened = stopped_while_trashing(&e, &path, |_, _| panic!("stopped before the move"));
    assert_eq!(std::fs::read(&path).unwrap(), b"only copy");
    assert_eq!(reopened.list().unwrap(), []);
}

fn denied(_: &Path) -> std::io::Result<sys::FileStat> {
    Err(std::io::ErrorKind::PermissionDenied.into())
}

#[test]
fn a_trashed_item_that_cannot_be_looked_at_stays_in_recently_deleted_until_it_can() {
    let e = env();
    let path = e.put("note.txt", "only copy");
    let item = e.trash.trash(&path, &uri("note.txt")).unwrap();
    let blind = Trash {
        stat: denied,
        ..e.trash.clone()
    };
    blind.tidy().unwrap();
    let err = blind.restore(item.id, &e.resolve()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::PermissionDenied);
    let reopened = Trash::new(e.trash.dir().to_owned(), e.trash.db.clone());
    reopened.tidy().unwrap();
    assert_eq!(reopened.list().unwrap().len(), 1);
    assert_eq!(reopened.restore(item.id, &e.resolve()).unwrap(), path);
    assert_eq!(std::fs::read(&path).unwrap(), b"only copy");
}

#[test]
fn tidy_drops_an_item_whose_stored_file_is_gone() {
    let e = env();
    let path = e.put("note.txt", "only copy");
    let item = e.trash.trash(&path, &uri("note.txt")).unwrap();
    std::fs::remove_file(item.stored_path()).unwrap();
    e.trash.tidy().unwrap();
    assert!(e.trash.list().unwrap().is_empty());
}

#[test]
fn a_move_onto_another_disk_says_so_even_when_the_name_is_taken() {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir_in("/dev/shm").unwrap();
    let (from, to) = (here.path().join("f"), there.path().join("f"));
    std::fs::write(&from, "mine").unwrap();
    std::fs::write(&to, "theirs").unwrap();
    assert_eq!(
        move_without_replace(&from, &to).unwrap_err().kind,
        ErrorKind::CrossesDevice
    );
    assert_eq!(std::fs::read(&to).unwrap(), b"theirs");
}

fn no_flag(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(
        rustix::io::Errno::INVAL.raw_os_error(),
    ))
}

#[test]
fn a_disk_without_the_no_replace_rename_still_moves_into_the_trash_but_never_over_a_name() {
    let d = tempfile::tempdir().unwrap();
    let (from, to, taken) = (d.path().join("f"), d.path().join("g"), d.path().join("h"));
    std::fs::write(&from, "mine").unwrap();
    std::fs::write(&taken, "theirs").unwrap();
    assert_eq!(
        move_without_replace_with(&from, &taken, no_flag)
            .unwrap_err()
            .kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&taken).unwrap(), b"theirs");
    move_without_replace_with(&from, &to, no_flag).unwrap();
    assert!(!from.exists());
    assert_eq!(std::fs::read(&to).unwrap(), b"mine");
}

fn busy(_: &Path) -> Result<()> {
    Err(Error::kind(ErrorKind::Locked))
}

#[test]
fn a_stored_folder_is_opened_up_only_when_permission_stops_its_removal() {
    let d = tempfile::tempdir().unwrap();
    let stored = d.path().join("stored");
    std::fs::create_dir(&stored).unwrap();
    std::fs::set_permissions(&stored, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert_eq!(
        remove_stored_with(&stored, busy).unwrap_err().kind,
        ErrorKind::Locked
    );
    let mode = std::fs::metadata(&stored).unwrap().permissions().mode() & 0o777;
    std::fs::set_permissions(&stored, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(mode, 0o500);
}

fn at_first_progress(act: impl Fn() + Send + Sync + 'static) -> Watch {
    let once = std::sync::Once::new();
    Watch {
        progress: Arc::new(move |_, _| once.call_once(&act)),
        ..Watch::default()
    }
}

fn stopping_at_first_progress() -> Watch {
    let stop = Arc::new(Stop::default());
    let guard = Mutex::new(Some(StopOnDrop(Arc::clone(&stop))));
    Watch {
        stop,
        ..at_first_progress(move || drop(guard.lock().unwrap().take()))
    }
}

#[test]
fn the_trash_can_be_used_while_a_big_item_is_copied_into_it() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    let old = trash.trash(&e.put("old", "x"), &uri("old")).unwrap();
    let (during, other) = (trash.clone(), e.put("other", "y"));
    let used = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&used);
    let watch = at_first_progress(move || {
        let mut seen = seen.lock().unwrap();
        seen.push(during.list().unwrap().len());
        during.delete(old.id).unwrap();
        during.tidy().unwrap();
        during.empty(&HashSet::new()).unwrap();
        during.trash(&other, &uri("other")).unwrap();
        seen.push(during.list().unwrap().len());
    });
    let copied = trash.copy_in(&d, &uri("Project"), &watch).unwrap();
    assert_eq!(*used.lock().unwrap(), [1, 1]);
    assert_project(&d, when);
    let item = copied.finish().unwrap();
    assert!(!d.exists());
    assert_project(&item.stored_path(), when);
    assert_eq!(trash.list().unwrap().len(), 2);
}

#[test]
#[allow(clippy::significant_drop_tightening)]
fn a_copy_into_the_trash_reports_how_far_it_is() {
    let e = env();
    let d = e.loc.join("Project");
    project(&d);
    let told = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    let watch = Watch {
        progress: Arc::new(move |done, total| sink.lock().unwrap().push((done, total))),
        ..Watch::default()
    };
    e.sandboxed().copy_in(&d, &uri("Project"), &watch).unwrap();
    let told = told.lock().unwrap();
    assert!(told.windows(2).all(|w| w[0].0 <= w[1].0), "{told:?}");
    assert!(told.iter().all(|(_, total)| *total == Some(PROJECT_BYTES)));
    let last = told.last().unwrap().0;
    assert!((PROJECT_BYTES - 5..=PROJECT_BYTES).contains(&last), "{told:?}");
}

#[test]
fn the_progress_of_a_folder_adds_up_its_files() {
    let e = env();
    e.put("Two/a", "one");
    e.put("Two/b", "two");
    let told = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    let watch = Watch {
        progress: Arc::new(move |done, _| sink.lock().unwrap().push(done)),
        ..Watch::default()
    };
    e.sandboxed()
        .copy_in(&e.loc.join("Two"), &uri("Two"), &watch)
        .unwrap();
    assert_eq!(told.lock().unwrap().last(), Some(&6));
}

#[test]
fn the_progress_of_a_folder_counts_the_links_passed_on_the_way() {
    let e = env();
    let d = e.loc.join("Mixed");
    for i in 0..12 {
        e.put(&format!("Mixed/file {i}"), "one");
        symlink("nowhere", d.join(format!("link {i}"))).unwrap();
    }
    let sizes: Vec<(bool, u64)> = std::fs::read_dir(&d)
        .unwrap()
        .map(|entry| entry.unwrap().path().symlink_metadata().unwrap())
        .map(|meta| (meta.is_file(), meta.len()))
        .collect();
    let last_file = sizes.iter().rposition(|(file, _)| *file).unwrap();
    let passed = &sizes[..=last_file];
    assert!(passed.iter().any(|(file, _)| !file));
    let told = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    let watch = Watch {
        progress: Arc::new(move |done, _| sink.lock().unwrap().push(done)),
        ..Watch::default()
    };
    e.sandboxed().copy_in(&d, &uri("Mixed"), &watch).unwrap();
    let expected: u64 = passed.iter().map(|(_, size)| size).sum();
    assert_eq!(told.lock().unwrap().last(), Some(&expected));
}

#[test]
fn only_a_move_across_mounts_and_a_full_disk_have_another_way() {
    let e = env();
    let f = e.put("a.txt", "x");
    let denied = Trash {
        rename: |_, _| Err(Error::kind(ErrorKind::PermissionDenied)),
        ..e.trash.clone()
    };
    let moved = denied.move_in(&f, &uri("a.txt"), 1).unwrap_err();
    assert_eq!(moved.kind, ErrorKind::PermissionDenied);
    assert!(f.exists());
    let full = e.trash.with_free(0, &Arc::default());
    assert!(!full.space().unwrap().may_fit(1).unwrap());
    let nowhere = Trash::new(f.join("trash"), Db::open_in_memory().unwrap());
    assert!(nowhere.space().is_err(), "no folder is not a full disk");
}

#[test]
fn another_name_is_tried_only_when_the_first_is_taken() {
    let tried = |answers: Vec<Result<()>>| {
        let left = std::cell::RefCell::new(answers.into_iter());
        let calls = std::cell::Cell::new(0);
        let put = place_beside(Path::new("/d/a.txt"), false, &|_| {
            calls.set(calls.get() + 1);
            left.borrow_mut().next().unwrap_or(Ok(()))
        });
        (put.map_err(|e| e.kind), calls.get())
    };
    let taken = || Err(Error::kind(ErrorKind::AlreadyExists));
    let denied = || Err(Error::kind(ErrorKind::PermissionDenied));
    assert_eq!(tried(vec![denied()]), (Err(ErrorKind::PermissionDenied), 1));
    assert_eq!(
        tried(vec![taken(), denied()]),
        (Err(ErrorKind::PermissionDenied), 2)
    );
    assert_eq!(
        tried(vec![taken(), taken()]),
        (Ok(PathBuf::from("/d/a 3.txt")), 3)
    );
}

#[test]
fn a_stopped_copy_into_the_trash_leaves_the_item_and_no_half_copy() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    trash
        .copy_in(&d, &uri("Project"), &stopping_at_first_progress())
        .unwrap_err();
    assert_project(&d, when);
    assert_eq!(count(trash.dir()), 0);
    assert!(trash.list().unwrap().is_empty());
}

#[test]
fn a_finished_copy_that_is_given_up_leaves_the_item_where_it_was() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    drop(trash.copy_in(&d, &uri("Project"), &Watch::default()).unwrap());
    assert_project(&d, when);
    assert_eq!(count(trash.dir()), 0);
    assert!(trash.list().unwrap().is_empty());
    assert!(trash.underway().partials.is_empty());
}

#[test]
fn an_item_being_restored_cannot_be_deleted_or_restored_twice() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = trash.trash(&d, &uri("Project")).unwrap();
    let (during, loc, id) = (trash.clone(), e.loc.clone(), item.id);
    let refused = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&refused);
    let watch = at_first_progress(move || {
        let resolve = |u: &Uri| Some(loc.join(OsStr::from_bytes(u.path.as_bytes())));
        let mut seen = seen.lock().unwrap();
        seen.push(during.delete(id).unwrap_err().kind);
        seen.push(during.restore(id, &resolve).unwrap_err().kind);
        drop(seen);
        assert_eq!(during.empty(&HashSet::new()).unwrap(), 0);
        assert_eq!(during.purge_before(i64::MAX, &HashSet::new()).unwrap(), 0);
    });
    let copied = trash.copy_back(id, &e.resolve(), &watch).unwrap();
    assert_eq!(*refused.lock().unwrap(), [ErrorKind::Locked, ErrorKind::Locked]);
    assert!(!d.exists());
    assert_eq!(copied.finish().unwrap(), d);
    assert_project(&d, when);
    assert!(trash.list().unwrap().is_empty());
    assert_eq!(count(trash.dir()), 0);
}

#[test]
fn a_stopped_restore_leaves_the_item_in_the_trash_and_free_to_be_deleted() {
    let e = env();
    let trash = e.sandboxed();
    let d = e.loc.join("Project");
    let when = project(&d);
    let item = trash.trash(&d, &uri("Project")).unwrap();
    trash
        .copy_back(item.id, &e.resolve(), &stopping_at_first_progress())
        .unwrap_err();
    assert_eq!(count(&e.loc), 0, "no half copy");
    assert_project(&item.stored_path(), when);
    trash.delete(item.id).unwrap();
    assert!(trash.list().unwrap().is_empty());
}

#[test]
fn an_item_on_another_mount_needs_a_copy_both_ways() {
    let e = env();
    let f = e.put("four", "1234");
    assert!(!e.trash.needs_copy(&f).unwrap());
    let trash = e.sandboxed();
    assert!(trash.needs_copy(&f).unwrap());
    assert_eq!(trash.move_in(&f, &uri("four"), 4).unwrap(), Moved::NeedsCopy);
    assert!(trash.list().unwrap().is_empty());
    let item = trash.trash(&f, &uri("four")).unwrap();
    assert_eq!(trash.move_back(item.id, &e.resolve()).unwrap(), Moved::NeedsCopy);
    assert_eq!(trash.list().unwrap(), [item]);
    let missing = trash.needs_copy(&e.loc.join("gone")).unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);
}

#[test]
fn asking_whether_an_item_needs_a_copy_leaves_it_where_it_is() {
    let e = env();
    let d = e.loc.join("Project");
    std::fs::create_dir(&d).unwrap();
    assert!(!e.trash.needs_copy(&d).unwrap());
    assert!(d.exists() && e.trash.dir().exists());
    assert_eq!(count(e.trash.dir()), 0);
}

#[test]
fn weighing_counts_every_item_and_ends_when_stopped() {
    let e = env();
    let d = e.loc.join("Project");
    project(&d);
    let stop = Stop::default();
    let weight = Weight {
        bytes: PROJECT_BYTES,
        items: 5,
    };
    assert_eq!(weigh(&d, &stop).unwrap(), weight);
    assert!(look(&e.loc.join("gone"), &stop).is_err());
    assert_eq!(weigh(&e.loc.join("gone"), &stop).unwrap(), Weight::default());
    let stop = Arc::new(stop);
    drop(StopOnDrop(Arc::clone(&stop)));
    assert_eq!(weigh(&d, &stop).unwrap_err().kind, ErrorKind::Canceled);
}

#[test]
fn the_trash_says_whether_a_copy_fits() {
    let e = env();
    let asked = Arc::default();
    let trash = e.trash.with_free(100, &asked);
    let may_fit = |bytes| trash.space().unwrap().may_fit(bytes).unwrap();
    assert_eq!([may_fit(100), may_fit(101)], [true, false]);
}

#[test]
fn the_trash_says_whether_it_holds_something() {
    let e = env();
    assert!(!e.trash.holds_something());
    e.trash(&e.put("a", "1"), "a").unwrap();
    assert!(e.trash.holds_something());
}
