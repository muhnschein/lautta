// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lautta_core::app::{Core, Started};
use lautta_core::app_transfers::{shown_state, state_name, Direction, ProgressBook, TransferGroup};
use lautta_core::compress::ArchiveKind;
use lautta_core::locations::{Location, LocationKind, LocationRegistry};
use lautta_core::ops::OperationKind;
use lautta_core::paths::AppPaths;
use lautta_core::provider::memory::MemoryProvider;
use lautta_core::settings::Settings;
use lautta_core::transfer::{TransferEvent, TransferState, TransferSummary, WaitReason};
use lautta_core::{Error, ErrorKind, Uri};
use std::path::Path;
use std::sync::Arc;

mod wait;

struct Home {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    paths: AppPaths,
    core: Arc<Core>,
}

async fn open(paths: &AppPaths, root: &Path) -> Arc<Core> {
    let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
    Core::open_with(paths.clone(), registry).await.unwrap()
}

async fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["Documents", "Downloads"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let paths = AppPaths::new(&root);
    let core = open(&paths, &root).await;
    Home {
        _dir: dir,
        root,
        paths,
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

async fn conflicting_copy(h: &Home) -> i64 {
    write(&h.root.join("Documents/a.txt"), b"new content");
    write(&h.root.join("Downloads/a.txt"), b"old");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/a.txt")],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copies start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| s.state == TransferState::Waiting(WaitReason::Question))
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn the_list_groups_questions_and_history() {
    let h = home().await;
    let id = conflicting_copy(&h).await;
    let book = ProgressBook::default();

    let rows = h.core.transfer_rows(&book);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].group, TransferGroup::Waiting);
    assert_eq!(rows[0].questions, 1);
    assert_eq!(rows[0].direction.name(), "local");
    assert_eq!(rows[0].kind_name(), "copy");
    assert_eq!(rows[0].summary.title, "a.txt");
    assert_eq!(rows[0].dest_address, "Downloads");

    let questions = h.core.question_list(id).unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["name"], "a.txt");
    assert_eq!(questions[0]["kind"], "copy");
    assert_eq!(questions[0]["more"], false);
    assert_eq!(questions[0]["src_size"], 11);
    assert_eq!(questions[0]["dst_size"], 3);

    let bad = h.core.answer_question(id, 0, "obliterate", false).unwrap_err();
    assert_eq!(bad.kind, ErrorKind::InvalidArgument);
    h.core.answer_question(id, 0, "Replace", false).unwrap();
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        std::fs::read(h.root.join("Downloads/a.txt")).unwrap(),
        b"new content"
    );

    let rows = h.core.transfer_rows(&book);
    assert_eq!(rows[0].group, TransferGroup::History);
    assert_eq!(rows[0].questions, 0);
    assert_eq!(h.core.clear_history(), 1);
    assert!(h.core.transfer_rows(&book).is_empty());
    assert_eq!(h.core.clear_history(), 0);
}

#[tokio::test]
async fn only_a_finished_task_can_be_removed_from_the_list() {
    let h = home().await;
    let id = conflicting_copy(&h).await;
    let book = ProgressBook::default();

    assert!(!h.core.forget_finished(id));
    assert_eq!(h.core.transfer_rows(&book).len(), 1);

    h.core.answer_question(id, 0, "Replace", false).unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.core.engine.wait_for(id, |s| s.state.is_finished()),
    )
    .await
    .expect("the answered copy finishes")
    .unwrap();
    assert!(h.core.forget_finished(id));
    assert!(h.core.transfer_rows(&book).is_empty());
    assert!(!h.core.forget_finished(id));
}

#[tokio::test]
async fn a_task_names_the_folder_it_copies_to() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"a");
    std::fs::create_dir_all(h.root.join("Downloads/Inbox")).unwrap();
    for dest in ["lautta://user-downloads/Inbox", "lautta://user-downloads/"] {
        let started = h
            .core
            .copy_or_move(
                OperationKind::Copy,
                vec![uri("lautta://user-documents/a.txt")],
                uri(dest),
            )
            .await
            .unwrap();
        let Started::Transfer(id) = started else {
            panic!("small copies start at once")
        };
        h.core
            .engine
            .wait_for(id, |s| s.state.is_finished())
            .await
            .unwrap();
    }
    let mut names: Vec<String> = h
        .core
        .transfer_rows(&ProgressBook::default())
        .into_iter()
        .map(|r| r.dest_name)
        .collect();
    names.sort();
    assert_eq!(names, ["Downloads", "Inbox"]);
}

