// SPDX-License-Identifier: LGPL-2.1-or-later
use super::*;
use crate::entry::{EntryFlags, Kind};
use crate::provider::{list_all, no_progress};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

fn setup() -> (tempfile::TempDir, LocalProvider) {
    let d = tempfile::tempdir().unwrap();
    let p = LocalProvider::new(d.path().to_path_buf());
    (d, p)
}

fn process_umask() -> u32 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("Umask:")).unwrap();
    u32::from_str_radix(line.trim(), 8).unwrap()
}

fn vp(s: &str) -> VPath {
    VPath::parse(s.as_bytes()).unwrap()
}

fn fd_of(path: &Path) -> OwnedFd {
    OwnedFd::from(File::open(path).unwrap())
}

fn names(entries: &[Entry]) -> Vec<String> {
    let mut v: Vec<String> = entries.iter().map(Entry::display_name).collect();
    v.sort();
    v
}

async fn batches(p: &LocalProvider, dir: &VPath) -> Result<Vec<Vec<Entry>>> {
    let (tx, mut rx) = mpsc::channel(1024);
    let res = p.list(dir, Lane::Interactive, tx).await;
    let mut out = Vec::new();
    while let Some(b) = rx.recv().await {
        out.push(b);
    }
    res.map(|()| out)
}

type ProgressLog = Arc<Mutex<Vec<(u64, Option<u64>)>>>;

fn recording_sink() -> (ProgressSink, ProgressLog) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l2 = Arc::clone(&log);
    (Arc::new(move |d, t| l2.lock().unwrap().push((d, t))), log)
}

fn fat_caps() -> Capabilities {
    FsKind::Vfat.capabilities()
}

fn read_only_provider(root: &Path) -> LocalProvider {
    let mut caps = Capabilities::default();
    caps.raw.insert(cap::RANDOM_READ.to_owned());
    LocalProvider::new(root.to_path_buf()).with_capabilities(caps)
}

#[test]
fn capabilities_come_from_the_filesystem() {
    let (_d, p) = setup();
    let c = p.capabilities();
    for f in [
        cap::WRITE,
        cap::RANDOM_READ,
        cap::CHECKSUMS,
        cap::SPACE_INFO,
        cap::SET_MTIME,
        cap::SERVER_COPY,
        cap::SYMLINKS,
        cap::RESUME_UPLOAD,
    ] {
        assert!(c.has(f), "{f}");
    }
    assert!(!c.has(cap::TRASH));
    assert!(p.with_capability(cap::TRASH).capabilities().has(cap::TRASH));
}

#[test]
fn real_path_stays_under_root() {
    let (d, p) = setup();
    assert_eq!(p.real_path(&VPath::root()), d.path());
    assert_eq!(p.real_path(&vp("a/b")), d.path().join("a/b"));
    VPath::parse(b"../etc/passwd").unwrap_err();
    assert_eq!(p.real_path(&vp("a/./b//c")), d.path().join("a/b/c"));
}

#[tokio::test]
async fn listing_is_batched_to_256() {
    let (d, p) = setup();
    for i in 0..600 {
        std::fs::write(d.path().join(format!("f{i:03}")), "").unwrap();
    }
    let b = batches(&p, &VPath::root()).await.unwrap();
    let sizes: Vec<usize> = b.iter().map(Vec::len).collect();
    assert_eq!(sizes, [256, 256, 88]);
    let all: Vec<Entry> = b.into_iter().flatten().collect();
    assert_eq!(names(&all).len(), 600);
}

#[tokio::test]
async fn custom_batch_size_and_empty_dir() {
    let (d, p) = setup();
    assert!(batches(&p, &VPath::root()).await.unwrap().is_empty());
    for i in 0..5 {
        std::fs::write(d.path().join(format!("f{i}")), "").unwrap();
    }
    let sizes: Vec<usize> = batches(&p.with_batch(2), &VPath::root())
        .await
        .unwrap()
        .iter()
        .map(Vec::len)
        .collect();
    assert_eq!(sizes, [2, 2, 1]);
}

#[tokio::test]
async fn listing_reports_entry_details() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a.txt"), "hello").unwrap();
    std::fs::write(d.path().join(".hidden"), "").unwrap();
    std::fs::create_dir(d.path().join("sub")).unwrap();
    symlink("sub", d.path().join("to-sub")).unwrap();
    let all = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(names(&all), [".hidden", "a.txt", "sub", "to-sub"]);
    let get = |n: &str| all.iter().find(|e| e.display_name() == n).unwrap();
    assert_eq!(get("a.txt").kind, Kind::File);
    assert_eq!(get("a.txt").size, Some(5));
    assert!(get(".hidden").is_hidden());
    assert_eq!(get("sub").kind, Kind::Dir);
    assert_eq!(get("to-sub").kind, Kind::Symlink);
    assert!(get("to-sub").is_dir());
    assert!(get("a.txt").modified.is_some());
}

#[tokio::test]
async fn listing_inside_a_subfolder() {
    let (d, p) = setup();
    std::fs::create_dir_all(d.path().join("x/y")).unwrap();
    std::fs::write(d.path().join("x/y/inner"), "1").unwrap();
    std::fs::write(d.path().join("outer"), "1").unwrap();
    let all = list_all(&p, &vp("x/y"), Lane::Bulk).await.unwrap();
    assert_eq!(names(&all), ["inner"]);
}

#[tokio::test]
async fn non_utf8_names_survive_listing_and_stat() {
    let (d, p) = setup();
    let raw = b"caf\xe9 \xff.txt";
    std::fs::write(d.path().join(OsStr::from_bytes(raw)), "x").unwrap();
    let all = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, raw);
    assert!(all[0].flags.contains(EntryFlags::NAME_NOT_UTF8));
    let path = VPath::parse(raw).unwrap();
    let e = p.stat(&path, false, Lane::Interactive).await.unwrap();
    assert_eq!(e.name, raw);
    assert_eq!(e.size, Some(1));
}

