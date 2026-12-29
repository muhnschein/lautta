// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used
)]

mod wait;

use lautta_core::app::Core;
use lautta_core::app_home::Row;
use lautta_core::locations::LocationRegistry;
use lautta_core::paths::AppPaths;
use lautta_core::transfer::{TransferId, TransferState};
use lautta_core::trash::now_secs;
use lautta_core::{ErrorKind, Uri};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use wait::eventually;

const DAY: i64 = 86_400;

fn uri(s: &str) -> Uri {
    Uri::parse(s).unwrap()
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

async fn open(home: &Path) -> Arc<Core> {
    let paths = AppPaths::new(home);
    let registry = LocationRegistry::with_media_root(paths.clone(), home.join("media"));
    Core::open_with(paths, registry).await.unwrap()
}

fn other_fs() -> tempfile::TempDir {
    let shm = tempfile::tempdir_in("/dev/shm").expect("host tests need /dev/shm");
    let probe = tempfile::tempdir().unwrap();
    let dev = |p: &Path| std::fs::metadata(p).unwrap().dev();
    assert_ne!(
        dev(shm.path()),
        dev(probe.path()),
        "/dev/shm on a file system of its own"
    );
    shm
}

struct Sandbox {
    _disk: tempfile::TempDir,
    _shm: tempfile::TempDir,
    home: PathBuf,
    core: Arc<Core>,
}

async fn sandbox() -> Sandbox {
    let shm = other_fs();
    let disk = tempfile::tempdir().unwrap();
    let home = disk.path().join("home");
    std::fs::create_dir_all(home.join("Downloads")).unwrap();
    std::fs::create_dir(shm.path().join("Documents")).unwrap();
    symlink(shm.path().join("Documents"), home.join("Documents")).unwrap();
    let core = open(&home).await;
    Sandbox {
        _disk: disk,
        _shm: shm,
        home,
        core,
    }
}

fn row<'a>(rows: &'a [Row], section: &str, kind: &str, name: &str) -> Option<&'a Row> {
    rows.iter()
        .find(|r| r.section == section && r.kind == kind && r.name == name)
}

fn project(dir: &Path) -> SystemTime {
    write(&dir.join("thesis.odt"), b"draft");
    std::fs::set_permissions(dir.join("thesis.odt"), std::fs::Permissions::from_mode(0o640)).unwrap();
    symlink("thesis.odt", dir.join("latest")).unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_mins(25_000_000);
    let f = std::fs::File::options()
        .write(true)
        .open(dir.join("thesis.odt"))
        .unwrap();
    f.set_modified(when).unwrap();
    when
}

fn assert_project(dir: &Path, when: SystemTime) {
    let meta = std::fs::metadata(dir.join("thesis.odt")).unwrap();
    assert_eq!(std::fs::read(dir.join("thesis.odt")).unwrap(), b"draft");
    assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    assert_eq!(meta.modified().unwrap(), when);
    assert_eq!(
        std::fs::read_link(dir.join("latest")).unwrap(),
        Path::new("thesis.odt")
    );
}