#[tokio::test]
async fn a_question_names_the_copy_keep_both_then_makes() {
    let h = home().await;
    write(&h.root.join("Documents/backup.tar.gz"), b"new");
    write(&h.root.join("Downloads/backup.tar.gz"), b"old");
    let Started::Transfer(id) = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/backup.tar.gz")],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap()
    else {
        panic!("small copies start at once")
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.core
            .engine
            .wait_for(id, |s| s.state == TransferState::Waiting(WaitReason::Question)),
    )
    .await
    .expect("the copy asks")
    .unwrap();
    let questions = h.core.question_list(id).unwrap();
    assert_eq!(questions[0]["keep_both_name"], "backup 2.tar.gz");
    h.core.answer_question(id, 0, "KeepBoth", false).unwrap();
    let done = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.core.engine.wait_for(id, |s| s.state.is_finished()),
    )
    .await
    .expect("the copy finishes")
    .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        std::fs::read(h.root.join("Downloads/backup 2.tar.gz")).unwrap(),
        b"new"
    );
}

#[tokio::test]
async fn questions_carry_what_the_conflict_screen_shows() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"new");
    write(&h.root.join("Documents/b.jpg"), b"new");
    write(&h.root.join("Downloads/a.txt"), b"old");
    write(&h.root.join("Downloads/b.jpg"), b"old");
    let Started::Transfer(id) = h
        .core
        .copy_or_move(
            OperationKind::Move,
            vec![
                uri("lautta://user-documents/a.txt"),
                uri("lautta://user-documents/b.jpg"),
            ],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap()
    else {
        panic!("small moves start at once")
    };
    let core = h.core.clone();
    h.core
        .engine
        .wait_for(id, move |_| core.engine.questions(id).is_ok_and(|q| q.len() == 2))
        .await
        .unwrap();

    let questions = h.core.question_list(id).unwrap();
    let image = questions
        .iter()
        .find(|q| q["name"] == "b.jpg")
        .expect("b.jpg is asked about");
    assert_eq!(image["kind"], "move");
    assert_eq!(image["more"], true);
    assert_eq!(image["source"], "lautta://user-documents/b.jpg");
    assert_eq!(image["destination"], "lautta://user-downloads/b.jpg");
    assert_eq!(image["source_look"]["category"], "image");
    let src = image["source_look"]["thumbnailSource"].as_str().unwrap();
    let dst = image["destination_look"]["thumbnailSource"].as_str().unwrap();
    assert!(
        src.starts_with("file://") && src.contains("/Documents/b.jpg#"),
        "{src}"
    );
    assert!(
        dst.starts_with("file://") && dst.contains("/Downloads/b.jpg#"),
        "{dst}"
    );
}

#[tokio::test]
async fn every_question_but_the_last_offers_to_answer_the_further_ones() {
    let h = home().await;
    for name in ["a.txt", "b.txt", "c.txt"] {
        write(&h.root.join("Documents").join(name), b"new");
        write(&h.root.join("Downloads").join(name), b"old");
    }
    let sources = ["a.txt", "b.txt", "c.txt"].map(|n| uri(&format!("lautta://user-documents/{n}")));
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            sources.to_vec(),
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copies start at once")
    };
    let mut offered = Vec::new();
    for _ in 0..3 {
        let core = h.core.clone();
        let asks = move |_: &_| core.engine.questions(id).is_ok_and(|q| !q.is_empty());
        h.core.engine.wait_for(id, asks).await.unwrap();
        let first = &h.core.question_list(id).unwrap()[0];
        offered.push(first["more"].as_bool().unwrap());
        let item = u32::try_from(first["item"].as_u64().unwrap()).unwrap();
        h.core.answer_question(id, item, "Skip", false).unwrap();
    }
    assert_eq!(offered, [true, true, false]);
}