#[tokio::test]
async fn listing_errors() {
    let (d, p) = setup();
    std::fs::write(d.path().join("file"), "").unwrap();
    let e = batches(&p, &vp("missing")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let e = batches(&p, &vp("file")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotADirectory);
}

#[tokio::test]
async fn listing_stops_when_the_consumer_goes_away() {
    let (d, p) = setup();
    for i in 0..50 {
        std::fs::write(d.path().join(format!("f{i}")), "").unwrap();
    }
    let (tx, mut rx) = mpsc::channel(1);
    let p = p.with_batch(1);
    let task = tokio::spawn(async move { p.list(&VPath::root(), Lane::Interactive, tx).await });
    assert!(rx.recv().await.is_some());
    drop(rx);
    let res = task.await.unwrap();
    assert_eq!(res.unwrap_err().kind, ErrorKind::Canceled);
}

#[tokio::test]
async fn permission_denied_is_reported_when_not_root() {
    use std::os::unix::fs::PermissionsExt;
    if sys::effective_ids().0 == 0 {
        return;
    }
    let (d, p) = setup();
    let locked = d.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let e = batches(&p, &vp("locked")).await.unwrap_err();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(e.kind, ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn listing_waits_for_a_shared_permit() {
    let sem = new_io_semaphore();
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("f"), "").unwrap();
    let p = LocalProvider::new(d.path().to_path_buf()).with_semaphore(Arc::clone(&sem));
    let held = Arc::clone(&sem)
        .acquire_many_owned(IO_PERMITS.to_u32())
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let pc = p.clone();
    let task = tokio::spawn(async move { pc.list(&VPath::root(), Lane::Interactive, tx).await });
    let early = tokio::time::timeout(Duration::from_millis(150), rx.recv()).await;
    assert!(early.is_err(), "listing ran without a permit");
    drop(held);
    let batch = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap();
    assert_eq!(batch.unwrap().len(), 1);
    task.await.unwrap().unwrap();
    assert_eq!(sem.available_permits(), IO_PERMITS);
}

#[tokio::test]
async fn symlinks_leaving_the_sandbox_are_flagged() {
    let (d, p) = setup();
    symlink("/nonexistent-outside/secret", d.path().join("escape")).unwrap();
    symlink("nothing-here", d.path().join("broken")).unwrap();
    let all = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    let escape = all.iter().find(|e| e.name == b"escape").unwrap();
    assert!(escape.flags.contains(EntryFlags::NOT_ACCESSIBLE));
    assert_eq!(escape.target_kind, Kind::Unknown);
    assert!(!escape.is_dir());
    let broken = all.iter().find(|e| e.name == b"broken").unwrap();
    assert!(!broken.flags.contains(EntryFlags::NOT_ACCESSIBLE));
    assert!(broken.flags.contains(EntryFlags::TARGET_UNKNOWN));
}

#[tokio::test]
async fn owner_names_come_from_the_injected_tables() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f");
    std::fs::write(&f, "x").unwrap();
    let st = sys::stat(&f, true).unwrap();
    let tables = tempfile::tempdir().unwrap();
    std::fs::write(
        tables.path().join("passwd"),
        format!("tester:x:{}:{}\n", st.uid, st.gid),
    )
    .unwrap();
    std::fs::write(tables.path().join("group"), format!("testers:x:{}:\n", st.gid)).unwrap();
    let names = Arc::new(Names::from_files(
        tables.path().join("passwd"),
        tables.path().join("group"),
    ));
    let p = LocalProvider::new(d.path().to_path_buf()).with_names(names);
    let e = p.stat(&vp("f"), false, Lane::Interactive).await.unwrap();
    assert_eq!(e.owner.as_deref(), Some("tester"));
    assert_eq!(e.group.as_deref(), Some("testers"));
}

#[tokio::test]
#[allow(clippy::many_single_char_names)]
async fn stat_follow_and_nofollow() {
    let (d, p) = setup();
    std::fs::write(d.path().join("t"), "12345").unwrap();
    symlink("t", d.path().join("l")).unwrap();
    let l = p.stat(&vp("l"), false, Lane::Interactive).await.unwrap();
    assert_eq!(l.kind, Kind::Symlink);
    assert_eq!(l.target_kind, Kind::File);
    let t = p.stat(&vp("l"), true, Lane::Interactive).await.unwrap();
    assert_eq!(t.kind, Kind::File);
    assert_eq!(t.size, Some(5));
    assert_eq!(t.name, b"l");
    let root = p.stat(&VPath::root(), false, Lane::Interactive).await.unwrap();
    assert_eq!(root.kind, Kind::Dir);
    let e = p.stat(&vp("nope"), false, Lane::Interactive).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn read_link_returns_raw_bytes() {
    let (d, p) = setup();
    let target = OsStr::from_bytes(b"../caf\xe9");
    symlink(target, d.path().join("l")).unwrap();
    assert_eq!(p.read_link(&vp("l")).await.unwrap(), b"../caf\xe9");
    std::fs::write(d.path().join("f"), "").unwrap();
    assert_eq!(
        p.read_link(&vp("f")).await.unwrap_err().kind,
        ErrorKind::InvalidArgument
    );
    assert_eq!(
        p.read_link(&vp("zz")).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn make_dir_exclusive_and_idempotent() {
    let (d, p) = setup();
    p.make_dir(&vp("a"), true).await.unwrap();
    assert!(d.path().join("a").is_dir());
    assert_eq!(
        p.make_dir(&vp("a"), true).await.unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    p.make_dir(&vp("a"), false).await.unwrap();
    std::fs::write(d.path().join("f"), "").unwrap();
    assert_eq!(
        p.make_dir(&vp("f"), false).await.unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        p.make_dir(&vp("x/y"), true).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn make_file_is_exclusive() {
    let (d, p) = setup();
    p.make_file(&vp("new.txt")).await.unwrap();
    assert_eq!(std::fs::metadata(d.path().join("new.txt")).unwrap().len(), 0);
    std::fs::write(d.path().join("new.txt"), "keep").unwrap();
    assert_eq!(
        p.make_file(&vp("new.txt")).await.unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(d.path().join("new.txt")).unwrap(), b"keep");
    assert_eq!(
        p.make_file(&vp("nodir/f")).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn remove_file_and_dir_errors() {
    let (d, p) = setup();
    std::fs::create_dir_all(d.path().join("dir/sub")).unwrap();
    std::fs::write(d.path().join("f"), "").unwrap();
    assert_eq!(
        p.remove_file(&vp("dir")).await.unwrap_err().kind,
        ErrorKind::IsADirectory
    );
    assert_eq!(
        p.remove_file(&VPath::root()).await.unwrap_err().kind,
        ErrorKind::IsADirectory
    );
    assert_eq!(
        p.remove_dir(&vp("dir")).await.unwrap_err().kind,
        ErrorKind::DirectoryNotEmpty
    );
    assert_eq!(
        p.remove_dir(&vp("f")).await.unwrap_err().kind,
        ErrorKind::NotADirectory
    );
    assert_eq!(
        p.remove_dir(&VPath::root()).await.unwrap_err().kind,
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        p.remove_file(&vp("gone")).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    p.remove_file(&vp("f")).await.unwrap();
    assert_eq!(
        p.remove_tree(&vp("dir")).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert!(p.capabilities().has(cap::WRITE) && !p.capabilities().has(cap::RECURSIVE_DELETE));
    p.remove_dir(&vp("dir/sub")).await.unwrap();
    p.remove_dir(&vp("dir")).await.unwrap();
    assert!(!d.path().join("dir").exists() && !d.path().join("f").exists());
}

#[tokio::test]
async fn removing_a_link_leaves_its_target() {
    let (d, p) = setup();
    std::fs::create_dir(d.path().join("real")).unwrap();
    std::fs::write(d.path().join("real/keep"), "x").unwrap();
    symlink("real", d.path().join("l")).unwrap();
    p.remove_file(&vp("l")).await.unwrap();
    assert!(d.path().join("real/keep").exists());
    assert!(!d.path().join("l").exists());
}

#[tokio::test]
async fn read_only_provider_refuses_every_write() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("f"), "x").unwrap();
    let p = read_only_provider(d.path());
    let ro = |r: Result<()>| assert_eq!(r.unwrap_err().kind, ErrorKind::ReadOnlyFilesystem);
    ro(p.make_dir(&vp("d"), true).await);
    ro(p.make_file(&vp("n")).await);
    ro(p.remove_file(&vp("f")).await);
    ro(p.remove_dir(&vp("f")).await);
    ro(p.rename(&vp("f"), &vp("g"), RenameMode::NoReplace).await);
    ro(p.set_attributes(&vp("f"), AttributeChanges::default()).await);
    ro(p.make_symlink(b"f", &vp("l")).await);
    ro(p.make_hardlink(&vp("f"), &vp("h")).await);
    ro(p.open_local_write(&vp("w"), &WriteOptions::default())
        .await
        .map(|_| ()));
    ro(p.upload_from(
        fd_of(&d.path().join("f")),
        &vp("u"),
        WriteOptions::default(),
        no_progress(),
    )
    .await);
    ro(
        p.server_copy(&vp("f"), &vp("c"), CopyOptions::default(), no_progress())
            .await,
    );
    assert!(d.path().join("f").exists());
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    assert_eq!(
        p.stat(&vp("f"), false, Lane::Interactive).await.unwrap().size,
        Some(1)
    );
}

#[tokio::test]
async fn rename_no_replace_refuses_collision_and_keeps_both() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a"), "A").unwrap();
    std::fs::write(d.path().join("b"), "B").unwrap();
    let e = p
        .rename(&vp("a"), &vp("b"), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(d.path().join("a")).unwrap(), b"A");
    assert_eq!(std::fs::read(d.path().join("b")).unwrap(), b"B");
    p.rename(&vp("a"), &vp("c"), RenameMode::NoReplace).await.unwrap();
    assert_eq!(std::fs::read(d.path().join("c")).unwrap(), b"A");
    assert!(!d.path().join("a").exists());
}

#[tokio::test]
async fn rename_replace_overwrites() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a"), "A").unwrap();
    std::fs::write(d.path().join("b"), "B").unwrap();
    p.rename(&vp("a"), &vp("b"), RenameMode::Replace).await.unwrap();
    assert_eq!(std::fs::read(d.path().join("b")).unwrap(), b"A");
    assert!(!d.path().join("a").exists());
}

#[tokio::test]
async fn rename_moves_directories_and_checks_errors() {
    let (d, p) = setup();
    std::fs::create_dir_all(d.path().join("src/inner")).unwrap();
    std::fs::write(d.path().join("src/inner/f"), "x").unwrap();
    std::fs::create_dir(d.path().join("dest")).unwrap();
    p.rename(&vp("src"), &vp("dest/moved"), RenameMode::NoReplace)
        .await
        .unwrap();
    assert!(d.path().join("dest/moved/inner/f").exists());
    let e = p
        .rename(&vp("dest"), &vp("dest/moved/inner/dest"), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidArgument);
    let e = p
        .rename(&vp("nope"), &vp("x"), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let e = p
        .rename(&VPath::root(), &vp("x"), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidArgument);
}

#[tokio::test]
async fn rename_with_non_utf8_names() {
    let (d, p) = setup();
    std::fs::write(d.path().join(OsStr::from_bytes(b"caf\xe9")), "x").unwrap();
    let to = VPath::parse(b"\xff\xfe").unwrap();
    p.rename(&VPath::parse(b"caf\xe9").unwrap(), &to, RenameMode::NoReplace)
        .await
        .unwrap();
    let all = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(all[0].name, b"\xff\xfe");
}

fn ci_provider(root: &Path) -> LocalProvider {
    LocalProvider::new(root.to_path_buf()).with_capabilities(fat_caps())
}

#[tokio::test]
async fn case_only_rename_on_a_fat_provider_leaves_no_temporary_name() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("photo.jpg"), "data").unwrap();
    let p = ci_provider(d.path());
    p.rename(&vp("photo.jpg"), &vp("PHOTO.jpg"), RenameMode::NoReplace)
        .await
        .unwrap();
    let all = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(names(&all), ["PHOTO.jpg"], "no temporary name may remain");
    assert_eq!(std::fs::read(d.path().join("PHOTO.jpg")).unwrap(), b"data");
}

#[tokio::test]
async fn case_only_rename_of_a_folder_with_unicode_letters() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("\u{e9}t\u{e9}")).unwrap();
    std::fs::write(d.path().join("\u{e9}t\u{e9}/f"), "x").unwrap();
    let p = ci_provider(d.path());
    p.rename(&vp("\u{e9}t\u{e9}"), &vp("\u{c9}T\u{c9}"), RenameMode::NoReplace)
        .await
        .unwrap();
    assert!(d.path().join("\u{c9}T\u{c9}/f").exists());
    assert!(!d.path().join("\u{e9}t\u{e9}").exists());
}

#[tokio::test]
async fn case_only_rename_does_not_clobber_a_different_file() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.txt"), "lower").unwrap();
    std::fs::write(d.path().join("A.TXT"), "upper").unwrap();
    let p = ci_provider(d.path());
    let e = p
        .rename(&vp("a.txt"), &vp("A.TXT"), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(d.path().join("a.txt")).unwrap(), b"lower");
    assert_eq!(std::fs::read(d.path().join("A.TXT")).unwrap(), b"upper");
    p.rename(&vp("a.txt"), &vp("A.TXT"), RenameMode::Replace)
        .await
        .unwrap();
    assert_eq!(std::fs::read(d.path().join("A.TXT")).unwrap(), b"lower");
    assert!(!d.path().join("a.txt").exists());
}

#[tokio::test]
async fn case_only_rename_with_an_unrelated_name_is_a_normal_rename() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "x").unwrap();
    let p = ci_provider(d.path());
    p.rename(&vp("a"), &vp("b"), RenameMode::NoReplace).await.unwrap();
    assert!(d.path().join("b").exists());
}

#[test]
fn case_only_detection() {
    let p = |s: &str| PathBuf::from(s);
    assert!(is_case_only_change(&p("/r/a.txt"), &p("/r/A.TXT")));
    assert!(!is_case_only_change(&p("/r/a.txt"), &p("/r/a.txt")));
    assert!(!is_case_only_change(&p("/r/a.txt"), &p("/r/b.txt")));
    assert!(!is_case_only_change(&p("/r/a.txt"), &p("/q/A.TXT")));
    assert!(is_case_only_change(
        Path::new(OsStr::from_bytes(b"/r/\xffa")),
        Path::new(OsStr::from_bytes(b"/r/\xffA"))
    ));
}

#[test]
fn case_rename_restores_the_name_when_the_second_step_fails() {
    let d = tempfile::tempdir().unwrap();
    let from = d.path().join("a.txt");
    std::fs::write(&from, "x").unwrap();
    let to = d.path().join("missing/A.TXT");
    let r = rename_case_only(&from, &to, RenameMode::NoReplace);
    assert!(r.is_err());
    assert_eq!(std::fs::read(&from).unwrap(), b"x");
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
}

#[test]
#[allow(clippy::many_single_char_names)]
fn noreplace_fallback_behaves_like_the_syscall() {
    let d = tempfile::tempdir().unwrap();
    let (a, b, c) = (d.path().join("a"), d.path().join("b"), d.path().join("c"));
    std::fs::write(&a, "A").unwrap();
    std::fs::write(&b, "B").unwrap();
    let e = rename_noreplace_fallback(&a, &b, &DISK_RENAMES).unwrap_err();
    assert_eq!(e.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&a).unwrap(), b"A");
    assert_eq!(std::fs::read(&b).unwrap(), b"B");
    rename_noreplace_fallback(&a, &c, &DISK_RENAMES).unwrap();
    assert!(!a.exists());
    assert_eq!(std::fs::read(&c).unwrap(), b"A");
    let (x, y) = (d.path().join("x"), d.path().join("y"));
    std::fs::create_dir(&x).unwrap();
    std::fs::create_dir(&y).unwrap();
    assert_eq!(
        rename_noreplace_fallback(&x, &y, &DISK_RENAMES).unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    let z = d.path().join("z");
    rename_noreplace_fallback(&x, &z, &DISK_RENAMES).unwrap();
    assert!(z.is_dir() && !x.exists());
    symlink("target", d.path().join("l")).unwrap();
    rename_noreplace_fallback(&d.path().join("l"), &d.path().join("l2"), &DISK_RENAMES).unwrap();
    assert_eq!(
        std::fs::read_link(d.path().join("l2")).unwrap(),
        Path::new("target")
    );
    assert_eq!(
        rename_noreplace_fallback(&d.path().join("none"), &d.path().join("q"), &DISK_RENAMES)
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn set_attributes_changes_mode_and_mtime() {
    let (d, p) = setup();
    std::fs::write(d.path().join("f"), "x").unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_mins(25_000_000);
    p.set_attributes(
        &vp("f"),
        AttributeChanges {
            mode: Some(0o600),
            modified: Some(when),
        },
    )
    .await
    .unwrap();
    let e = p.stat(&vp("f"), false, Lane::Interactive).await.unwrap();
    assert_eq!(e.mode, Some(0o600));
    assert_eq!(e.modified, Some(when));
    p.set_attributes(
        &vp("f"),
        AttributeChanges {
            mode: None,
            modified: Some(when + Duration::from_mins(1)),
        },
    )
    .await
    .unwrap();
    let e = p.stat(&vp("f"), false, Lane::Interactive).await.unwrap();
    assert_eq!(e.mode, Some(0o600), "mode untouched when not requested");
    assert_eq!(e.modified, Some(when + Duration::from_mins(1)));
    let missing = p
        .set_attributes(
            &vp("nope"),
            AttributeChanges {
                mode: Some(0o600),
                modified: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn set_attributes_respects_capabilities_and_links() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("f"), "x").unwrap();
    std::fs::set_permissions(d.path().join("f"), std::fs::Permissions::from_mode(0o644)).unwrap();
    symlink("f", d.path().join("l")).unwrap();
    let fat = ci_provider(d.path());
    let e = fat
        .set_attributes(
            &vp("f"),
            AttributeChanges {
                mode: Some(0o600),
                modified: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    let p = LocalProvider::new(d.path().to_path_buf());
    let e = p
        .set_attributes(
            &vp("l"),
            AttributeChanges {
                mode: Some(0o600),
                modified: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    let m = std::fs::metadata(d.path().join("f")).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o644);
}

#[tokio::test]
async fn symlinks_and_hardlinks() {
    let (d, p) = setup();
    std::fs::write(d.path().join("f"), "content").unwrap();
    p.make_symlink(b"f", &vp("sl")).await.unwrap();
    assert_eq!(p.read_link(&vp("sl")).await.unwrap(), b"f");
    p.make_symlink(b"caf\xe9/\xff", &vp("sl2")).await.unwrap();
    assert_eq!(p.read_link(&vp("sl2")).await.unwrap(), b"caf\xe9/\xff");
    p.make_hardlink(&vp("f"), &vp("hl")).await.unwrap();
    let a = sys::stat(&d.path().join("f"), true).unwrap();
    let b = sys::stat(&d.path().join("hl"), true).unwrap();
    assert_eq!((a.dev, a.ino), (b.dev, b.ino));
    assert_eq!(a.nlink, 2);
    assert_eq!(
        p.make_symlink(b"f", &vp("sl")).await.unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        p.make_hardlink(&vp("f"), &vp("hl")).await.unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        p.make_hardlink(&vp("none"), &vp("h2")).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        p.make_symlink(b"", &vp("empty")).await.unwrap_err().kind,
        ErrorKind::InvalidArgument
    );
}

#[tokio::test]
async fn fat_has_no_links() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("f"), "x").unwrap();
    let p = ci_provider(d.path());
    assert_eq!(
        p.make_symlink(b"f", &vp("l")).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        p.make_hardlink(&vp("f"), &vp("h")).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn open_read_gives_random_access() {
    let (d, p) = setup();
    std::fs::write(d.path().join("f"), b"0123456789").unwrap();
    let h = p.open_read(&vp("f"), Lane::Stream).await.unwrap();
    assert_eq!(h.size(), Some(10));
    assert_eq!(h.read_at(3, 4).await.unwrap(), b"3456");
    assert_eq!(h.read_at(8, 100).await.unwrap(), b"89");
    assert!(h.read_at(10, 4).await.unwrap().is_empty());
    h.read_ahead(0, 10).await.unwrap();
    assert_eq!(
        crate::provider::read_all(h.as_ref(), 1000).await.unwrap(),
        b"0123456789"
    );
    assert_eq!(crate::provider::read_all(h.as_ref(), 4).await.unwrap(), b"0123");
}

#[tokio::test]
async fn open_read_errors() {
    let (d, p) = setup();
    std::fs::create_dir(d.path().join("dir")).unwrap();
    assert_eq!(
        p.open_read(&vp("dir"), Lane::Stream).await.err().unwrap().kind,
        ErrorKind::IsADirectory
    );
    assert_eq!(
        p.open_read(&vp("none"), Lane::Stream).await.err().unwrap().kind,
        ErrorKind::NotFound
    );
}

fn big(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 249).to_u8()).collect()
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)]
async fn upload_creates_and_reports_progress() {
    let (d, p) = setup();
    let data = big(3_000_000);
    let srcdir = tempfile::tempdir().unwrap();
    std::fs::write(srcdir.path().join("s"), &data).unwrap();
    let (sink, log) = recording_sink();
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_400_000_000);
    let opts = WriteOptions {
        modified: Some(when),
        mode: Some(0o640),
        ..WriteOptions::default()
    };
    p.upload_from(fd_of(&srcdir.path().join("s")), &vp("out"), opts, sink)
        .await
        .unwrap();
    assert_eq!(std::fs::read(d.path().join("out")).unwrap(), data);
    let e = p.stat(&vp("out"), false, Lane::Interactive).await.unwrap();
    assert_eq!(e.modified, Some(when));
    assert_eq!(e.mode.map(|m| m & 0o777), Some(0o640 & !process_umask()));
    let log = log.lock().unwrap();
    assert_eq!(log.last().map(|l| l.0), Some(3_000_000));
    assert_eq!(log.last().and_then(|l| l.1), Some(3_000_000));
}

#[tokio::test]
async fn upload_create_refuses_existing_and_truncate_replaces() {
    let (d, p) = setup();
    let src = d.path().join("src");
    std::fs::write(&src, "new").unwrap();
    std::fs::write(d.path().join("dst"), "old content").unwrap();
    let e = p
        .upload_from(fd_of(&src), &vp("dst"), WriteOptions::default(), no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(d.path().join("dst")).unwrap(), b"old content");
    let opts = WriteOptions {
        disposition: Disposition::Truncate,
        ..WriteOptions::default()
    };
    p.upload_from(fd_of(&src), &vp("dst"), opts, no_progress())
        .await
        .unwrap();
    assert_eq!(std::fs::read(d.path().join("dst")).unwrap(), b"new");
}

#[tokio::test]
async fn upload_to_missing_folder_or_over_a_directory_fails() {
    let (d, p) = setup();
    let src = d.path().join("src");
    std::fs::write(&src, "x").unwrap();
    std::fs::create_dir(d.path().join("dir")).unwrap();
    let e = p
        .upload_from(
            fd_of(&src),
            &vp("nodir/f"),
            WriteOptions::default(),
            no_progress(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let opts = WriteOptions {
        disposition: Disposition::Truncate,
        ..WriteOptions::default()
    };
    let e = p
        .upload_from(fd_of(&src), &vp("dir"), opts, no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::IsADirectory);
}

#[tokio::test]
async fn upload_resume_appends_after_the_partial_prefix() {
    let (d, p) = setup();
    let data = big(10_000);
    std::fs::write(d.path().join("src"), &data).unwrap();
    let mut partial = data[..4000].to_vec();
    partial.extend_from_slice(b"JUNKJUNK");
    std::fs::write(d.path().join("dst"), &partial).unwrap();
    let (sink, log) = recording_sink();
    let opts = WriteOptions {
        disposition: Disposition::Resume,
        offset: 4000,
        ..WriteOptions::default()
    };
    p.upload_from(fd_of(&d.path().join("src")), &vp("dst"), opts, sink)
        .await
        .unwrap();
    assert_eq!(std::fs::read(d.path().join("dst")).unwrap(), data);
    assert_eq!(log.lock().unwrap().last(), Some(&(10_000, Some(10_000))));
}

#[tokio::test]
async fn upload_resume_with_a_too_short_partial_is_rejected() {
    let (d, p) = setup();
    std::fs::write(d.path().join("src"), big(100)).unwrap();
    std::fs::write(d.path().join("dst"), "abc").unwrap();
    let opts = WriteOptions {
        disposition: Disposition::Resume,
        offset: 50,
        ..WriteOptions::default()
    };
    let e = p
        .upload_from(fd_of(&d.path().join("src")), &vp("dst"), opts, no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidArgument);
    assert_eq!(std::fs::read(d.path().join("dst")).unwrap(), b"abc");
}

#[tokio::test]
async fn upload_from_a_pipe() {
    let (d, p) = setup();
    let (r, w) = rustix::pipe::pipe().unwrap();
    let data = big(30_000);
    Write::write_all(&mut File::from(w), &data).unwrap();
    p.upload_from(r, &vp("piped"), WriteOptions::default(), no_progress())
        .await
        .unwrap();
    assert_eq!(std::fs::read(d.path().join("piped")).unwrap(), data);
}

#[tokio::test]
async fn download_copies_into_the_given_fd() {
    let (d, p) = setup();
    let data = big(1_234_567);
    std::fs::write(d.path().join("remote"), &data).unwrap();
    let out = d.path().join("local.part");
    let dst = OwnedFd::from(File::create(&out).unwrap());
    let (sink, log) = recording_sink();
    p.download_into(&vp("remote"), dst, ReadOptions::default(), sink)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), data);
    assert_eq!(log.lock().unwrap().last(), Some(&(1_234_567, Some(1_234_567))));
}

#[tokio::test]
async fn download_resumes_at_an_offset() {
    let (d, p) = setup();
    let data = big(9000);
    std::fs::write(d.path().join("remote"), &data).unwrap();
    let out = d.path().join("local.part");
    std::fs::write(&out, &data[..3000]).unwrap();
    let f = OpenOptions::new().write(true).open(&out).unwrap();
    p.download_into(
        &vp("remote"),
        OwnedFd::from(f),
        ReadOptions { offset: 3000 },
        no_progress(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), data);
}

#[tokio::test]
async fn download_errors() {
    let (d, p) = setup();
    std::fs::create_dir(d.path().join("dir")).unwrap();
    let dst = || OwnedFd::from(File::create(d.path().join("o")).unwrap());
    let e = p
        .download_into(&vp("dir"), dst(), ReadOptions::default(), no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::IsADirectory);
    let e = p
        .download_into(&vp("none"), dst(), ReadOptions::default(), no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn download_into_a_full_device_reports_no_space() {
    let full = OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("host tests need /dev/full");
    let (d, p) = setup();
    std::fs::write(d.path().join("remote"), big(100_000)).unwrap();
    let e = p
        .download_into(
            &vp("remote"),
            OwnedFd::from(full),
            ReadOptions::default(),
            no_progress(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NoSpace);
}

#[tokio::test]
async fn server_copy_copies_content_mode_and_mtime() {
    let (d, p) = setup();
    let data = big(500_000);
    std::fs::write(d.path().join("a"), &data).unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_300_000_000);
    p.set_attributes(
        &vp("a"),
        AttributeChanges {
            mode: Some(0o640),
            modified: Some(when),
        },
    )
    .await
    .unwrap();
    p.server_copy(
        &vp("a"),
        &vp("b"),
        CopyOptions {
            replace: false,
            preserve_mtime: true,
        },
        no_progress(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(d.path().join("b")).unwrap(), data);
    assert_eq!(std::fs::read(d.path().join("a")).unwrap(), data);
    let e = p.stat(&vp("b"), false, Lane::Interactive).await.unwrap();
    assert_eq!(e.modified, Some(when));
    assert_eq!(e.mode.map(|m| m & 0o777), Some(0o640 & !process_umask()));
    p.server_copy(&vp("a"), &vp("c"), CopyOptions::default(), no_progress())
        .await
        .unwrap();
    let c = p.stat(&vp("c"), false, Lane::Interactive).await.unwrap();
    assert_ne!(c.modified, Some(when), "mtime is only preserved on request");
}

#[tokio::test]
async fn server_copy_collisions_and_replace() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a"), "A").unwrap();
    std::fs::write(d.path().join("b"), "B").unwrap();
    let e = p
        .server_copy(&vp("a"), &vp("b"), CopyOptions::default(), no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(d.path().join("b")).unwrap(), b"B");
    p.server_copy(
        &vp("a"),
        &vp("b"),
        CopyOptions {
            replace: true,
            preserve_mtime: false,
        },
        no_progress(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(d.path().join("b")).unwrap(), b"A");
    let leftovers: Vec<_> = std::fs::read_dir(d.path()).unwrap().collect();
    assert_eq!(leftovers.len(), 2, "no temporary files remain");
}

#[tokio::test]
async fn server_copy_errors_leave_nothing_behind() {
    let (d, p) = setup();
    std::fs::create_dir(d.path().join("dir")).unwrap();
    std::fs::write(d.path().join("f"), "x").unwrap();
    let k = |r: Result<()>| r.unwrap_err().kind;
    assert_eq!(
        k(
            p.server_copy(&vp("dir"), &vp("d2"), CopyOptions::default(), no_progress())
                .await
        ),
        ErrorKind::IsADirectory
    );
    assert_eq!(
        k(
            p.server_copy(&vp("none"), &vp("n2"), CopyOptions::default(), no_progress())
                .await
        ),
        ErrorKind::NotFound
    );
    assert_eq!(
        k(
            p.server_copy(&vp("f"), &vp("nodir/f"), CopyOptions::default(), no_progress())
                .await
        ),
        ErrorKind::NotFound
    );
    assert_eq!(
        k(
            p.server_copy(&vp("f"), &vp("f"), CopyOptions::default(), no_progress())
                .await
        ),
        ErrorKind::InvalidArgument
    );
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);
}

#[tokio::test]
async fn server_copy_of_a_symlink_makes_a_symlink() {
    let (d, p) = setup();
    symlink("target", d.path().join("l")).unwrap();
    p.server_copy(&vp("l"), &vp("l2"), CopyOptions::default(), no_progress())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_link(d.path().join("l2")).unwrap(),
        Path::new("target")
    );
}

#[tokio::test]
async fn server_copy_refuses_special_files() {
    let (d, p) = setup();
    let fifo = d.path().join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let e = p
        .server_copy(&vp("fifo"), &vp("copy"), CopyOptions::default(), no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotAFile);
}

struct Gate {
    sink: ProgressSink,
    reached: tokio::sync::oneshot::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    later: Arc<AtomicU64>,
}

fn gate() -> Gate {
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let first = Mutex::new(Some((reached_tx, release_rx)));
    let later = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&later);
    let sink: ProgressSink = Arc::new(move |_, _| {
        let parked = first.lock().unwrap().take();
        match parked {
            Some((tx, rx)) => {
                tx.send(()).ok();
                rx.recv().ok();
            }
            None => {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    Gate {
        sink,
        reached,
        release,
        later,
    }
}

async fn drop_while_parked<F>(sem: &Semaphore, call: F, g: Gate) -> Arc<AtomicU64>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send,
{
    let task = tokio::spawn(call);
    let reached = tokio::time::timeout(Duration::from_secs(10), g.reached).await;
    reached.expect("copy reported progress").unwrap();
    task.abort();
    assert!(task.await.is_err_and(|e| e.is_cancelled()));
    g.release.send(()).unwrap();
    let all = sem.acquire_many(IO_PERMITS.to_u32());
    drop(tokio::time::timeout(Duration::from_secs(10), all).await.unwrap());
    g.later
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn a_dropped_server_copy_stops_and_leaves_no_file() {
    let sem = new_io_semaphore();
    let d = tempfile::tempdir().unwrap();
    let p = LocalProvider::new(d.path().to_path_buf()).with_semaphore(Arc::clone(&sem));
    std::fs::write(d.path().join("a"), vec![7u8; 9 << 20]).unwrap();
    let g = gate();
    let sink = Arc::clone(&g.sink);
    let call = async move {
        p.server_copy(&vp("a"), &vp("b"), CopyOptions::default(), sink)
            .await
    };
    let later = drop_while_parked(&sem, call, g).await;
    assert_eq!(names_in(d.path()), ["a"], "no copy, no temporary");
    assert_eq!(later.load(Ordering::SeqCst), 0, "copying ended at the stop");
}

#[tokio::test]
#[allow(clippy::many_single_char_names)]
async fn a_dropped_upload_stops_reading_and_writing() {
    const SENT: u64 = 16 << 20;
    let sem = new_io_semaphore();
    let d = tempfile::tempdir().unwrap();
    let p = LocalProvider::new(d.path().to_path_buf()).with_semaphore(Arc::clone(&sem));
    let (r, w) = rustix::pipe::pipe().unwrap();
    let writer = std::thread::spawn(move || {
        let mut f = File::from(w);
        let chunk = vec![1u8; 1 << 20];
        let mut sent = 0u64;
        while sent < SENT && f.write_all(&chunk).is_ok() {
            sent += chunk.len() as u64;
        }
    });
    let g = gate();
    let sink = Arc::clone(&g.sink);
    let call = async move { p.upload_from(r, &vp("u"), WriteOptions::default(), sink).await };
    let later = drop_while_parked(&sem, call, g).await;
    writer.join().unwrap();
    let len = std::fs::metadata(d.path().join("u")).unwrap().len();
    assert!(len < SENT, "upload ran on to {len} bytes");
    assert_eq!(later.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[allow(clippy::many_single_char_names)]
async fn a_dropped_download_stops_writing() {
    let sem = new_io_semaphore();
    let d = tempfile::tempdir().unwrap();
    let p = LocalProvider::new(d.path().to_path_buf()).with_semaphore(Arc::clone(&sem));
    std::fs::write(d.path().join("a"), vec![7u8; 9 << 20]).unwrap();
    let (r, w) = rustix::pipe::pipe().unwrap();
    let reader = std::thread::spawn(move || std::io::copy(&mut File::from(r), &mut std::io::sink()).unwrap());
    let g = gate();
    let sink = Arc::clone(&g.sink);
    let call = async move { p.download_into(&vp("a"), w, ReadOptions::default(), sink).await };
    let later = drop_while_parked(&sem, call, g).await;
    assert!(reader.join().unwrap() < 9 << 20, "download ran to the end");
    assert_eq!(later.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn server_copy_reports_progress_to_the_end() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a"), vec![7u8; 9 << 20]).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l2 = Arc::clone(&log);
    let sink: ProgressSink = Arc::new(move |done, total| l2.lock().unwrap().push((done, total)));
    p.server_copy(&vp("a"), &vp("b"), CopyOptions::default(), sink)
        .await
        .unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.last(), Some(&(9 << 20, Some(9 << 20))));
    assert!(log.windows(2).all(|w| w[0].0 <= w[1].0));
    drop(log);
}

#[test]
fn a_stopped_checksum_ends() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "abc").unwrap();
    let stop = Arc::new(Stop::default());
    hash_file(&d.path().join("a"), "sha256", &stop).unwrap();
    drop(StopOnDrop(Arc::clone(&stop)));
    let e = hash_file(&d.path().join("a"), "sha256", &stop).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Canceled);
}

#[tokio::test]
async fn checksums_match_known_vectors() {
    let (d, p) = setup();
    std::fs::write(d.path().join("abc"), "abc").unwrap();
    let hex = |b: Vec<u8>| hex::encode(b);
    assert_eq!(
        hex(p.checksum(&vp("abc"), "sha256").await.unwrap()),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(p.checksum(&vp("abc"), "sha1").await.unwrap()),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        hex(p.checksum(&vp("abc"), "md5").await.unwrap()),
        "900150983cd24fb0d6963f7d28e17f72"
    );
    assert_eq!(
        hex(p.checksum(&vp("abc"), "SHA-256").await.unwrap()),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[tokio::test]
async fn checksum_of_a_multi_chunk_file() {
    use sha2::Digest;
    let (d, p) = setup();
    let data = big(2_500_000);
    std::fs::write(d.path().join("big"), &data).unwrap();
    assert_eq!(
        p.checksum(&vp("big"), "sha256").await.unwrap(),
        sha2::Sha256::digest(&data).to_vec()
    );
}

#[tokio::test]
async fn checksum_errors() {
    let (d, p) = setup();
    std::fs::create_dir(d.path().join("dir")).unwrap();
    std::fs::write(d.path().join("f"), "x").unwrap();
    assert_eq!(
        p.checksum(&vp("f"), "crc32").await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        p.checksum(&vp("dir"), "md5").await.unwrap_err().kind,
        ErrorKind::IsADirectory
    );
    assert_eq!(
        p.checksum(&vp("none"), "md5").await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn a_local_write_resumes_at_its_offset() {
    let (d, p) = setup();
    std::fs::write(d.path().join("part"), b"0123XX").unwrap();
    let opts = WriteOptions {
        disposition: Disposition::Resume,
        offset: 4,
        ..WriteOptions::default()
    };
    let fd = p.open_local_write(&vp("part"), &opts).await.unwrap().unwrap();
    File::from(fd).write_all(b"45").unwrap();
    assert_eq!(std::fs::read(d.path().join("part")).unwrap(), b"012345");
}

#[tokio::test]
async fn a_local_write_never_replaces_what_it_creates() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a"), b"old").unwrap();
    let err = p
        .open_local_write(&vp("a"), &WriteOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(d.path().join("a")).unwrap(), b"old");
}

#[test]
fn a_local_write_given_up_before_it_starts_creates_no_file() {
    let (d, p) = setup();
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || held.recv());
        let (path, opts) = (vp("part"), WriteOptions::default());
        let mut open = p.open_local_write(&path, &opts);
        let first = std::future::poll_fn(|cx| std::task::Poll::Ready(open.as_mut().poll(cx))).await;
        assert!(first.is_pending(), "waits for the busy thread");
        drop(open);
        release.send(()).unwrap();
        busy.await.unwrap().unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    });
    assert!(!d.path().join("part").exists());
}

#[tokio::test]
async fn sync_reaches_the_file_it_names() {
    let (d, p) = setup();
    std::fs::write(d.path().join("a"), b"data").unwrap();
    p.sync(&vp("a")).await.unwrap();
    assert_eq!(
        p.sync(&vp("missing")).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn space_reports_free_and_total() {
    let (_d, p) = setup();
    let s = p.space(&VPath::root()).await.unwrap();
    assert!(s.total > 0 && s.free <= s.total && s.used <= s.total);
    assert_eq!(
        p.space(&vp("missing")).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
#[allow(clippy::verbose_file_reads)]
async fn caller_file_offsets_are_ignored() {
    use std::io::{Read, Seek, SeekFrom, Write};
    let (d, p) = setup();
    let mut scratch = tempfile::tempfile().unwrap();
    scratch.write_all(b"payload").unwrap();
    p.upload_from(
        OwnedFd::from(scratch.try_clone().unwrap()),
        &vp("up"),
        WriteOptions::default(),
        no_progress(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(d.path().join("up")).unwrap(), b"payload");

    std::fs::write(d.path().join("src"), b"abc").unwrap();
    let mut target = tempfile::tempfile().unwrap();
    target.write_all(b"zzzzz").unwrap();
    p.download_into(
        &vp("src"),
        OwnedFd::from(target.try_clone().unwrap()),
        ReadOptions::default(),
        no_progress(),
    )
    .await
    .unwrap();
    target.seek(SeekFrom::Start(0)).unwrap();
    let mut got = Vec::new();
    target.read_to_end(&mut got).unwrap();
    assert_eq!(&got[..3], b"abc");
}

fn special_files(d: &Path) {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        d.join("pipe.mp3"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    symlink("/dev/zero", d.join("zero.txt")).unwrap();
}

async fn unblocked<T>(d: &Path, op: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    if let Ok(r) = tokio::time::timeout(Duration::from_secs(10), op).await {
        r
    } else {
        let _writer = OpenOptions::new().write(true).open(d.join("pipe.mp3"));
        panic!("opening a special file hung");
    }
}

fn assert_not_a_file<T>(r: Result<T>, what: &str) {
    match r {
        Ok(_) => panic!("{what}: a special file was opened"),
        Err(e) => assert_eq!(e.kind, ErrorKind::NotAFile, "{what}: {e}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipes_and_device_links_are_refused_before_they_are_read() {
    let (d, p) = setup();
    special_files(d.path());
    for name in ["pipe.mp3", "zero.txt"] {
        let path = vp(name);
        let read = unblocked(d.path(), p.open_read(&path, Lane::Interactive)).await;
        assert_not_a_file(read, &format!("open_read {name}"));
        let local = unblocked(d.path(), p.open_local(&path)).await;
        assert_not_a_file(local, &format!("open_local {name}"));
        let sum = unblocked(d.path(), p.checksum(&path, "sha256")).await;
        assert_not_a_file(sum, &format!("checksum {name}"));
        let into = tempfile::tempfile().unwrap();
        let down = unblocked(
            d.path(),
            p.download_into(&path, OwnedFd::from(into), ReadOptions::default(), no_progress()),
        )
        .await;
        assert_not_a_file(down, &format!("download_into {name}"));
    }
}

#[tokio::test]
async fn pipes_and_device_links_list_as_special() {
    let (d, p) = setup();
    special_files(d.path());
    let listed = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert!(listed.iter().all(Entry::is_special), "{listed:?}");
    std::fs::write(d.path().join("song.mp3"), b"x").unwrap();
    symlink("song.mp3", d.path().join("link.mp3")).unwrap();
    for (name, special) in [
        ("pipe.mp3", true),
        ("zero.txt", true),
        ("song.mp3", false),
        ("link.mp3", false),
        ("", false),
        ("missing", false),
    ] {
        assert_eq!(is_special_file(&d.path().join(name)), special, "{name:?}");
    }
}

#[tokio::test]
async fn a_copy_sweeps_the_temporary_a_killed_copy_left_in_its_folder() {
    let (d, p) = setup();
    std::fs::write(d.path().join("f"), b"hello").unwrap();
    std::fs::create_dir(d.path().join("out")).unwrap();
    std::fs::write(d.path().join("out/.lautta-copy-4194305-5-0"), vec![0u8; 64]).unwrap();
    std::fs::write(d.path().join("out/.lautta-tmp-4194305-0"), vec![0u8; 64]).unwrap();
    p.server_copy(&vp("f"), &vp("out/f"), CopyOptions::default(), no_progress())
        .await
        .unwrap();
    let all = list_all(&p, &vp("out"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&all), ["f"]);
}

#[tokio::test]
async fn a_case_only_rename_on_fat_brings_back_a_file_an_earlier_one_left_hidden() {
    let d = tempfile::tempdir().unwrap();
    let held = d.path().join(".lautta-case-4194305-5-0");
    std::fs::create_dir(&held).unwrap();
    std::fs::write(held.join("lost.jpg"), b"data").unwrap();
    std::fs::write(d.path().join("photo.jpg"), b"x").unwrap();
    let p = ci_provider(d.path());
    p.rename(&vp("photo.jpg"), &vp("PHOTO.jpg"), RenameMode::NoReplace)
        .await
        .unwrap();
    let all = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(names(&all), ["PHOTO.jpg", "lost.jpg"]);
    assert_eq!(std::fs::read(d.path().join("lost.jpg")).unwrap(), b"data");
}

#[tokio::test]
async fn opening_a_folder_brings_back_a_file_a_killed_case_rename_left_hidden() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("Pics")).unwrap();
    let held = d.path().join("Pics/.lautta-case-4194305-5-0");
    std::fs::create_dir(&held).unwrap();
    std::fs::write(held.join("lost.jpg"), b"data").unwrap();
    let p = ci_provider(d.path());
    list_all(&p, &vp("Pics"), Lane::Interactive).await.unwrap();
    let all = list_all(&p, &vp("Pics"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&all), ["lost.jpg"]);
}

#[tokio::test]
async fn opening_a_folder_sweeps_every_leftover_copy_in_it() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("Pics")).unwrap();
    for n in 0..2 {
        let held = d.path().join(format!("Pics/.lautta-case-4194305-5-{n}"));
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join(format!("lost{n}.jpg")), b"data").unwrap();
    }
    let p = LocalProvider::new(d.path().to_path_buf());
    list_all(&p, &vp("Pics"), Lane::Interactive).await.unwrap();
    let all = list_all(&p, &vp("Pics"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&all), ["lost0.jpg", "lost1.jpg"]);
}

#[tokio::test]
async fn a_folder_cannot_move_into_itself_on_a_fat_provider() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("d/sub")).unwrap();
    let p = ci_provider(d.path());
    let e = p
        .rename(&vp("d"), &vp("d/sub/d"), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidArgument);
    assert!(d.path().join("d/sub").is_dir());
}

#[tokio::test]
async fn nothing_moves_or_copies_onto_the_top_folder() {
    let (d, p) = setup();
    std::fs::write(d.path().join("f"), "x").unwrap();
    let e = p
        .rename(&vp("f"), &VPath::root(), RenameMode::NoReplace)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidArgument);
    for (from, to) in [(VPath::root(), vp("top")), (vp("f"), VPath::root())] {
        let e = p
            .server_copy(&from, &to, CopyOptions::default(), no_progress())
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidArgument);
    }
    let left: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["f"]);
}

#[tokio::test]
async fn an_upload_from_a_pipe_cannot_start_part_way() {
    let (d, p) = setup();
    let (r, w) = rustix::pipe::pipe().unwrap();
    Write::write_all(&mut File::from(w), b"0123456789").unwrap();
    let opts = WriteOptions {
        offset: 5,
        ..WriteOptions::default()
    };
    p.upload_from(r, &vp("piped"), opts, no_progress())
        .await
        .unwrap_err();
    assert_ne!(
        std::fs::read(d.path().join("piped")).ok(),
        Some(b"0123456789".to_vec())
    );
}

#[tokio::test]
async fn a_download_into_a_pipe_cannot_start_part_way() {
    let (d, p) = setup();
    std::fs::write(d.path().join("remote"), b"0123456789").unwrap();
    let (r, w) = rustix::pipe::pipe().unwrap();
    p.download_into(&vp("remote"), w, ReadOptions { offset: 5 }, no_progress())
        .await
        .unwrap_err();
    let mut got = Vec::new();
    Read::read_to_end(&mut File::from(r), &mut got).unwrap();
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn hashing_stops_at_a_read_error() {
    let d = tempfile::tempdir().unwrap();
    let dir = File::open(d.path()).unwrap();
    let stop = Arc::new(Stop::default());
    let worker = Arc::clone(&stop);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tx.send(hash_reader::<sha2::Sha256>(dir, &worker).map_err(|e| e.kind()))
            .ok();
    });
    let _stop = StopOnDrop(stop);
    let hashed = rx.recv_timeout(Duration::from_secs(10)).expect("hashing ended");
    assert_eq!(hashed.unwrap_err(), std::io::ErrorKind::IsADirectory);
}

#[test]
fn a_read_stops_at_a_read_error() {
    let d = tempfile::tempdir().unwrap();
    let reader = LocalReader {
        file: Arc::new(File::open(d.path()).unwrap()),
        size: 0,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        tx.send(rt.block_on(reader.read_at(0, 10)).map_err(|e| e.kind))
            .ok();
    });
    let read = rx.recv_timeout(Duration::from_secs(10)).expect("reading ended");
    assert_eq!(read.unwrap_err(), ErrorKind::IsADirectory);
}

#[test]
fn a_rename_onto_another_disk_says_so_even_when_the_name_is_taken() {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir_in("/dev/shm").unwrap();
    let (from, to) = (here.path().join("f"), there.path().join("f"));
    std::fs::write(&from, "mine").unwrap();
    std::fs::write(&to, "theirs").unwrap();
    let e = rename_noreplace_compat(&from, &to).unwrap_err();
    assert_eq!(e.kind, ErrorKind::CrossesDevice);
    assert_eq!(std::fs::read(&to).unwrap(), b"theirs");
}

fn no_flag(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(
        rustix::io::Errno::INVAL.raw_os_error(),
    ))
}

fn no_hard_links(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::PermissionDenied.into())
}

fn name_taken(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::AlreadyExists.into())
}