#[tokio::test]
async fn deletes_go_to_the_app_data_trash_across_mounts() {
    let s = sandbox().await;
    let when = project(&s.home.join("Documents/Uni"));
    let docs = uri("lautta://user-documents/");
    let item = uri("lautta://user-documents/Uni");
    assert!(s.core.deletes_to_trash(&item));
    let deleted = s.core.delete(std::slice::from_ref(&item)).await.unwrap();
    assert!(
        deleted.transfer.is_none(),
        "kept in the Trash, not deleted for good"
    );
    assert!(!s.home.join("Documents/Uni").exists());
    let items = s.core.trash.list().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].dir, AppPaths::new(&s.home).trash_dir());
    assert_project(&items[0].stored_path(), when);

    assert!(s.core.list(&docs, |_| {}).await.unwrap().is_empty());
    assert_eq!(std::fs::read_dir(s.home.join("Documents")).unwrap().count(), 0);

    s.core.restore(items[0].id).await.unwrap();
    assert_project(&s.home.join("Documents/Uni"), when);
    assert!(s.core.trash.list().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(AppPaths::new(&s.home).trash_dir())
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn followers_hear_of_an_item_copied_to_the_trash() {
    let s = sandbox().await;
    write(&s.home.join("Documents/a.txt"), b"a");
    let doc = uri("lautta://user-documents/a.txt");
    let mut left = s.core.departures.follow();
    let missing = uri("lautta://user-documents/missing.txt");
    let deleted = s.core.delete(&[doc.clone(), missing]).await.unwrap();
    assert_eq!(deleted.transfer, None);
    assert_eq!(left.try_recv().unwrap().from, doc);
    left.try_recv().unwrap_err();
}

#[tokio::test]
async fn deletes_are_kept_when_the_app_data_folder_is_a_mount_of_its_own() {
    let shm = other_fs();
    let disk = tempfile::tempdir().unwrap();
    let home = shm.path().join("home");
    std::fs::create_dir_all(home.join("Documents")).unwrap();
    symlink(disk.path(), home.join(".local")).unwrap();
    let core = open(&home).await;
    write(&home.join("Documents/a.txt"), b"a");
    let deleted = core
        .delete(&[uri("lautta://user-documents/a.txt")])
        .await
        .unwrap();
    assert!(
        deleted.transfer.is_none(),
        "kept in the Trash, not deleted for good"
    );
    let items = core.trash.list().unwrap();
    assert_eq!(items.len(), 1);
    core.restore(items[0].id).await.unwrap();
    assert_eq!(std::fs::read(home.join("Documents/a.txt")).unwrap(), b"a");
}

#[tokio::test]
async fn restore_goes_back_across_mounts_into_a_folder_that_is_gone() {
    let s = sandbox().await;
    write(&s.home.join("Documents/Uni/2024/notes.txt"), b"n");
    s.core
        .delete(&[uri("lautta://user-documents/Uni/2024/notes.txt")])
        .await
        .unwrap();
    std::fs::remove_dir_all(s.home.join("Documents/Uni")).unwrap();
    let id = s.core.trash.list().unwrap()[0].id;
    let back = s.core.restore(id).await.unwrap().uri;
    assert_eq!(back, uri("lautta://user-documents/Uni/2024/notes.txt"));
    assert_eq!(
        std::fs::read(s.home.join("Documents/Uni/2024/notes.txt")).unwrap(),
        b"n"
    );
}

#[tokio::test]
async fn restore_purge_and_empty_cover_every_item() {
    let s = sandbox().await;
    write(&s.home.join("Documents/a.txt"), b"a");
    write(&s.home.join("Downloads/b.txt"), b"bb");
    for item in ["lautta://user-documents/a.txt", "lautta://user-downloads/b.txt"] {
        assert!(
            s.core.delete(&[uri(item)]).await.unwrap().transfer.is_none(),
            "{item}"
        );
    }
    let trash_dir = AppPaths::new(&s.home).trash_dir();
    write(&trash_dir.join("old-1"), b"ccc");
    s.core
        .db
        .lock()
        .execute(
            "INSERT INTO trash_items(original_uri, trashed_at, stored_name, is_dir, size) \
             VALUES ('lautta://user-documents/c.txt', ?1, 'old-1', 0, 3)",
            [now_secs()],
        )
        .unwrap();

    let now = now_secs();
    let mut listed: Vec<String> = s
        .core
        .trash_entries(now)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    listed.sort();
    assert_eq!(listed, ["a.txt", "b.txt", "c.txt"]);

    let c = s.core.trash.list().unwrap();
    let c = c.iter().find(|i| i.stored_name == "old-1").unwrap();
    s.core.restore(c.id).await.unwrap();
    assert_eq!(std::fs::read(s.home.join("Documents/c.txt")).unwrap(), b"ccc");
    assert!(!trash_dir.join("old-1").exists());

    let a = s.core.trash.list().unwrap();
    let a = a
        .iter()
        .find(|i| i.original_uri.path.as_bytes() == b"a.txt")
        .unwrap();
    s.core
        .db
        .lock()
        .execute(
            "UPDATE trash_items SET trashed_at = ?1 WHERE id = ?2",
            [now - 31 * DAY, a.id],
        )
        .unwrap();
    assert_eq!(s.core.purge_trash(now).unwrap(), 1);
    assert!(!a.stored_path().exists());
    let left = s.core.trash_entries(now).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "b.txt");
    assert_eq!(s.core.empty_trash().unwrap(), 1);
    assert!(s.core.trash.list().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&trash_dir).unwrap().count(), 0);
}