#[tokio::test]
async fn an_album_folder_offers_to_answer_for_what_is_inside_it() {
    let h = home().await;
    write(&h.root.join("Documents/Album/a.jpg"), b"new");
    write(&h.root.join("Downloads/Album/a.jpg"), b"old");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/Album")],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copies start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| s.state == TransferState::Waiting(WaitReason::Question))
        .await
        .unwrap();
    assert_eq!(h.core.question_list(id).unwrap()[0]["more"], true);
}

fn nas(h: &Home) -> MemoryProvider {
    let nas = MemoryProvider::default();
    nas.add_dir("/album");
    nas.add_file("/album/a.jpg", b"a", 1_000);
    let server = LocationKind::Server {
        provider: "sftp".into(),
    };
    h.core.locations.register(
        Location::remote("nv-nas", server, "NAS", None),
        Arc::new(nas.clone()),
    );
    nas
}

#[tokio::test]
async fn a_long_preparation_shows_in_activity_runs_once_and_can_be_cancelled() {
    let h = home().await;
    let nas = nas(&h);
    let held = nas.hold_next("list", "/album");
    let paste = |core: Arc<Core>| async move {
        let album = vec![uri("lautta://nv-nas/album")];
        core.copy_or_move(OperationKind::Copy, album, uri("lautta://user-downloads/"))
            .await
    };
    let mut events = h.core.engine.subscribe();
    let first = tokio::spawn(paste(h.core.clone()));
    held.reached.await.unwrap();
    assert_eq!(
        paste(h.core.clone()).await.unwrap(),
        Started::Nothing,
        "tapped twice"
    );
    let rows = || h.core.transfer_rows(&ProgressBook::default());
    wait::eventually("the preparation shows", || !rows().is_empty()).await;
    let row = rows().remove(0);
    let id = row.summary.id;
    assert_eq!(shown_state(&row.summary), "preparing");
    assert_eq!(events.recv().await.unwrap(), TransferEvent::Changed(id));
    assert_eq!(
        (
            row.group,
            row.direction,
            row.summary.title.as_str(),
            row.dest_name.as_str()
        ),
        (TransferGroup::Active, Direction::Download, "album", "Downloads")
    );
    assert_eq!(h.core.task(id), Some(row.summary));
    assert_eq!(h.core.task(id - 1), None);
    h.core.preparations.cancel(id);
    assert_eq!(first.await.unwrap().unwrap_err().kind, ErrorKind::Canceled);
    assert!(rows().is_empty());
    let Started::Transfer(id) = paste(h.core.clone()).await.unwrap() else {
        panic!("it can be asked again");
    };
    assert_eq!(
        shown_state(&h.core.task(id).unwrap()),
        state_name(h.core.engine.get(id).unwrap().state)
    );
}

#[tokio::test]
async fn a_delete_on_a_server_is_prepared_once_and_stops_before_anything_is_gone() {
    let h = home().await;
    let nas = nas(&h);
    let held = nas.hold_next("list", "/album");
    let delete = |core: Arc<Core>| async move { core.delete(&[uri("lautta://nv-nas/album")]).await };
    let first = tokio::spawn(delete(h.core.clone()));
    held.reached.await.unwrap();
    write(&h.root.join("Documents/a.txt"), b"a");
    let doc = uri("lautta://user-documents/a.txt");
    let inside = uri("lautta://nv-nas/album/a.jpg");
    let again = h
        .core
        .delete(&[doc.clone(), uri("lautta://nv-nas/album"), inside])
        .await;
    let again = again.unwrap();
    assert_eq!((again.transfer, again.gone, again.error), (None, vec![doc], None));
    wait::eventually("the preparation shows", || !h.core.tasks().is_empty()).await;
    let row = h.core.tasks().remove(0);
    assert_eq!(h.core.task_direction(&row), Direction::Delete);
    h.core.preparations.cancel(row.id);
    assert_eq!(first.await.unwrap().unwrap_err().kind, ErrorKind::Canceled);
    assert!(nas.exists("/album/a.jpg"));
}

