// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used
)]

use lautta_core::app::{Core, Started};
use lautta_core::app_home::ROW_TILES;
use lautta_core::departures::Departure;
use lautta_core::locations::LocationRegistry;
use lautta_core::num::Num as _;
use lautta_core::ops::{ConflictChoice, OperationKind};
use lautta_core::org::{RecentKind, RecentsFilter};
use lautta_core::paths::AppPaths;
use lautta_core::settings::Settings;
use lautta_core::transfer::{TransferState, WaitReason};
use lautta_core::{ErrorKind, Uri};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

mod wait;

struct Home {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    core: Arc<Core>,
}

async fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["Documents", "Downloads"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let paths = AppPaths::new(&root);
    let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
    let core = Core::open_with(paths, registry).await.unwrap();
    Home {
        _dir: dir,
        root,
        core,
    }
}

fn uri(s: &str) -> Uri {
    Uri::parse(s).unwrap()
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

#[tokio::test]
async fn user_folders_are_locations() {
    let h = home().await;
    assert!(h.core.location("user-documents").is_some());
    assert!(h.core.location("user-downloads").is_some());
    assert!(
        h.core.location("user-music").is_none(),
        "missing folders are not shown"
    );
}

#[tokio::test]
async fn films_an_older_version_fetched_to_play_them_are_gone_after_a_start() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(dir.path());
    let film = paths.cache_dir().join("media/0123456789abcdef/film.mkv");
    let archive = paths.cache_dir().join("archives/a.zip");
    write(&film, b"film");
    write(&archive, b"zip");
    let registry = LocationRegistry::with_media_root(paths.clone(), dir.path().join("media"));
    let _core = Core::open_with(paths.clone(), registry).await.unwrap();
    wait::eventually("the old copies to go", || {
        !paths.cache_dir().join("media").exists()
    })
    .await;
    assert!(archive.exists(), "only the copies made to play them");
}

#[tokio::test]
async fn make_and_rename() {
    let h = home().await;
    let docs = uri("lautta://user-documents/");
    let folder = h.core.make_folder(&docs, b"Plans").await.unwrap();
    assert!(h.root.join("Documents/Plans").is_dir());
    let err = h.core.make_folder(&docs, b"Plans").await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::AlreadyExists);
    write(&h.root.join("Documents/Plans/a.txt"), b"a");
    let file = folder.join(b"a.txt").unwrap();

    let renamed = h.core.rename(&file, b"b.txt").await.unwrap();
    assert_eq!(renamed, uri("lautta://user-documents/Plans/b.txt"));
    assert!(h.root.join("Documents/Plans/b.txt").is_file());
    assert!(!h.root.join("Documents/Plans/a.txt").exists());
}

#[tokio::test]
async fn rename_never_replaces() {
    let h = home().await;
    write(&h.root.join("Documents/a"), b"a");
    write(&h.root.join("Documents/b"), b"b");
    let err = h
        .core
        .rename(&uri("lautta://user-documents/a"), b"b")
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(h.root.join("Documents/b")).unwrap(), b"b");
}

#[tokio::test]
async fn favourites_follow_renames() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/x")).unwrap();
    let x = uri("lautta://user-documents/x");
    h.core.favourites.add(&x, "x", None, true).unwrap();
    let y = h.core.rename(&x, b"y").await.unwrap();
    let favourites = h.core.favourites.list().unwrap();
    assert_eq!(favourites.len(), 1);
    assert_eq!(favourites[0].uri, y);
}

#[tokio::test]
async fn favourites_follow_moves() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/x")).unwrap();
    std::fs::create_dir_all(h.root.join("Documents/sub")).unwrap();
    let x = uri("lautta://user-documents/x");
    h.core.favourites.add(&x, "x", None, true).unwrap();
    let started = h
        .core
        .copy_or_move(OperationKind::Move, vec![x], uri("lautta://user-documents/sub/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    let done = tokio::time::timeout(
        Duration::from_secs(10),
        h.core.engine.wait_for(id, |s| s.state.is_finished()),
    )
    .await
    .expect("the move finishes")
    .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    let favourites = h.core.favourites.list().unwrap();
    assert_eq!(favourites.len(), 1);
    assert_eq!(favourites[0].uri, uri("lautta://user-documents/sub/x"));
}