fn plain_rename_refused(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "a plain rename can replace a name taken at the last moment",
    ))
}

#[test]
fn a_disk_without_the_no_replace_rename_still_renames() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    std::fs::write(&a, "A").unwrap();
    let ops = Renames {
        noreplace: no_flag,
        ..DISK_RENAMES
    };
    rename_noreplace_with(&a, &b, &ops).unwrap();
    assert!(!a.exists());
    assert_eq!(std::fs::read(&b).unwrap(), b"A");
}

#[test]
fn a_disk_without_hard_links_still_renames_files_but_not_onto_a_taken_name() {
    let d = tempfile::tempdir().unwrap();
    let (a, b, c) = (d.path().join("a"), d.path().join("b"), d.path().join("c"));
    std::fs::write(&a, "A").unwrap();
    std::fs::write(&c, "C").unwrap();
    let ops = Renames {
        noreplace: no_flag,
        link: no_hard_links,
        ..DISK_RENAMES
    };
    assert_eq!(
        rename_noreplace_with(&a, &c, &ops).unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&c).unwrap(), b"C");
    rename_noreplace_with(&a, &b, &ops).unwrap();
    assert!(!a.exists());
    assert_eq!(std::fs::read(&b).unwrap(), b"A");
}

#[test]
fn without_the_no_replace_rename_a_file_moves_by_hard_link_not_by_plain_rename() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    std::fs::write(&a, "A").unwrap();
    let ops = Renames {
        noreplace: no_flag,
        plain: plain_rename_refused,
        ..DISK_RENAMES
    };
    rename_noreplace_with(&a, &b, &ops).unwrap();
    assert!(!a.exists());
    assert_eq!(std::fs::read(&b).unwrap(), b"A");
}