#[tokio::test]
async fn a_compress_cancelled_while_its_size_is_read_leaves_nothing() {
    let h = home().await;
    let nas = nas(&h);
    let held = nas.hold_next("list", "/album");
    let compress = |core: Arc<Core>| async move {
        let (album, dest) = (uri("lautta://nv-nas/album"), uri("lautta://user-downloads/"));
        core.compress(&[album], &dest, "album", ArchiveKind::Zip, None)
            .await
    };
    let first = tokio::spawn(compress(h.core.clone()));
    held.reached.await.unwrap();
    let again = compress(h.core.clone()).await.unwrap_err();
    assert_eq!(again.kind, ErrorKind::Canceled, "tapped twice");
    wait::eventually("the preparation shows", || !h.core.tasks().is_empty()).await;
    h.core.preparations.cancel(h.core.tasks()[0].id);
    assert_eq!(first.await.unwrap().unwrap_err().kind, ErrorKind::Canceled);
    assert_eq!(h.core.tasks(), []);
    assert_eq!(std::fs::read_dir(h.root.join("Downloads")).unwrap().count(), 0);
}

#[tokio::test]
async fn compress_goes_on_when_the_size_cannot_be_read() {
    let h = home().await;
    let nas = nas(&h);
    nas.fail_next("list", "/album", Error::kind(ErrorKind::ConnectionLost));
    let (album, dest) = (uri("lautta://nv-nas/album"), uri("lautta://user-downloads/"));
    let id = h
        .core
        .compress(&[album], &dest, "album", ArchiveKind::Zip, None)
        .await;
    assert_eq!(h.core.engine.items(id.unwrap()).unwrap()[0].plan.size, None);
}

#[tokio::test]
async fn a_single_question_about_a_file_and_a_folder_covers_nothing_more() {
    let h = home().await;
    write(&h.root.join("Documents/a"), b"a file");
    write(&h.root.join("Downloads/a/inside"), b"in a folder");
    let from = vec![uri("lautta://user-documents/a")];
    let started = h
        .core
        .copy_or_move(OperationKind::Copy, from, uri("lautta://user-downloads/"));
    let Started::Transfer(id) = started.await.unwrap() else {
        panic!("small copies start at once")
    };
    let asked = |s: &TransferSummary| s.state == TransferState::Waiting(WaitReason::Question);
    h.core.engine.wait_for(id, asked).await.unwrap();
    assert_eq!(h.core.question_list(id).unwrap()[0]["more"], false);
}

#[tokio::test]
async fn deleting_something_that_is_gone_already_is_no_failure() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"a");
    let doc = uri("lautta://user-documents/a.txt");
    let gone = uri("lautta://user-documents/gone.txt");
    let deleted = h.core.delete(&[doc.clone(), gone.clone()]).await.unwrap();
    assert_eq!((deleted.gone, deleted.error), (vec![doc, gone], None));
}

#[tokio::test]
async fn moving_something_to_where_it_is_starts_nothing() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"here");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Move,
            vec![uri("lautta://user-documents/a.txt")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    assert_eq!(started, Started::Nothing);
    assert!(h.core.transfer_rows(&ProgressBook::default()).is_empty());
}

#[tokio::test]
async fn the_details_say_how_copies_were_checked() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"text");
    let documents = uri("lautta://user-documents/");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/a.txt")],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copies start at once")
    };
    let mut s = h.core.engine.get(id).unwrap();
    assert_eq!(h.core.checked_by(&s, &documents), "size");
    s.options.verify_checksums = true;
    assert_eq!(h.core.checked_by(&s, &documents), "checksum");
    assert_eq!(h.core.checked_by(&s, &uri("lautta://unplugged/")), "");
    s.options.verify_checksums = false;
    s.kind = OperationKind::Move;
    assert_eq!(h.core.checked_by(&s, &documents), "checksum", "always for moves");
    let within = uri("lautta://user-downloads/sub");
    assert_eq!(h.core.checked_by(&s, &within), "", "nothing was copied");
    for kind in [OperationKind::Delete, OperationKind::Compress] {
        s.kind = kind;
        assert_eq!(h.core.checked_by(&s, &documents), "");
    }
}