#[tokio::test]
async fn the_retention_setting_decides_what_expires() {
    let s = sandbox().await;
    write(&s.home.join("Documents/a.txt"), b"a");
    s.core
        .delete(&[uri("lautta://user-documents/a.txt")])
        .await
        .unwrap();
    let now = now_secs();
    let mut settings = s.core.settings();
    settings.recently_deleted_retention_days = 7;
    s.core.apply_settings(settings);
    assert_eq!(s.core.purge_trash(now + 6 * DAY).unwrap(), 0);
    assert_eq!(s.core.purge_trash(now + 8 * DAY).unwrap(), 1);
    assert!(s.core.trash.list().unwrap().is_empty());
}

#[tokio::test]
async fn clear_app_data_removes_the_trash_and_nothing_else_in_the_folders() {
    let s = sandbox().await;
    write(&s.home.join("Documents/a"), b"a");
    write(&s.home.join("Downloads/keep"), b"k");
    s.core.delete(&[uri("lautta://user-documents/a")]).await.unwrap();
    assert_eq!(s.core.trash.list().unwrap().len(), 1);
    s.core.clear_app_data().unwrap();
    assert!(s.home.join("Downloads/keep").is_file(), "user files stay");
    assert!(s.core.trash.list().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(AppPaths::new(&s.home).trash_dir())
            .unwrap()
            .count(),
        0
    );
}

struct Plain {
    _dir: tempfile::TempDir,
    media: PathBuf,
    core: Arc<Core>,
}

async fn plain() -> Plain {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    std::fs::create_dir_all(home.join("Documents")).unwrap();
    std::fs::create_dir_all(home.join("media")).unwrap();
    let core = open(&home).await;
    Plain {
        media: home.join("media"),
        _dir: dir,
        core,
    }
}

#[tokio::test]
async fn a_volume_mounted_while_the_app_runs_appears_and_goes() {
    let p = plain().await;
    assert!(p.core.location("vol-USB").is_none());
    std::fs::create_dir(p.media.join("USB")).unwrap();
    eventually("the volume", || p.core.location("vol-USB").is_some()).await;
    let rows = p.core.home_rows().await;
    assert!(row(&rows, "volumes", "volume", "USB").is_some());
    std::fs::remove_dir(p.media.join("USB")).unwrap();
    eventually("the volume to go", || p.core.location("vol-USB").is_none()).await;
}

#[tokio::test]
async fn home_finds_volumes_the_watch_has_not_seen_yet() {
    let p = plain().await;
    std::fs::create_dir(p.media.join("SD")).unwrap();
    let rows = p.core.home_rows().await;
    assert!(row(&rows, "volumes", "volume", "SD").is_some());
    std::fs::remove_dir(p.media.join("SD")).unwrap();
    let rows = p.core.home_rows().await;
    assert!(row(&rows, "volumes", "volume", "SD").is_none());
}

fn tasks_from(core: &Core, items: u64) {
    let mut settings = core.settings();
    settings.large_op_items = items;
    core.apply_settings(settings);
}