#[tokio::test]
async fn favourites_follow_moves_to_another_place() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/x")).unwrap();
    write(&h.root.join("Documents/x/f.txt"), b"f");
    let x = uri("lautta://user-documents/x");
    h.core.favourites.add(&x, "x", None, true).unwrap();
    h.core
        .favourites
        .add(&uri("lautta://user-documents/x/f.txt"), "f", None, false)
        .unwrap();
    let started = h
        .core
        .copy_or_move(OperationKind::Move, vec![x], uri("lautta://user-downloads/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert!(h.root.join("Downloads/x/f.txt").exists());
    let mut moved: Vec<String> = h
        .core
        .favourites
        .list()
        .unwrap()
        .into_iter()
        .map(|f| f.uri.to_string())
        .collect();
    moved.sort();
    assert_eq!(
        moved,
        ["lautta://user-downloads/x", "lautta://user-downloads/x/f.txt"]
    );
}

#[tokio::test]
async fn a_file_kept_beside_another_in_a_merged_folder_takes_its_favourite_to_the_new_name() {
    let h = home().await;
    write(&h.root.join("Documents/x/f.txt"), b"moved");
    write(&h.root.join("Downloads/x/f.txt"), b"stays");
    h.core
        .favourites
        .add(&uri("lautta://user-documents/x/f.txt"), "f", None, false)
        .unwrap();
    h.core
        .favourites
        .add(&uri("lautta://user-downloads/x/f.txt"), "other f", None, false)
        .unwrap();
    let started = h
        .core
        .copy_or_move(
            OperationKind::Move,
            vec![uri("lautta://user-documents/x")],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    for choice in [ConflictChoice::Merge, ConflictChoice::KeepBoth] {
        let asked = tokio::time::timeout(
            Duration::from_secs(10),
            h.core.engine.wait_for(id, |s| {
                matches!(s.state, TransferState::Waiting(_)) || s.state.is_finished()
            }),
        )
        .await
        .expect("the move asks or finishes")
        .unwrap();
        assert_eq!(
            asked.state,
            TransferState::Waiting(WaitReason::Question),
            "{choice:?}"
        );
        let (seq, _) = h.core.engine.questions(id).unwrap()[0].clone();
        h.core.engine.answer(id, seq, choice, false).unwrap();
    }
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert!(!h.root.join("Documents/x").exists());
    let mut names: Vec<String> = std::fs::read_dir(h.root.join("Downloads/x"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2);
    let kept = names.iter().find(|n| *n != "f.txt").unwrap();
    assert_eq!(
        std::fs::read(h.root.join("Downloads/x").join(kept)).unwrap(),
        b"moved"
    );
    let x = uri("lautta://user-downloads/x/");
    let mut wanted = vec![
        x.join(kept.as_bytes()).unwrap().to_string(),
        x.join(b"f.txt").unwrap().to_string(),
    ];
    wanted.sort();
    assert_eq!(favourite_uris(&h), wanted);
}

#[tokio::test]
async fn a_cancelled_move_leaves_favourites_where_they_were() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/x")).unwrap();
    std::fs::create_dir_all(h.root.join("Documents/sub/x")).unwrap();
    let x = uri("lautta://user-documents/x");
    h.core.favourites.add(&x, "x", None, true).unwrap();
    h.core
        .favourites
        .add(&uri("lautta://user-documents/sub/x"), "other x", None, true)
        .unwrap();
    let started = h
        .core
        .copy_or_move(OperationKind::Move, vec![x], uri("lautta://user-documents/sub/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    h.core.engine.cancel(id).unwrap();
    h.core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert!(h.root.join("Documents/x").is_dir());
    assert_eq!(
        favourite_uris(&h),
        ["lautta://user-documents/sub/x", "lautta://user-documents/x"]
    );
}

#[tokio::test]
async fn a_skipped_move_leaves_favourites_where_they_were() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/sub")).unwrap();
    write(&h.root.join("Documents/x"), b"moved");
    write(&h.root.join("Documents/sub/x"), b"stays");
    let x = uri("lautta://user-documents/x");
    h.core.favourites.add(&x, "x", None, true).unwrap();
    h.core
        .favourites
        .add(&uri("lautta://user-documents/sub/x"), "other x", None, true)
        .unwrap();
    let started = h
        .core
        .copy_or_move(OperationKind::Move, vec![x], uri("lautta://user-documents/sub/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| matches!(s.state, TransferState::Waiting(_)))
        .await
        .unwrap();
    h.core.engine.answer(id, 0, ConflictChoice::Skip, false).unwrap();
    h.core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert!(h.root.join("Documents/x").is_file());
    assert_eq!(
        favourite_uris(&h),
        ["lautta://user-documents/sub/x", "lautta://user-documents/x"]
    );
}

#[tokio::test]
async fn a_move_kept_beside_another_takes_its_favourite_to_the_new_name() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/sub")).unwrap();
    write(&h.root.join("Documents/x"), b"moved");
    write(&h.root.join("Documents/sub/x"), b"stays");
    let x = uri("lautta://user-documents/x");
    h.core.favourites.add(&x, "x", None, true).unwrap();
    h.core
        .favourites
        .add(&uri("lautta://user-documents/sub/x"), "other x", None, true)
        .unwrap();
    let started = h
        .core
        .copy_or_move(OperationKind::Move, vec![x], uri("lautta://user-documents/sub/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| matches!(s.state, TransferState::Waiting(_)))
        .await
        .unwrap();
    h.core
        .engine
        .answer(id, 0, ConflictChoice::KeepBoth, false)
        .unwrap();
    let done = tokio::time::timeout(
        Duration::from_secs(10),
        h.core.engine.wait_for(id, |s| s.state.is_finished()),
    )
    .await
    .expect("the answered move finishes")
    .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    let mut names: Vec<String> = std::fs::read_dir(h.root.join("Documents/sub"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2);
    let kept = names.iter().find(|n| *n != "x").unwrap();
    let sub = uri("lautta://user-documents/sub/");
    let mut wanted = vec![
        sub.join(kept.as_bytes()).unwrap().to_string(),
        sub.join(b"x").unwrap().to_string(),
    ];
    wanted.sort();
    assert_eq!(favourite_uris(&h), wanted);
}

fn favourite_uris(h: &Home) -> Vec<String> {
    let mut uris: Vec<String> = h
        .core
        .favourites
        .list()
        .unwrap()
        .into_iter()
        .map(|f| f.uri.to_string())
        .collect();
    uris.sort();
    uris
}

#[tokio::test]
async fn delete_to_the_trash_and_restore() {
    let h = home().await;
    write(&h.root.join("Documents/old.txt"), b"old");
    let item = uri("lautta://user-documents/old.txt");
    let transfer = h.core.delete(std::slice::from_ref(&item)).await.unwrap();
    assert!(transfer.transfer.is_none(), "trashed locally, no transfer");
    assert!(!h.root.join("Documents/old.txt").exists());
    let rows = h.core.trash.list().unwrap();
    assert_eq!(rows.len(), 1);
    h.core.restore(rows[0].id).await.unwrap();
    assert_eq!(std::fs::read(h.root.join("Documents/old.txt")).unwrap(), b"old");
    assert!(h.core.trash.list().unwrap().is_empty());
}

#[tokio::test]
async fn delete_permanently_when_the_trash_is_off() {
    let h = home().await;
    h.core.apply_settings(Settings {
        recently_deleted: false,
        ..Settings::default()
    });
    write(&h.root.join("Documents/gone/f"), b"f");
    let id = h
        .core
        .delete(&[uri("lautta://user-documents/gone")])
        .await
        .unwrap()
        .transfer
        .expect("a delete transfer");
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert!(!h.root.join("Documents/gone").exists());
    assert!(h.core.trash.list().unwrap().is_empty());
}

#[tokio::test]
async fn only_this_devices_folders_delete_to_the_trash() {
    let h = home().await;
    write(&h.root.join("media/CARD/photo.jpg"), b"p");
    h.core.locations.refresh();
    let doc = uri("lautta://user-documents/a");
    let card = uri("lautta://vol-CARD/photo.jpg");
    assert!(h.core.deletes_to_trash(&doc));
    assert!(!h.core.deletes_to_trash(&card), "volumes delete permanently");
    assert!(!h.core.deletes_to_trash(&uri("lautta://nv-1/a")), "so do servers");

    let id = h
        .core
        .delete(std::slice::from_ref(&card))
        .await
        .unwrap()
        .transfer
        .expect("a delete transfer");
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert!(!h.root.join("media/CARD/photo.jpg").exists());
    assert!(h.core.trash.list().unwrap().is_empty());

    h.core.apply_settings(Settings {
        recently_deleted: false,
        ..Settings::default()
    });
    assert!(!h.core.deletes_to_trash(&doc), "the Trash is switched off");
}

#[tokio::test]
async fn copy_between_locations() {
    let h = home().await;
    write(&h.root.join("Downloads/pics/1.jpg"), b"one");
    write(&h.root.join("Downloads/pics/2.jpg"), b"two");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-downloads/pics")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        std::fs::read(h.root.join("Documents/pics/2.jpg")).unwrap(),
        b"two"
    );
    assert!(
        h.root.join("Downloads/pics/1.jpg").exists(),
        "copy keeps the source"
    );
}

#[tokio::test]
async fn large_plans_need_the_summary() {
    let h = home().await;
    h.core.apply_settings(Settings {
        large_op_items: 1,
        ..Settings::default()
    });
    write(&h.root.join("Downloads/a"), b"a");
    write(&h.root.join("Downloads/b"), b"b");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Move,
            vec![uri("lautta://user-downloads/a"), uri("lautta://user-downloads/b")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    let Started::NeedsSummary(plan) = started else {
        panic!("over the threshold")
    };
    assert!(
        h.root.join("Downloads/a").exists(),
        "nothing happens before confirming"
    );
    let id = h.core.start_plan(*plan).await.unwrap();
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert!(h.root.join("Documents/a").exists() && h.root.join("Documents/b").exists());
    assert!(!h.root.join("Downloads/a").exists());
}

#[tokio::test]
async fn settings_changes_are_announced() {
    let h = home().await;
    let mut rx = h.core.watch_settings();
    h.core.apply_settings(Settings::default());
    assert!(!rx.has_changed().unwrap(), "the same settings are no change");
    h.core.apply_settings(Settings {
        sort_descending: true,
        ..Settings::default()
    });
    assert!(rx.has_changed().unwrap());
    let first = *rx.borrow_and_update();
    assert!(h.core.view_prefs().descending);
    h.core.apply_settings(Settings {
        sort_descending: true,
        remorse_seconds: 99,
        ..Settings::default()
    });
    assert!(rx.has_changed().unwrap(), "every changed key counts");
    assert!(*rx.borrow_and_update() > first);
    h.core.apply_settings(Settings {
        sort_descending: true,
        remorse_seconds: 10,
        ..Settings::default()
    });
    assert!(!rx.has_changed().unwrap(), "compared after clamping");
}

#[tokio::test]
async fn listing_uses_the_cache_first() {
    let h = home().await;
    write(&h.root.join("Documents/one"), b"1");
    let docs = uri("lautta://user-documents/");
    let mut first_cached = None;
    let fresh = h
        .core
        .list(&docs, |c| first_cached = Some(c.len()))
        .await
        .unwrap();
    assert_eq!(fresh.len(), 1);
    assert_eq!(first_cached, None, "nothing cached yet");
    write(&h.root.join("Documents/two"), b"2");
    let mut cached = None;
    let fresh = h.core.list(&docs, |c| cached = Some(c.len())).await.unwrap();
    assert_eq!(cached, Some(1), "the cached listing is shown first");
    assert_eq!(fresh.len(), 2);
    h.core.make_folder(&docs, b"three").await.unwrap();
    let mut after = None;
    h.core.list(&docs, |c| after = Some(c.len())).await.unwrap();
    assert_eq!(after, None, "changes made by the app drop the cached listing");
}

fn stored_listings(core: &Core) -> i64 {
    core.db
        .lock()
        .query_row("SELECT count(*) FROM dircache", [], |r| r.get(0))
        .unwrap()
}

#[allow(clippy::used_underscore_binding)]
async fn restart_with_listings_aged(h: Home, days: i64) -> (tempfile::TempDir, Arc<Core>) {
    let Home { _dir, root, core } = h;
    core.list(&uri("lautta://user-documents/"), |_| {}).await.unwrap();
    assert_eq!(stored_listings(&core), 1);
    core.db
        .lock()
        .execute(
            "UPDATE dircache SET fetched_ms = fetched_ms - ?1",
            [days * 24 * 60 * 60 * 1000],
        )
        .unwrap();
    let paths = core.paths.clone();
    drop(core);
    let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
    (_dir, Core::open_with(paths, registry).await.unwrap())
}

#[tokio::test]
async fn keep_stored_listings_sets_how_long_listings_are_kept() {
    let (_dir, core) = restart_with_listings_aged(home().await, 8).await;
    core.apply_settings(Settings {
        listing_cache_days: 30,
        ..Settings::default()
    });
    let docs = uri("lautta://user-documents/");
    assert!(core.dircache.get(&docs).unwrap().is_some(), "kept past a week");
    core.apply_settings(Settings {
        listing_cache_days: 1,
        ..Settings::default()
    });
    assert_eq!(stored_listings(&core), 0, "purged when the setting changes");
}

#[tokio::test]
async fn stored_listings_past_their_age_are_purged_at_start() {
    let (_dir, core) = restart_with_listings_aged(home().await, 8).await;
    core.apply_settings(Settings::default());
    assert_eq!(stored_listings(&core), 0);
}

#[tokio::test]
async fn archives_open_as_locations() {
    let h = home().await;
    let path = h.root.join("Documents/a.zip");
    {
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("inner/readme.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, b"hello").unwrap();
        zip.finish().unwrap();
    }
    let (id, _hold) = h
        .core
        .open_archive(&uri("lautta://user-documents/a.zip"), None)
        .await
        .unwrap();
    assert!(id.starts_with("arc-"));
    assert_eq!(
        h.core
            .open_archive(&uri("lautta://user-documents/a.zip"), None)
            .await
            .unwrap()
            .0,
        id
    );
    let inner = h
        .core
        .list(&Uri::parse(&format!("lautta://{id}/inner")).unwrap(), |_| {})
        .await
        .unwrap();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner[0].name, b"readme.txt");
}

#[tokio::test]
async fn moving_a_file_onto_itself_through_a_linked_folder_offers_no_replace_and_keeps_it() {
    let h = home().await;
    write(&h.root.join("Downloads/f.pdf"), b"only copy");
    std::os::unix::fs::symlink(h.root.join("Downloads"), h.root.join("Documents/dl")).unwrap();
    let mut plan = h
        .core
        .plan(
            OperationKind::Move,
            vec![uri("lautta://user-downloads/f.pdf")],
            uri("lautta://user-documents/dl/"),
        )
        .await
        .unwrap();
    let item = plan
        .items
        .iter_mut()
        .find(|i| i.conflict.is_some())
        .expect("a conflict");
    assert_eq!(
        item.conflict.as_ref().unwrap().choices,
        [ConflictChoice::KeepBoth, ConflictChoice::Skip]
    );
    item.resolution = Some(ConflictChoice::Replace);
    let id = h.core.start_plan(plan).await.unwrap();
    let done = h
        .core
        .engine
        .wait_for(id, |s| {
            s.state.is_finished() || matches!(s.state, TransferState::Waiting(_))
        })
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Waiting(WaitReason::Question));
    let asked: Vec<_> = h
        .core
        .engine
        .questions(id)
        .unwrap()
        .into_iter()
        .flat_map(|(_, c)| c.choices)
        .collect();
    assert_eq!(
        asked,
        [ConflictChoice::KeepBoth, ConflictChoice::Skip],
        "a Replace answer is asked again"
    );
    assert_eq!(
        std::fs::read(h.root.join("Downloads/f.pdf")).ok().as_deref(),
        Some(&b"only copy"[..]),
        "the file still exists"
    );
}

#[tokio::test]
async fn a_copy_into_its_own_folder_never_offers_to_replace_itself() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"a");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/a.txt")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| matches!(s.state, TransferState::Waiting(_)))
        .await
        .unwrap();
    let offered: Vec<_> = h
        .core
        .engine
        .questions(id)
        .unwrap()
        .into_iter()
        .flat_map(|(_, c)| c.choices)
        .collect();
    assert_eq!(offered, [ConflictChoice::KeepBoth, ConflictChoice::Skip]);
}

async fn offered_through_a_linked_folder(
    kind: OperationKind,
    name: &str,
    make: impl Fn(&Path),
) -> Vec<ConflictChoice> {
    let h = home().await;
    make(&h.root.join("Downloads"));
    std::os::unix::fs::symlink(h.root.join("Downloads"), h.root.join("Documents/dl")).unwrap();
    let started = h
        .core
        .copy_or_move(
            kind,
            vec![uri(&format!("lautta://user-downloads/{name}"))],
            uri("lautta://user-documents/dl/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| {
            s.state.is_finished() || matches!(s.state, TransferState::Waiting(_))
        })
        .await
        .unwrap();
    h.core
        .engine
        .questions(id)
        .unwrap()
        .into_iter()
        .flat_map(|(_, c)| c.choices)
        .collect()
}

#[tokio::test]
async fn an_item_moved_or_copied_onto_itself_through_a_linked_folder_is_never_offered_replace() {
    for kind in [OperationKind::Move, OperationKind::Copy] {
        let file =
            offered_through_a_linked_folder(kind, "f.pdf", |d| write(&d.join("f.pdf"), b"only copy")).await;
        assert_eq!(
            file,
            [ConflictChoice::KeepBoth, ConflictChoice::Skip],
            "{kind:?} file"
        );
        let folder = offered_through_a_linked_folder(kind, "d", |d| write(&d.join("d/x.txt"), b"x")).await;
        assert_eq!(
            folder,
            [ConflictChoice::KeepBoth, ConflictChoice::Skip],
            "{kind:?} folder"
        );
        let link = offered_through_a_linked_folder(kind, "l", |d| {
            write(&d.join("t.txt"), b"t");
            std::os::unix::fs::symlink("t.txt", d.join("l")).unwrap();
        })
        .await;
        assert_eq!(
            link,
            [ConflictChoice::KeepBoth, ConflictChoice::Skip],
            "{kind:?} link"
        );
    }
}

#[tokio::test]
async fn resume_chosen_for_a_phone_folder_finishes_the_copy() {
    let h = home().await;
    let data: Vec<u8> = (0..4096u32).map(|i| (i % 256).to_u8()).collect();
    write(&h.root.join("Downloads/big.bin"), &data);
    write(&h.root.join("Documents/big.bin"), &data[..1024]);
    let mut plan = h
        .core
        .plan(
            OperationKind::Copy,
            vec![uri("lautta://user-downloads/big.bin")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    let item = plan
        .items
        .iter_mut()
        .find(|i| i.conflict.is_some())
        .expect("a conflict");
    assert!(
        item.conflict
            .as_ref()
            .unwrap()
            .choices
            .contains(&ConflictChoice::Resume),
        "Resume is offered"
    );
    item.resolution = Some(ConflictChoice::Resume);
    let id = h.core.start_plan(plan).await.unwrap();
    let done = h
        .core
        .engine
        .wait_for(id, |s| {
            s.state.is_finished() || matches!(s.state, TransferState::Waiting(_))
        })
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(std::fs::read(h.root.join("Documents/big.bin")).unwrap(), data);
}

fn recent_names(core: &Core) -> Vec<(String, String)> {
    core.recent_rows(&RecentsFilter::default())
        .unwrap()
        .into_iter()
        .map(|r| (r.name, r.uri))
        .collect()
}

fn recent(name: &str, uri: &str) -> (String, String) {
    (name.to_owned(), uri.to_owned())
}

#[tokio::test]
async fn device_recents_hide_once_gone_and_come_back_from_the_trash() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"a");
    write(&h.root.join("Documents/b.txt"), b"b");
    write(&h.root.join("Documents/c.txt"), b"c");
    for (name, at) in [("a.txt", 3), ("b.txt", 2), ("c.txt", 1)] {
        let item = uri(&format!("lautta://user-documents/{name}"));
        h.core
            .recents
            .record_at(&item, name, RecentKind::Opened, at)
            .unwrap();
    }
    let all = vec![
        recent("a.txt", "lautta://user-documents/a.txt"),
        recent("b.txt", "lautta://user-documents/b.txt"),
        recent("c.txt", "lautta://user-documents/c.txt"),
    ];
    assert_eq!(recent_names(&h.core), all);

    h.core
        .delete(&[uri("lautta://user-documents/a.txt")])
        .await
        .unwrap();
    std::fs::remove_file(h.root.join("Documents/c.txt")).unwrap();
    assert_eq!(recent_names(&h.core), all[1..2], "trashed and removed elsewhere");
    let tiles: Vec<String> = h
        .core
        .recent_tiles(ROW_TILES, &h.core.settings())
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(tiles, ["b.txt"], "Browse's row hides them too");

    let trashed = h.core.trash.list().unwrap();
    h.core.restore(trashed[0].id).await.unwrap();
    write(&h.root.join("Documents/c.txt"), b"c");
    assert_eq!(recent_names(&h.core), all, "back once they are back");
}

#[tokio::test]
async fn recents_follow_renames() {
    let h = home().await;
    write(&h.root.join("Documents/x/a.txt"), b"a");
    let folder = uri("lautta://user-documents/x");
    let file = uri("lautta://user-documents/x/a.txt");
    h.core
        .recents
        .record_at(&folder, "x", RecentKind::Opened, 2)
        .unwrap();
    h.core
        .recents
        .record_at(&file, "a.txt", RecentKind::Opened, 1)
        .unwrap();
    h.core.rename(&folder, b"y").await.unwrap();
    assert_eq!(
        recent_names(&h.core),
        [
            recent("y", "lautta://user-documents/y"),
            recent("a.txt", "lautta://user-documents/y/a.txt")
        ]
    );
}

#[tokio::test]
async fn recents_follow_moves() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"a");
    std::fs::create_dir_all(h.root.join("Documents/sub")).unwrap();
    let a = uri("lautta://user-documents/a.txt");
    h.core.recents.record(&a, "a.txt", RecentKind::Opened).unwrap();
    let started = h
        .core
        .copy_or_move(OperationKind::Move, vec![a], uri("lautta://user-documents/sub/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        recent_names(&h.core),
        [recent("a.txt", "lautta://user-documents/sub/a.txt")]
    );
}

#[tokio::test]
async fn heap_is_trimmed_once_each_time_the_app_goes_to_the_background() {
    let h = home().await;
    let active = || h.core.index.as_ref().unwrap().conditions().app_active;
    h.core.set_app_active(true);
    assert_eq!(h.core.heap_trims(), 0, "trimmed while in front");
    assert!(active());
    h.core.set_app_active(false);
    assert_eq!(h.core.heap_trims(), 1);
    assert!(!active());
    h.core.set_app_active(false);
    assert_eq!(
        h.core.heap_trims(),
        1,
        "trimmed again while still in the background"
    );
    h.core.set_app_active(true);
    assert_eq!(h.core.heap_trims(), 1, "trimmed on coming back");
    assert!(active());
    h.core.set_app_active(false);
    assert_eq!(h.core.heap_trims(), 2);
}

async fn move_into_downloads(h: &Home, item: &str) {
    let started = h
        .core
        .copy_or_move(
            OperationKind::Move,
            vec![uri(item)],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small moves start at once")
    };
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed, "{done:?}");
}

#[tokio::test]
async fn a_pdf_moved_to_another_place_keeps_its_recents_entry_and_page() {
    let h = home().await;
    write(&h.root.join("Documents/a.pdf"), b"pdf");
    let src = uri("lautta://user-documents/a.pdf");
    h.core.recents.record(&src, "a.pdf", RecentKind::Opened).unwrap();
    h.core.recents.set_page(&src, 5).unwrap();
    move_into_downloads(&h, "lautta://user-documents/a.pdf").await;
    assert!(h.root.join("Downloads/a.pdf").is_file());
    let dst = uri("lautta://user-downloads/a.pdf");
    assert_eq!(
        (recent_names(&h.core), h.core.recents.page(&dst).unwrap()),
        (vec![recent("a.pdf", "lautta://user-downloads/a.pdf")], Some(5))
    );
    assert_eq!(h.core.recents.page(&src).unwrap(), None);
}

#[tokio::test]
async fn a_folder_moved_to_another_place_takes_its_recents_and_pages_to_that_place() {
    let h = home().await;
    write(&h.root.join("Documents/Books/b.pdf"), b"pdf");
    let src = uri("lautta://user-documents/Books/b.pdf");
    h.core.recents.record(&src, "b.pdf", RecentKind::Opened).unwrap();
    h.core.recents.set_page(&src, 7).unwrap();
    move_into_downloads(&h, "lautta://user-documents/Books").await;
    assert!(!h.root.join("Documents/Books").exists());
    h.core.recents.purge_location("user-documents").unwrap();
    let dst = uri("lautta://user-downloads/Books/b.pdf");
    assert_eq!(
        (recent_names(&h.core), h.core.recents.page(&dst).unwrap()),
        (
            vec![recent("b.pdf", "lautta://user-downloads/Books/b.pdf")],
            Some(7)
        )
    );
}

#[tokio::test]
async fn followers_hear_which_files_left_their_place() {
    let h = home().await;
    for name in ["trashed", "renamed", "moved", "deleted"] {
        write(&h.root.join("Documents").join(name), b"x");
    }
    let from = |name: &str| uri(&format!("lautta://user-documents/{name}"));
    drop(h.core.departures.follow());
    let mut left = h.core.departures.follow();
    let gone = |name: &str| Departure {
        from: from(name),
        to: None,
    };

    h.core.delete(&[from("trashed")]).await.unwrap();
    assert_eq!(left.try_recv(), Ok(gone("trashed")));

    h.core.rename(&from("renamed"), b"new").await.unwrap();
    let renamed = left.try_recv().unwrap();
    assert_eq!(renamed.from, from("renamed"));
    assert_eq!(renamed.renamed_to(), Some(&from("new")));

    move_into_downloads(&h, "lautta://user-documents/moved").await;
    let moved = left.try_recv().unwrap();
    assert_eq!(moved.from, from("moved"));
    assert_eq!(moved.to, Some(uri("lautta://user-downloads/moved")));
    assert_eq!(moved.renamed_to(), None);

    h.core.apply_settings(Settings {
        recently_deleted: false,
        ..Settings::default()
    });
    h.core.delete(&[from("deleted")]).await.unwrap();
    let last = tokio::time::timeout(Duration::from_secs(10), left.recv())
        .await
        .unwrap();
    assert_eq!(last, Some(gone("deleted")));
    left.try_recv().unwrap_err();
}