#[tokio::test]
async fn an_error_names_the_place_it_came_from() {
    let h = home().await;
    for (id, name) in [("nv-nas", "NAS"), ("nv-cloud", "Cloud")] {
        let server = LocationKind::Server {
            provider: "sftp".into(),
        };
        h.core.locations.register(
            Location::remote(id, server, name, None),
            Arc::new(MemoryProvider::default()),
        );
    }
    let id = conflicting_copy(&h).await;
    let mut item = h.core.engine.items(id).unwrap().remove(0);
    let mut place = |src: &str, dst: &str, error: &str| {
        item.plan.src = uri(src);
        item.plan.dst = uri(dst);
        item.error = Some(error.to_owned());
        h.core.error_place(&item, &item.plan.dst.parent().unwrap())
    };
    let (phone, nas, cloud) = (
        "lautta://user-downloads/a",
        "lautta://nv-nas/pics/a",
        "lautta://nv-cloud/pics/a",
    );
    for kind in ["AuthFailed", "TooManyConnections", "TimedOut", "LocationGone"] {
        let error = format!("{kind}: x");
        assert_eq!(place(nas, phone, &error), "NAS", "{kind} while downloading");
        assert_eq!(place(phone, nas, &error), "NAS", "{kind} while uploading");
        assert_eq!(place(nas, nas, &error), "NAS", "{kind} within a server");
        assert_eq!(place(nas, cloud, &error), "", "{kind}: either one");
    }
    assert_eq!(place(nas, phone, "NoSpace: x"), "Downloads");
    assert_eq!(place(phone, nas, "NoSpace: x"), "pics");
    assert_eq!(
        place(nas, cloud, "NoSpace: x"),
        "",
        "the phone in between or the server"
    );
    assert_eq!(place(nas, phone, "PermissionDenied: x"), "Downloads");
    let card = "lautta://vol-1234-ABCD/a";
    assert_eq!(place(phone, card, "LocationGone: x"), "Memory card");
    assert_eq!(place(card, phone, "LocationGone: x"), "Memory card");
    item.unreadable = Some(uri(cloud));
    item.plan.src = uri(cloud);
    item.plan.dst = uri(nas);
    item.error = Some("AuthFailed: x".into());
    assert_eq!(h.core.error_place(&item, &uri("lautta://nv-nas/pics")), "Cloud");
}