async fn completed(core: &Core, id: TransferId) -> lautta_core::transfer::TransferSummary {
    let s = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    s
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_folder_with_many_files_goes_to_the_trash_and_back_as_tasks() {
    let s = sandbox().await;
    tasks_from(&s.core, 3);
    let when = project(&s.home.join("Documents/Uni"));
    let item = uri("lautta://user-documents/Uni");
    let deleted = s.core.delete(std::slice::from_ref(&item)).await.unwrap();
    assert_eq!(deleted.gone, std::slice::from_ref(&item));
    let task = completed(&s.core, deleted.transfer.expect("a task in Activity")).await;
    let bytes = (b"draft".len() + "thesis.odt".len()) as u64;
    assert_eq!((task.bytes_total, task.bytes_done), (bytes, bytes));
    assert!(!s.home.join("Documents/Uni").exists());
    let id = s.core.trash.list().unwrap()[0].id;

    let restored = s.core.restore(id).await.unwrap();
    assert_eq!(restored.uri, item);
    let task = completed(&s.core, restored.transfer.expect("a task in Activity")).await;
    assert_eq!((task.bytes_total, task.bytes_done), (bytes, bytes));
    assert_project(&s.home.join("Documents/Uni"), when);
    assert_eq!(names_in(&s.home.join("Documents")), ["Uni"]);
    assert!(s.core.trash.list().unwrap().is_empty());
}

#[tokio::test]
async fn one_big_file_goes_to_the_trash_as_a_task_and_a_small_one_at_once() {
    let s = sandbox().await;
    let big = s.home.join("Documents/film.mp4");
    std::fs::File::create(&big).unwrap().set_len(256 << 20).unwrap();
    write(&s.home.join("Documents/note"), b"n");
    let small = s
        .core
        .delete(&[uri("lautta://user-documents/note")])
        .await
        .unwrap();
    assert_eq!(small.transfer, None);
    let deleted = s
        .core
        .delete(&[uri("lautta://user-documents/film.mp4")])
        .await
        .unwrap();
    completed(&s.core, deleted.transfer.expect("a task in Activity")).await;
    assert!(!big.exists());
    assert_eq!(s.core.trash.total_size().unwrap(), (256 << 20) + 1);
}

#[tokio::test]
async fn restoring_an_item_that_is_already_on_its_way_starts_no_second_task() {
    let s = sandbox().await;
    project(&s.home.join("Documents/Uni"));
    let item = uri("lautta://user-documents/Uni");
    s.core.delete(&[item]).await.unwrap();
    let id = s.core.trash.list().unwrap()[0].id;
    tasks_from(&s.core, 3);
    let first = s.core.restore(id).await.unwrap();
    s.core.engine.pause(first.transfer.unwrap()).unwrap();
    assert_eq!(s.core.restore(id).await.unwrap(), first);
    assert_eq!(s.core.empty_trash().unwrap(), 0, "it still has to come back");
    assert_eq!(s.core.purge_trash(i64::MAX).unwrap(), 0);
    assert_eq!(s.core.delete_trashed(id).unwrap_err().kind, ErrorKind::Locked);
    s.core.engine.resume(first.transfer.unwrap()).unwrap();
    completed(&s.core, first.transfer.unwrap()).await;
    assert_eq!(names_in(&s.home.join("Documents")), ["Uni"]);
    assert_eq!(s.core.restore(id).await.unwrap_err().kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn an_item_too_big_for_the_trash_stays_until_it_is_deleted_for_good() {
    let s = sandbox().await;
    let huge = s.home.join("Documents/film.mp4");
    std::fs::File::create(&huge).unwrap().set_len(1 << 44).unwrap();
    write(&s.home.join("Documents/note"), b"n");
    let film = uri("lautta://user-documents/film.mp4");
    let note = uri("lautta://user-documents/note");
    let deleted = s.core.delete(&[film.clone(), note.clone()]).await.unwrap();
    assert_eq!(deleted.too_big, std::slice::from_ref(&film));
    assert_eq!(deleted.gone, [note]);
    assert_eq!(deleted.transfer, None);
    assert!(deleted.error.is_none());
    assert_eq!(names_in(&s.home.join("Documents")), ["film.mp4"]);

    let deleted = s.core.delete_for_good(&[film]).await.unwrap();
    completed(&s.core, deleted.transfer.unwrap()).await;
    assert!(!huge.exists());
    assert_eq!(s.core.trash.list().unwrap().len(), 1, "only the note");
}

#[tokio::test]
async fn an_item_too_big_for_the_trash_is_named_in_a_large_selection_too() {
    let s = sandbox().await;
    tasks_from(&s.core, 3);
    let huge = s.home.join("Documents/film.mp4");
    std::fs::File::create(&huge).unwrap().set_len(1 << 44).unwrap();
    for name in ["a", "b"] {
        write(&s.home.join("Documents").join(name), b"n");
    }
    let items = ["a", "film.mp4", "b"].map(|n| uri(&format!("lautta://user-documents/{n}")));
    let deleted = s.core.delete(&items).await.unwrap();
    assert_eq!(deleted.too_big, items[1..2]);
    assert_eq!(deleted.gone, [items[0].clone(), items[2].clone()]);
    let task = completed(&s.core, deleted.transfer.expect("a task in Activity")).await;
    assert_eq!((task.items_total, task.bytes_total), (2, 2));
    assert_eq!(names_in(&s.home.join("Documents")), ["film.mp4"]);
}

#[tokio::test]
async fn deleting_goes_on_past_items_that_are_already_gone() {
    let s = sandbox().await;
    let card = s.home.join("media/CARD");
    for name in ["Documents/a", "Documents/b", "media/CARD/c", "media/CARD/d"] {
        write(&s.home.join(name), b"x");
    }
    s.core.locations.refresh();
    let gone = uri("lautta://user-documents/gone");
    let items = [
        gone.clone(),
        uri("lautta://user-documents/a"),
        uri("lautta://vol-CARD/gone"),
        uri("lautta://vol-CARD/c"),
        uri("lautta://user-documents/b"),
        uri("lautta://vol-CARD/d"),
    ];
    let deleted = s.core.delete(&items).await.unwrap();
    assert!(deleted.error.is_none(), "{:?}", deleted.error);
    assert_eq!(deleted.gone, items);
    completed(&s.core, deleted.transfer.unwrap()).await;
    assert!(names_in(&s.home.join("Documents")).is_empty());
    assert!(names_in(&card).is_empty());
    assert_eq!(s.core.trash.list().unwrap().len(), 2);
    for nothing_left in [&items[..1], &items[2..3]] {
        let deleted = s.core.delete(nothing_left).await.unwrap();
        assert_eq!(deleted.gone, nothing_left);
        let e = deleted.error.unwrap();
        assert_eq!(
            (e.kind, e.subject),
            (ErrorKind::NotFound, nothing_left.first().cloned())
        );
    }
}

#[tokio::test]
async fn what_lies_inside_a_deleted_folder_goes_with_it() {
    let s = sandbox().await;
    write(&s.home.join("Documents/Uni/a"), b"x");
    write(&s.home.join("Documents/Uni/sub/b"), b"x");
    let items = ["Uni/sub/b", "Uni", "Uni/a", "Uni"].map(|n| uri(&format!("lautta://user-documents/{n}")));
    let deleted = s.core.delete(&items).await.unwrap();
    assert!(deleted.error.is_none(), "{:?}", deleted.error);
    assert_eq!(deleted.gone, items);
    let trash = s.core.trash.list().unwrap();
    assert_eq!(trash.len(), 1);
    assert_eq!(names_in(&trash[0].stored_path()), ["a", "sub"]);
}

#[tokio::test]
async fn an_item_that_cannot_be_deleted_does_not_hold_back_the_others() {
    let s = sandbox().await;
    write(&s.home.join("Documents/a"), b"x");
    write(&s.home.join("media/CARD/c"), b"x");
    s.core.locations.refresh();
    let pipe = s.home.join("Documents/pipe");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &pipe,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let items =
        ["user-documents/pipe", "user-documents/a", "vol-CARD/c"].map(|n| uri(&format!("lautta://{n}")));
    let deleted = s.core.delete(&items).await.unwrap();
    assert_eq!(deleted.gone, items[1..]);
    assert_eq!(deleted.error.unwrap().kind, ErrorKind::Unsupported);
    completed(&s.core, deleted.transfer.unwrap()).await;
    assert_eq!(names_in(&s.home.join("Documents")), ["pipe"]);
    assert!(names_in(&s.home.join("media/CARD")).is_empty());
    let e = s.core.delete(&items[..1]).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
}

#[tokio::test]
async fn home_shows_the_trash_while_it_holds_something_even_when_switched_off() {
    let s = sandbox().await;
    write(&s.home.join("Documents/a"), b"x");
    s.core.delete(&[uri("lautta://user-documents/a")]).await.unwrap();
    let mut settings = s.core.settings();
    settings.recently_deleted = false;
    s.core.apply_settings(settings);
    let shown = |rows: &[Row]| rows.iter().any(|r| r.kind == "deleted");
    assert!(shown(&s.core.home_rows().await));
    let id = s.core.trash.list().unwrap()[0].id;
    s.core.delete_trashed(id).unwrap();
    assert!(!shown(&s.core.home_rows().await));
}