#[test]
fn a_name_the_hard_link_found_taken_is_reported_taken() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    std::fs::write(&a, "A").unwrap();
    let ops = Renames {
        noreplace: no_flag,
        link: name_taken,
        plain: plain_rename_refused,
    };
    assert_eq!(
        rename_noreplace_with(&a, &b, &ops).unwrap_err().kind,
        ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&a).unwrap(), b"A");
}

struct Interrupted<'a> {
    first: bool,
    data: &'a [u8],
}

impl Read for Interrupted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if std::mem::take(&mut self.first) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let n = self.data.len().min(buf.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

#[test]
fn hashing_goes_on_after_an_interrupted_read() {
    let reader = Interrupted {
        first: true,
        data: b"abc",
    };
    let sum = hash_reader::<sha2::Sha256>(reader, &Stop::default()).unwrap();
    assert_eq!(sum, <sha2::Sha256 as sha2::Digest>::digest(b"abc").to_vec());
}

#[test]
fn a_read_goes_on_after_an_interrupted_read() {
    let mut reader = Interrupted {
        first: true,
        data: b"abc",
    };
    let got = read_retrying(8, |buf| Read::read(&mut reader, buf)).unwrap();
    assert_eq!(got, b"abc");
}

#[test]
fn an_instant_copy_is_tried_only_for_a_copy_from_the_start() {
    assert!(copy::from_the_start(0, 0));
    assert!(!copy::from_the_start(5, 0));
    assert!(!copy::from_the_start(0, 5));
}

#[test]
fn a_buffered_copy_goes_on_after_an_interrupted_read() {
    let d = tempfile::tempdir().unwrap();
    let out = File::create(d.path().join("out")).unwrap();
    let reader = Interrupted {
        first: true,
        data: b"abc",
    };
    let copied = copy::copy_buffered(reader, &out, &mut |_| Ok(())).unwrap();
    assert_eq!(copied, 3);
    assert_eq!(std::fs::read(d.path().join("out")).unwrap(), b"abc");
}