#[tokio::test]
async fn unfinished_transfers_come_back_paused_or_resumed() {
    let h = home().await;
    assert_eq!(h.core.pending_at_close(), 0, "nothing to finish yet");
    let id = conflicting_copy(&h).await;
    h.core.engine.flush().await;
    assert_eq!(h.core.pending_at_close(), 1, "counts unfinished work");

    let second = open(&h.paths, &h.root).await;
    let report = second.start_transfers(false).await.unwrap();
    assert_eq!((report.restored, report.paused), (1, 1));
    let rows = second.transfer_rows(&ProgressBook::default());
    assert_eq!(rows[0].group, TransferGroup::Paused);
    assert_eq!(rows[0].summary.id, id);

    let third = open(&h.paths, &h.root).await;
    let report = third.start_transfers(true).await.unwrap();
    assert_eq!((report.restored, report.paused), (1, 0));
    third
        .engine
        .wait_for(id, |s| s.state == TransferState::Waiting(WaitReason::Question))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_chosen_limits_and_history_days_reach_the_transfers() {
    let h = home().await;
    let limits = || ["user-documents", "nv-nas"].map(|l| h.core.engine.limit_for(l));
    assert_eq!(limits(), [2, 2]);
    write(&h.root.join("Documents/a.txt"), b"a");
    let docs = vec![uri("lautta://user-documents/a.txt")];
    let started = h
        .core
        .copy_or_move(OperationKind::Copy, docs, uri("lautta://user-downloads/"))
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copies start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    h.core.engine.flush().await;
    let ten_days_ms = 10 * 86_400_000_i64;
    h.core
        .db
        .lock()
        .execute(
            "UPDATE transfers SET finished_ms = finished_ms - ?1",
            [ten_days_ms],
        )
        .unwrap();
    for (days, kept) in [(14, true), (7, false)] {
        let core = open(&h.paths, &h.root).await;
        core.apply_settings(Settings {
            history_retention_days: days,
            ..core.settings()
        });
        core.start_transfers(false).await.unwrap();
        assert_eq!(core.engine.get(id).is_some(), kept, "{days} days");
    }
    h.core.apply_settings(Settings {
        local_concurrency: 4,
        remote_lanes: 1,
        ..h.core.settings()
    });
    assert_eq!(limits(), [4, 1]);
}

#[tokio::test]
async fn a_finished_copy_remembers_how_many_items_were_skipped() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"new a");
    write(&h.root.join("Documents/b.txt"), b"new b");
    write(&h.root.join("Documents/c.txt"), b"new c");
    write(&h.root.join("Downloads/b.txt"), b"old b");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            ["a.txt", "b.txt", "c.txt"]
                .iter()
                .map(|n| uri(&format!("lautta://user-documents/{n}")))
                .collect(),
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copies start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| s.state == TransferState::Waiting(WaitReason::Question))
        .await
        .unwrap();
    let asked = h.core.question_list(id).unwrap();
    let item = u32::try_from(asked[0]["item"].as_i64().unwrap()).unwrap();
    h.core.answer_question(id, item, "Skip", false).unwrap();
    let done = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(
        (done.state, done.items_total, done.items_skipped),
        (TransferState::Completed, 3, 1)
    );
    assert_eq!(std::fs::read(h.root.join("Downloads/b.txt")).unwrap(), b"old b");
    h.core.engine.flush().await;

    let reopened = open(&h.paths, &h.root).await;
    reopened.start_transfers(false).await.unwrap();
    let rows = reopened.transfer_rows(&ProgressBook::default());
    assert_eq!(
        (rows[0].group, rows[0].summary.items_skipped),
        (TransferGroup::History, 1)
    );
}

async fn finished_move(h: &Home, sources: Vec<Uri>, dest: Uri) -> TransferState {
    let started = h
        .core
        .copy_or_move(OperationKind::Move, sources, dest)
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    h.core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap()
        .state
}

fn linked_project(h: &Home) {
    write(&h.root.join("Pictures/Album/song.txt"), b"keep me");
    write(&h.root.join("Downloads/proj/notes.txt"), b"notes");
    std::os::unix::fs::symlink(
        h.root.join("Pictures/Album"),
        h.root.join("Downloads/proj/shared"),
    )
    .unwrap();
}

#[tokio::test]
async fn moving_a_folder_leaves_the_target_of_a_link_inside_it_alone() {
    let h = home().await;
    linked_project(&h);
    let state = finished_move(
        &h,
        vec![uri("lautta://user-downloads/proj")],
        uri("lautta://user-documents/"),
    )
    .await;
    assert_eq!(state, TransferState::Completed);
    assert!(
        h.root.join("Documents/proj/notes.txt").exists(),
        "the folder moved"
    );
    assert_eq!(
        std::fs::read(h.root.join("Pictures/Album/song.txt"))
            .ok()
            .as_deref(),
        Some(&b"keep me"[..]),
        "a file outside the moved folder stays where it was"
    );
}

#[tokio::test]
async fn moving_a_folder_between_phone_folders_takes_its_link_along() {
    let h = home().await;
    linked_project(&h);
    let state = finished_move(
        &h,
        vec![uri("lautta://user-downloads/proj")],
        uri("lautta://user-documents/"),
    )
    .await;
    assert_eq!(state, TransferState::Completed);
    let moved = h.root.join("Documents/proj/shared");
    assert_eq!(
        std::fs::read_link(&moved).ok(),
        Some(h.root.join("Pictures/Album")),
        "the link moved and still points at the same folder"
    );
    assert!(!h.root.join("Downloads/proj").exists(), "nothing stays behind");
}

fn with_nas(h: &Home) -> MemoryProvider {
    let nas = MemoryProvider::default();
    h.core.locations.register(
        Location::remote(
            "nv-nas",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            Some("sftp://nas.home".into()),
        ),
        Arc::new(nas.clone()),
    );
    nas
}

#[tokio::test]
async fn moving_a_folder_to_a_server_skips_a_link_that_leads_outside_it() {
    let h = home().await;
    let nas = with_nas(&h);
    linked_project(&h);
    std::fs::create_dir(h.root.join("Pictures/Album/Empty")).unwrap();
    write(&h.root.join("Pictures/Album/Sub/deep.txt"), b"deep");
    let state = finished_move(
        &h,
        vec![uri("lautta://user-downloads/proj")],
        uri("lautta://nv-nas/"),
    )
    .await;
    assert_eq!(state, TransferState::Failed, "the skipped link counts as failed");
    assert_eq!(nas.read_file("proj/notes.txt").as_deref(), Some(&b"notes"[..]));
    assert!(
        !nas.paths().iter().any(|p| p.starts_with("proj/shared")),
        "nothing the link points at leaves the phone: {:?}",
        nas.paths()
    );
    assert_eq!(
        std::fs::read(h.root.join("Pictures/Album/song.txt"))
            .ok()
            .as_deref(),
        Some(&b"keep me"[..])
    );
    assert!(h.root.join("Pictures/Album/Empty").is_dir());
    assert_eq!(
        std::fs::read(h.root.join("Pictures/Album/Sub/deep.txt"))
            .ok()
            .as_deref(),
        Some(&b"deep"[..])
    );
    assert_eq!(
        std::fs::read_link(h.root.join("Downloads/proj/shared")).ok(),
        Some(h.root.join("Pictures/Album")),
        "the skipped link stays where it was"
    );
    assert!(!h.root.join("Downloads/proj/notes.txt").exists());
}

#[tokio::test]
async fn a_link_stays_when_what_it_shows_could_not_all_move() {
    let h = home().await;
    let nas = with_nas(&h);
    linked_project(&h);
    std::fs::create_dir(h.root.join("Pictures/Album/Empty")).unwrap();
    nas.fail_next(
        "make_dir",
        "proj/shared/Empty",
        lautta_core::Error::kind(ErrorKind::PermissionDenied),
    );
    let state = finished_move(
        &h,
        vec![uri("lautta://user-downloads/proj")],
        uri("lautta://nv-nas/"),
    )
    .await;
    assert_eq!(state, TransferState::Failed);
    assert_eq!(
        std::fs::read_link(h.root.join("Downloads/proj/shared")).ok(),
        Some(h.root.join("Pictures/Album")),
        "the link stays so nothing it showed is lost from view"
    );
}

#[tokio::test]
async fn copying_a_folder_between_phone_folders_copies_what_a_link_shows() {
    let h = home().await;
    linked_project(&h);
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-downloads/proj")],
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
    let copied = h.root.join("Documents/proj/shared");
    assert!(!copied.is_symlink(), "a copy holds the files, not a link");
    assert_eq!(
        std::fs::read(copied.join("song.txt")).ok().as_deref(),
        Some(&b"keep me"[..])
    );
}

#[tokio::test]
async fn getting_ready_to_quit_stops_copies_and_waits_until_local_files_are_let_go() {
    let h = home().await;
    let nas = with_nas(&h);
    nas.add_file("a.txt", b"hello", 1);
    let hold = nas.hold_next("download_into", "a.txt");
    let started = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://nv-nas/a.txt")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), hold.reached)
        .await
        .expect("copy reaches the server")
        .unwrap();
    let busy = h.core.locations.io_semaphore().acquire_owned().await.unwrap();
    let mut exit = Box::pin(h.core.prepare_exit());
    assert!(futures_util::FutureExt::now_or_never(exit.as_mut()).is_none());
    let mut release = hold.release;
    tokio::time::timeout(std::time::Duration::from_secs(10), release.closed())
        .await
        .expect("running copy is dropped");
    h.core.engine.flush().await;
    assert!(futures_util::FutureExt::now_or_never(exit.as_mut()).is_none());
    drop(busy);
    tokio::time::timeout(std::time::Duration::from_secs(10), exit)
        .await
        .expect("ready once local files are let go");
    assert_eq!(h.core.engine.get(id).unwrap().state, TransferState::Running);
    assert!(!h.root.join("Documents/a.txt").exists());
}
