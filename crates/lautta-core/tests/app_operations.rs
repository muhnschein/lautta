// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lautta_core::app::{Core, Started};
use lautta_core::app_archives::ArchiveHold;
use lautta_core::app_operations::*;
use lautta_core::app_transfers::split_error;
use lautta_core::compress::ArchiveKind;
use lautta_core::entry::{cap, ms_to_system_time, Capabilities, Kind};
use lautta_core::locations::{Location, LocationKind, LocationRegistry};
use lautta_core::num::Num as _;
use lautta_core::ops::{ConflictChoice, OperationKind, PlanHold};
use lautta_core::password::Password;
use lautta_core::paths::AppPaths;
use lautta_core::provider::local::LocalProvider;
use lautta_core::provider::memory::{Hold, MemoryProvider};
use lautta_core::provider::Lane;
use lautta_core::settings::Settings;
use lautta_core::transfer::{TransferId, TransferState, TransferSummary, WaitReason};
use lautta_core::vpath::VPath;
use lautta_core::{Error, ErrorKind, Uri};
use std::path::Path;
use std::sync::Arc;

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

async fn finish(h: &Home, started: Started) {
    let Started::Transfer(id) = started else {
        panic!("expected a transfer");
    };
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
}

async fn ended(core: &Core, id: TransferId) -> TransferSummary {
    let end = core.engine.wait_for(id, |s| s.state.is_finished());
    tokio::time::timeout(std::time::Duration::from_secs(30), end)
        .await
        .expect("the task ends")
        .unwrap()
}

async fn compressed(
    core: &Core,
    sources: &[Uri],
    dest: &Uri,
    name: &str,
    kind: ArchiveKind,
    password: Option<Password>,
) -> Result<Uri, String> {
    let id = core
        .compress(sources, dest, name, kind, password)
        .await
        .map_err(|e| e.kind.to_string())?;
    let s = ended(core, id).await;
    let item = core.engine.items(id).unwrap().remove(0);
    match s.state {
        TransferState::Completed => Ok(item.plan.dst),
        _ => Err(split_error(&item.error.unwrap_or_default()).0),
    }
}

#[tokio::test]
async fn compress_local_then_extract_round_trip() {
    let h = home().await;
    write(&h.root.join("Documents/src/a.txt"), b"alpha");
    write(&h.root.join("Documents/src/sub/b.txt"), b"beta");
    let sources = [uri("lautta://user-documents/src")];
    let dest = uri("lautta://user-downloads/");
    let m = h.core.measure(&sources).await.unwrap();
    assert_eq!((m.files, m.dirs, m.bytes), (2, 2, 9));

    let zip = compressed(&h.core, &sources, &dest, "bundle", ArchiveKind::Zip, None)
        .await
        .unwrap();
    assert_eq!(zip, uri("lautta://user-downloads/bundle.zip"));
    assert!(h.root.join("Downloads/bundle.zip").is_file());
    let again = compressed(&h.core, &sources, &dest, "bundle", ArchiveKind::Zip, None)
        .await
        .unwrap();
    assert_eq!(
        again,
        uri("lautta://user-downloads/bundle 2.zip"),
        "taken names are numbered"
    );
    let parts: Vec<_> = std::fs::read_dir(h.root.join("Downloads"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    assert!(parts.is_empty(), "no partial files stay");

    let started = h.core.extract(&zip, None).await.unwrap();
    finish(&h, started).await;
    assert_eq!(
        std::fs::read(h.root.join("Downloads/src/a.txt")).unwrap(),
        b"alpha",
        "one top folder comes out as is, next to the archive"
    );
    assert_eq!(
        std::fs::read(h.root.join("Downloads/src/sub/b.txt")).unwrap(),
        b"beta"
    );
}

#[tokio::test]
async fn compress_tar_gz_and_errors() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"data");
    let dest = uri("lautta://user-downloads/");
    let src = [uri("lautta://user-documents/f.txt")];
    let out = compressed(&h.core, &src, &dest, "pack", ArchiveKind::TarGz, None)
        .await
        .unwrap();
    assert_eq!(out.to_string(), "lautta://user-downloads/pack.tar.gz");

    let bad = compressed(&h.core, &src, &dest, "a/b", ArchiveKind::Zip, None)
        .await
        .unwrap_err();
    assert_eq!(bad, "InvalidName");
    let none = compressed(&h.core, &[], &dest, "x", ArchiveKind::Zip, None).await;
    assert_eq!(none.unwrap_err(), "InvalidArgument");
}

fn register_remote(h: &Home) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let provider = LocalProvider::new(dir.path().to_path_buf());
    let location = Location::remote(
        "nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        Some("sftp://nas.home".into()),
    );
    h.core.locations.register(location, Arc::new(provider));
    dir
}

#[tokio::test]
async fn a_delete_summary_counts_only_what_is_lost_and_names_its_one_place() {
    let h = home().await;
    let _remote = register_remote(&h);
    let summary_of = |uris: &[&str], for_good: bool| {
        let items: Vec<Uri> = uris.iter().map(|u| uri(u)).collect();
        let s = h.core.delete_summary(&items, for_good);
        (s.lost, s.name, s.place, s.trashed)
    };
    let summary = |uris: &[&str]| summary_of(uris, false);
    let named = |n: usize, name: &str, place: &str, t: usize| (n, name.to_owned(), place.to_owned(), t);
    assert_eq!(
        summary(&[
            "lautta://user-documents/a.txt",
            "lautta://nas/b.txt",
            "lautta://nas/c.txt"
        ]),
        named(2, "", "NAS", 1),
        "the phone file goes to Trash"
    );
    assert_eq!(
        summary(&["lautta://user-documents/a.txt", "lautta://nas/d/b.txt"]),
        named(1, "b.txt", "NAS", 1),
        "the one lost item is named, not the first one"
    );
    assert_eq!(
        summary(&["lautta://nas/"]),
        named(1, "NAS", "NAS", 0),
        "a top folder goes by its place"
    );
    assert_eq!(summary(&["lautta://user-documents/a.txt"]), named(0, "", "", 1));
    assert_eq!(
        summary_of(&["lautta://user-documents/a.txt"], true),
        named(1, "a.txt", "Documents", 0),
        "deleted for good although there is a Trash"
    );
    assert_eq!(summary(&[]), named(0, "", "", 0));
    let mut settings = h.core.settings();
    settings.recently_deleted = false;
    h.core.apply_settings(settings);
    assert_eq!(
        summary(&["lautta://user-documents/a.txt", "lautta://nas/b.txt"]),
        named(2, "", "", 0),
        "with the Trash off both are lost, from two places"
    );
    assert_eq!(
        summary(&["lautta://user-documents/a.txt", "lautta://user-documents/x/b.txt"]),
        named(2, "", "Documents", 0)
    );
}

const COPYING: TransferState = TransferState::Waiting(WaitReason::Copying);

fn memory_nas(h: &Home) -> Arc<MemoryProvider> {
    let mem = Arc::new(MemoryProvider::new(Capabilities::with(&[cap::WRITE])));
    let kind = LocationKind::Server {
        provider: "sftp".into(),
    };
    h.core.locations.register(
        Location::remote("nas", kind, "NAS", None),
        Arc::<MemoryProvider>::clone(&mem),
    );
    mem
}

async fn deleting(h: &Home, name: &str) -> TransferId {
    let deleted = h.core.delete_for_good(&[uri(name)]).await.unwrap();
    deleted.transfer.unwrap()
}

fn state(h: &Home, id: TransferId) -> TransferState {
    h.core.engine.get(id).unwrap().state
}

#[tokio::test]
async fn deleting_what_is_being_compressed_waits_for_the_archive() {
    let h = home().await;
    write(&h.root.join("Documents/album/a.txt"), b"a");
    let mem = memory_nas(&h);
    h.core.engine.volume_present("nas", false);
    let sources = [uri("lautta://user-documents/album")];
    let compress = h
        .core
        .compress(&sources, &uri("lautta://nas/"), "out", ArchiveKind::Zip, None)
        .await
        .unwrap();
    let delete = deleting(&h, "lautta://user-documents/album/a.txt").await;
    assert_eq!(state(&h, delete), COPYING);
    h.core.engine.volume_present("nas", true);
    for id in [compress, delete] {
        assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    }
    assert!(mem.exists("out.zip"));
    assert!(!h.root.join("Documents/album/a.txt").exists());
}

#[tokio::test]
async fn a_kept_file_is_asked_about_unless_an_archive_is_still_being_made_of_it() {
    let h = home().await;
    write(&h.root.join("Documents/album/a.txt"), b"a");
    let mem = memory_nas(&h);
    let (sources, nas) = ([uri("lautta://user-documents/album")], uri("lautta://nas/"));
    let compress = || h.core.compress(&sources, &nas, "out", ArchiveKind::Zip, None);
    h.core.engine.volume_present("nas", false);
    let canceled = compress().await.unwrap();
    let delete = deleting(&h, "lautta://user-documents/album/a.txt").await;
    h.core.engine.cancel(canceled).unwrap();
    assert_eq!(ended(&h.core, delete).await.state, TransferState::Failed);
    let kept = [uri("lautta://user-documents/album/a.txt")];
    assert_eq!(h.core.engine.kept_files(delete), kept);

    let again = compress().await.unwrap();
    assert!(h.core.engine.kept_files(delete).is_empty());
    h.core.engine.retry_failed(delete).unwrap();
    assert_eq!(state(&h, delete), COPYING);
    h.core.engine.volume_present("nas", true);
    for id in [again, delete] {
        assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    }
    assert!(mem.exists("out.zip") && !h.root.join("Documents/album/a.txt").exists());
}

#[tokio::test]
async fn deleting_an_archive_waits_until_it_is_extracted() {
    let h = home().await;
    write(&h.root.join("Documents/one.txt"), b"one");
    let local = [uri("lautta://user-documents/one.txt")];
    let documents = uri("lautta://user-documents/");
    compressed(&h.core, &local, &documents, "z", ArchiveKind::Zip, None)
        .await
        .unwrap();
    let mem = memory_nas(&h);
    mem.add_file(
        "in/z.zip",
        &std::fs::read(h.root.join("Documents/z.zip")).unwrap(),
        1,
    );
    h.core.engine.volume_present("nas", false);
    let extract = match h.core.extract(&uri("lautta://nas/in/z.zip"), None).await.unwrap() {
        Started::Transfer(id) => id,
        other => panic!("{other:?}"),
    };
    let delete = deleting(&h, "lautta://nas/in/z.zip").await;
    h.core.engine.volume_present("nas", true);
    assert_eq!(state(&h, delete), COPYING);
    for id in [extract, delete] {
        assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    }
    assert!(mem.exists("in/one.txt") && !mem.exists("in/z.zip"));
}

#[tokio::test]
async fn deleting_an_archive_waits_for_a_copy_out_of_it_that_is_still_being_prepared() {
    let h = home().await;
    write(&h.root.join("Documents/one.txt"), b"one");
    let local = [uri("lautta://user-documents/one.txt")];
    let documents = uri("lautta://user-documents/");
    let zip = compressed(&h.core, &local, &documents, "z", ArchiveKind::Zip, None)
        .await
        .unwrap();
    let (location, _hold) = h.core.open_archive(&zip, None).await.unwrap();
    let inside = Uri::root(location).join(b"one.txt").unwrap();
    let reading = h.core.engine.reading(OperationKind::Copy, &[inside]);
    let delete = deleting(&h, "lautta://user-documents/z.zip").await;
    assert_eq!(state(&h, delete), COPYING);
    reading.hand_over();
    assert_eq!(ended(&h.core, delete).await.state, TransferState::Completed);
}

#[tokio::test]
async fn deleting_waits_while_the_summary_of_a_big_copy_is_open() {
    for goes_on in [true, false] {
        let h = home().await;
        h.core.apply_settings(Settings {
            large_op_items: 1,
            ..h.core.settings()
        });
        let mem = memory_nas(&h);
        mem.add_file("p/1", b"1", 1);
        let copy = h.core.copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://nas/p")],
            uri("lautta://user-documents/"),
        );
        let Started::NeedsSummary(plan) = copy.await.unwrap() else {
            panic!("a summary comes first");
        };
        let delete = deleting(&h, "lautta://nas/p/1").await;
        assert_eq!(state(&h, delete), COPYING);
        if goes_on {
            let id = h.core.start_plan(*plan).await.unwrap();
            assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
            assert_eq!(ended(&h.core, delete).await.state, TransferState::Completed);
            assert!(h.root.join("Documents/p/1").exists());
        } else {
            drop(plan);
            assert_eq!(ended(&h.core, delete).await.state, TransferState::Failed);
        }
        assert_eq!(mem.exists("p/1"), !goes_on);
    }
}

#[tokio::test]
async fn deleting_what_a_copy_still_counts_waits_for_that_copy() {
    for copy_fails in [false, true] {
        let h = home().await;
        let mem = memory_nas(&h);
        mem.add_file("p/1", b"1", 1);
        let hold = mem.hold_next("list", "p");
        let core = Arc::clone(&h.core);
        let copy = tokio::spawn(async move {
            let to = uri("lautta://user-documents/");
            core.copy_or_move(OperationKind::Copy, vec![uri("lautta://nas/p")], to)
                .await
        });
        hold.reached.await.unwrap();
        let delete = deleting(&h, "lautta://nas/p/1").await;
        assert_eq!(state(&h, delete), COPYING);
        if copy_fails {
            copy.abort();
            assert!(copy.await.unwrap_err().is_cancelled());
        } else {
            hold.release.send(()).unwrap();
            finish(&h, copy.await.unwrap().unwrap()).await;
        }
        let end = ended(&h.core, delete).await.state;
        if copy_fails {
            assert_eq!((end, mem.exists("p/1")), (TransferState::Failed, true));
        } else {
            assert_eq!((end, mem.exists("p/1")), (TransferState::Completed, false));
            assert_eq!(std::fs::read(h.root.join("Documents/p/1")).unwrap(), b"1");
        }
    }
}

#[tokio::test]
async fn compress_to_a_remote_destination_goes_through_a_pipe() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = register_remote(&h);
    let target = compressed(
        &h.core,
        &[uri("lautta://user-documents/f.txt")],
        &uri("lautta://nas/"),
        "out",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    assert_eq!(target, uri("lautta://nas/out.zip"));
    let bytes = std::fs::read(mem.path().join("out.zip")).unwrap();
    assert_eq!(&bytes[..2], b"PK");
}

#[tokio::test]
async fn failed_remote_compress_removes_the_partial_file() {
    let h = home().await;
    let mem = register_remote(&h);
    let res = compressed(
        &h.core,
        &[uri("lautta://user-documents/missing.txt")],
        &uri("lautta://nas/"),
        "out",
        ArchiveKind::Zip,
        None,
    )
    .await;
    assert_eq!(res.unwrap_err(), "NotFound");
    assert!(!mem.path().join("out.zip").exists());
    assert_eq!(std::fs::read_dir(mem.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn read_only_destinations_are_refused() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"x");
    let mem = MemoryProvider::new(Capabilities::with(&[cap::READ_ONLY]));
    h.core.locations.register(
        Location::remote(
            "ro",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "RO",
            None,
        ),
        Arc::new(mem),
    );
    let err = compressed(
        &h.core,
        &[uri("lautta://user-documents/f.txt")],
        &uri("lautta://ro/"),
        "x",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "ReadOnlyFilesystem");
}

#[tokio::test]
async fn summary_conflicts_and_start_with_options() {
    let h = home().await;
    write(&h.root.join("Documents/dup.txt"), b"new");
    write(&h.root.join("Downloads/dup.txt"), b"old");
    write(&h.root.join("Documents/other.txt"), b"o");
    let sources = vec![
        uri("lautta://user-documents/dup.txt"),
        uri("lautta://user-documents/other.txt"),
    ];
    let dest = uri("lautta://user-downloads/");
    let mut plan = h
        .core
        .plan(OperationKind::Copy, sources, dest.clone())
        .await
        .unwrap();
    let summary = h.core.plan_summary(&plan).await;
    assert_eq!(
        (summary.kind.as_str(), summary.files, summary.conflicts),
        ("copy", 2, 1)
    );
    assert_eq!(summary.destination, dest.to_string());
    assert_eq!(summary.destination_name, "Downloads");
    assert!(summary.free_bytes.is_some() && summary.fits);
    let small = plan.totals.bytes;
    plan.totals.bytes = 1 << 60;
    assert!(!h.core.plan_summary(&plan).await.fits, "more than the disk holds");
    plan.kind = OperationKind::Move;
    assert!(
        h.core.plan_summary(&plan).await.fits,
        "a move within the phone takes no space"
    );
    plan.kind = OperationKind::Copy;
    plan.totals.bytes = small;
    assert!(!summary.options.verify_checksums);
    assert!(summary.options.preserve_mtime);

    let list = h.core.unresolved_conflicts(&plan);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "dup.txt");
    assert_ne!(list[0].default_choice, ConflictChoice::Replace);
    assert_eq!(list[0].folder, "Downloads");

    let bad = h
        .core
        .resolve_plan_conflict(&mut plan, list[0].index, ConflictChoice::Merge, false)
        .await;
    assert_eq!(
        bad.unwrap_err().kind,
        ErrorKind::InvalidArgument,
        "merge is for folders"
    );
    let n = h
        .core
        .resolve_plan_conflict(&mut plan, list[0].index, ConflictChoice::KeepBoth, false)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert!(h.core.unresolved_conflicts(&plan).is_empty());

    let options = StartOptions {
        verify_checksums: true,
        ..summary.options
    };
    let before = h.core.settings();
    let id = h.core.start_plan_with(plan, options).await.unwrap();
    assert_eq!(h.core.settings(), before, "settings are put back");
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Completed);
    assert!(
        s.options.verify_checksums,
        "the sheet's option reached the transfer"
    );
    assert_eq!(std::fs::read(h.root.join("Downloads/dup 2.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(h.root.join("Downloads/dup.txt")).unwrap(), b"old");
}

fn restricted_server(h: &Home) -> Arc<MemoryProvider> {
    let mem = Arc::new(MemoryProvider::new(Capabilities::with(&[
        cap::WRITE,
        cap::RESTRICTED_NAMES,
    ])));
    h.core.locations.register(
        Location::remote(
            "share",
            LocationKind::Server {
                provider: "smb".into(),
            },
            "Share",
            None,
        ),
        Arc::<MemoryProvider>::clone(&mem),
    );
    mem
}

#[tokio::test]
async fn names_a_server_cannot_hold_change_only_when_the_sheet_says_so() {
    let h = home().await;
    write(&h.root.join("Documents/set/a*b.txt"), b"x");
    let share = restricted_server(&h);
    for (suggested, folder) in [(true, "yes"), (false, "no")] {
        share.add_dir(folder);
        let plan = h
            .core
            .plan(
                OperationKind::Copy,
                vec![uri("lautta://user-documents/set")],
                uri(&format!("lautta://share/{folder}")),
            )
            .await
            .unwrap();
        let options = StartOptions {
            suggested_names: suggested,
            ..h.core.plan_summary(&plan).await.options
        };
        let id = h.core.start_plan_with(plan, options).await.unwrap();
        let s = h
            .core
            .engine
            .wait_for(id, |s| s.state.is_finished())
            .await
            .unwrap();
        assert_eq!(s.state, TransferState::Completed, "{folder}");
    }
    assert!(share.exists("yes/set/a_b.txt"), "{:?}", share.paths());
    assert!(share.exists("no/set/a*b.txt"), "{:?}", share.paths());
}

#[tokio::test]
async fn file_modes_are_offered_only_where_both_places_keep_them() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"x");
    let _share = restricted_server(&h);
    let summary = |dest: &'static str| {
        let core = &h.core;
        async move {
            let plan = core
                .plan(
                    OperationKind::Copy,
                    vec![uri("lautta://user-documents/f.txt")],
                    uri(dest),
                )
                .await
                .unwrap();
            core.plan_summary(&plan).await.permissions_supported
        }
    };
    assert!(summary("lautta://user-downloads/").await);
    assert!(!summary("lautta://share/").await);
}

#[tokio::test]
async fn summary_shows_origin_and_destination_as_tiles() {
    let h = home().await;
    write(&h.root.join("Documents/pics/pic.jpg"), b"new");
    write(&h.root.join("Documents/pics/deep/more.txt"), b"m");
    write(&h.root.join("Documents/notes.txt"), b"n");
    write(&h.root.join("Downloads/in/pic.jpg"), b"old");
    write(&h.root.join("Downloads/in/deep/x.txt"), b"x");

    let one = h
        .core
        .plan(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/pics/pic.jpg")],
            uri("lautta://user-downloads/in"),
        )
        .await
        .unwrap();
    let summary = h.core.plan_summary(&one).await;
    assert_eq!(
        (
            summary.destination_name.as_str(),
            summary.destination_folder.as_str()
        ),
        ("in", "Downloads")
    );
    let origin = summary.origin.expect("a copy has an origin");
    assert_eq!(
        (
            origin.name.as_str(),
            origin.folder.as_str(),
            origin.more,
            origin.is_dir
        ),
        ("pic.jpg", "pics", 0, false)
    );
    assert_eq!(origin.uri, "lautta://user-documents/pics/pic.jpg");
    assert_eq!(origin.look.category, "image");
    assert!(origin.look.thumbnail_source.starts_with("file://"));
    assert!(origin.look.thumbnail_source.contains("/Documents/pics/pic.jpg#"));

    let list = h.core.unresolved_conflicts(&one);
    assert_eq!(list.len(), 1);
    assert!(list[0]
        .source_look
        .thumbnail_source
        .contains("/Documents/pics/pic.jpg#"));
    assert!(list[0]
        .destination_look
        .thumbnail_source
        .contains("/Downloads/in/pic.jpg#"));

    let many = h
        .core
        .plan(
            OperationKind::Copy,
            vec![
                uri("lautta://user-documents/pics"),
                uri("lautta://user-documents/notes.txt"),
            ],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let summary = h.core.plan_summary(&many).await;
    assert_eq!(
        (
            summary.destination_name.as_str(),
            summary.destination_folder.as_str()
        ),
        ("Downloads", "")
    );
    let origin = summary.origin.expect("a copy has an origin");
    assert_eq!(
        (
            origin.name.as_str(),
            origin.folder.as_str(),
            origin.more,
            origin.is_dir
        ),
        ("pics", "Documents", 1, true),
        "items inside a copied folder are not counted as more"
    );
    assert_eq!(
        origin.look,
        lautta_core::app_home::RecentLook::default(),
        "a folder shows its glyph"
    );

    std::fs::create_dir_all(h.root.join("Downloads/pics/deep")).unwrap();
    let dirs = h
        .core
        .plan(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/pics")],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let list = h.core.unresolved_conflicts(&dirs);
    assert!(list[0].conflict.dst_is_dir);
    assert_eq!(list[0].source_look, lautta_core::app_home::RecentLook::default());
    assert_eq!(
        list[0].destination_look,
        lautta_core::app_home::RecentLook::default()
    );
}

#[tokio::test]
async fn the_keep_both_name_a_conflict_offers_is_the_name_keep_both_gives_when_it_is_free() {
    let h = home().await;
    write(&h.root.join("Documents/backup.tar.gz"), b"1");
    write(&h.root.join("Downloads/backup.tar.gz"), b"2");
    write(&h.root.join("Documents/Holiday.2024/a.jpg"), b"1");
    std::fs::create_dir_all(h.root.join("Downloads/Holiday.2024")).unwrap();
    let mut plan = h
        .core
        .plan(
            OperationKind::Copy,
            vec![
                uri("lautta://user-documents/backup.tar.gz"),
                uri("lautta://user-documents/Holiday.2024"),
            ],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap();
    let list = h.core.unresolved_conflicts(&plan);
    let offered: Vec<_> = list.iter().map(|e| e.keep_both_name.as_str()).collect();
    assert_eq!(offered, ["backup 2.tar.gz", "Holiday.2024 2"]);
    for entry in &list {
        h.core
            .resolve_plan_conflict(&mut plan, entry.index, ConflictChoice::KeepBoth, false)
            .await
            .unwrap();
        let got = plan.items[entry.index].dst.name().unwrap();
        assert_eq!(got, entry.keep_both_name.as_bytes());
    }
}

#[tokio::test]
async fn recently_deleted_entries_restore_and_empty() {
    let h = home().await;
    write(&h.root.join("Documents/Uni/old.txt"), b"1");
    write(&h.root.join("Documents/Uni/new.txt"), b"22");
    h.core
        .delete(&[uri("lautta://user-documents/Uni/old.txt")])
        .await
        .unwrap();
    h.core
        .delete(&[uri("lautta://user-documents/Uni/new.txt")])
        .await
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_i64();
    let entries = h.core.trash_entries(now).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].folder_name, "Documents › Uni");
    assert_eq!(entries[0].days_left, 30);
    assert_eq!(entries[0].folder_uri, "lautta://user-documents/Uni");
    let old = entries.iter().find(|e| e.name == "old.txt").unwrap();
    assert_eq!(old.size, Some(1));
    let far = h.core.trash_entries(now + 31 * 86_400).unwrap();
    assert!(far.iter().all(|e| e.days_left == 0));

    h.core.restore(old.id).await.unwrap();
    assert!(h.root.join("Documents/Uni/old.txt").is_file());
    assert_eq!(h.core.trash_entries(now).unwrap().len(), 1);
    assert_eq!(h.core.empty_trash().unwrap(), 1);
    assert!(h.core.trash_entries(now).unwrap().is_empty());
    assert_eq!(h.core.trash.total_size().unwrap(), 0);
}

#[tokio::test]
async fn restoring_onto_a_taken_name_brings_the_item_back_beside_it() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"old");
    h.core
        .delete(&[uri("lautta://user-documents/a.txt")])
        .await
        .unwrap();
    write(&h.root.join("Documents/a.txt"), b"new");
    let id = h.core.trash.list().unwrap()[0].id;
    let back = h.core.restore(id).await.unwrap().uri;
    assert_eq!(back, uri("lautta://user-documents/a%202.txt"));
    assert_eq!(std::fs::read(h.root.join("Documents/a 2.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(h.root.join("Documents/a.txt")).unwrap(), b"new");
}

#[tokio::test]
async fn the_trash_at_start_loses_the_expired_and_the_half_made_copies() {
    let h = home().await;
    write(&h.root.join("Documents/old.txt"), b"1");
    write(&h.root.join("Documents/new.txt"), b"22");
    h.core
        .delete(&[uri("lautta://user-documents/old.txt")])
        .await
        .unwrap();
    let now = lautta_core::trash::now_secs();
    h.core
        .delete(&[uri("lautta://user-documents/new.txt")])
        .await
        .unwrap();
    let partial = h.core.trash.dir().join(".lautta-partial-1");
    write(&partial.join("x"), b"half");
    let mut settings = h.core.settings();
    settings.recently_deleted_retention_days = 40;
    h.core.apply_settings(settings);
    assert_eq!(h.core.tidy_trash(now + 31 * 86_400).unwrap(), 0);
    assert!(!partial.exists(), "the half-made copy goes");
    assert_eq!(h.core.trash.list().unwrap().len(), 2);
    assert_eq!(h.core.tidy_trash(now + 41 * 86_400).unwrap(), 2);
    assert!(h.core.trash.list().unwrap().is_empty());
}

fn trash_in_background_from(h: &Home, items: u64) {
    let mut settings = h.core.settings();
    settings.large_op_items = items;
    h.core.apply_settings(settings);
}

#[tokio::test]
async fn a_large_move_to_trash_runs_as_one_transfer_that_trashes_each_item_once() {
    let h = home().await;
    trash_in_background_from(&h, 3);
    write(&h.root.join("Documents/big/a.txt"), b"1");
    write(&h.root.join("Documents/big/b.txt"), b"22");
    write(&h.root.join("Documents/big/sub/c.txt"), b"333");
    let items = ["a.txt", "b.txt", "sub"].map(|n| uri(&format!("lautta://user-documents/big/{n}")));
    let id = h
        .core
        .delete(&items)
        .await
        .unwrap()
        .transfer
        .expect("a transfer shown in Activity");
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    assert_eq!(s.items_total, 3, "only the chosen items, not what is inside sub");
    let mut names: Vec<String> = h
        .core
        .trash
        .list()
        .unwrap()
        .iter()
        .map(|i| i.original_uri.to_string())
        .collect();
    names.sort();
    assert_eq!(names, items.iter().map(Uri::to_string).collect::<Vec<_>>());
    assert_eq!(
        std::fs::read_dir(h.root.join("Documents/big")).unwrap().count(),
        0
    );
}

#[tokio::test]
async fn a_move_to_trash_below_the_large_size_is_done_before_delete_returns() {
    let h = home().await;
    trash_in_background_from(&h, 3);
    write(&h.root.join("Documents/a.txt"), b"1");
    write(&h.root.join("Documents/b.txt"), b"2");
    let items = ["a.txt", "b.txt"].map(|n| uri(&format!("lautta://user-documents/{n}")));
    assert_eq!(h.core.delete(&items).await.unwrap().transfer, None);
    assert_eq!(h.core.trash.list().unwrap().len(), 2);
}

#[tokio::test]
async fn a_large_move_to_trash_of_a_vanished_item_fails_and_names_it() {
    let h = home().await;
    trash_in_background_from(&h, 1);
    let gone = uri("lautta://user-documents/gone.txt");
    let e = h
        .core
        .delete(std::slice::from_ref(&gone))
        .await
        .unwrap()
        .error
        .unwrap();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert_eq!(e.subject, Some(gone));
}

async fn trashed(h: &Home, names: &[&str]) -> std::collections::HashMap<String, TrashEntry> {
    let uris: Vec<Uri> = names
        .iter()
        .map(|n| uri(&format!("lautta://user-documents/{n}")))
        .collect();
    h.core.delete(&uris).await.unwrap();
    h.core
        .trash_entries(lautta_core::trash::now_secs())
        .unwrap()
        .into_iter()
        .map(|e| (e.name.clone(), e))
        .collect()
}

fn stored_url(h: &Home, row: &TrashEntry) -> String {
    let item = h
        .core
        .trash
        .list()
        .unwrap()
        .into_iter()
        .find(|i| i.id == row.id)
        .unwrap();
    lautta_core::app_directory::file_url(&item.stored_path())
}

#[tokio::test]
async fn trashed_images_and_videos_carry_what_the_thumbnailer_needs() {
    let h = home().await;
    write(&h.root.join("Documents/photo.JPG"), b"jpeg");
    write(&h.root.join("Documents/clip.mp4"), b"video");
    write(&h.root.join("Documents/notes.txt"), b"text");
    write(&h.root.join("Documents/no extension"), b"jpeg");
    write(&h.root.join("Documents/album.png/inner.txt"), b"x");
    std::os::unix::fs::symlink("photo.JPG", h.root.join("Documents/link.png")).unwrap();
    let rows = trashed(
        &h,
        &[
            "photo.JPG",
            "clip.mp4",
            "notes.txt",
            "no extension",
            "album.png",
            "link.png",
        ],
    )
    .await;
    assert_eq!(rows.len(), 6);

    let photo = &rows["photo.JPG"];
    assert_eq!(photo.mime_type, "image/jpeg");
    assert_eq!(photo.thumbnail_source, stored_url(&h, photo));
    assert!(photo.thumbnail_source.starts_with("file://"));
    let clip = &rows["clip.mp4"];
    assert_eq!(clip.mime_type, "video/mp4");
    assert_eq!(clip.thumbnail_source, stored_url(&h, clip));
    assert_eq!(rows["notes.txt"].mime_type, "text/plain");
    assert_eq!(rows["notes.txt"].thumbnail_source, "");
    assert_eq!(rows["no extension"].mime_type, "");
    assert_eq!(rows["no extension"].thumbnail_source, "");
    assert_eq!(rows["album.png"].mime_type, "", "a folder has no file type");
    assert_eq!(rows["album.png"].thumbnail_source, "");
    assert_eq!(rows["link.png"].thumbnail_source, "");
}

fn pdf() -> Vec<u8> {
    use lautta_pdf::sample::{build, page};
    build(&[page(100, 200, "1 0 0 rg 0 0 50 50 re f")])
}

#[tokio::test]
async fn trashed_pdfs_carry_what_the_thumbnailer_needs() {
    let h = home().await;
    write(&h.root.join("Documents/doc.PDF"), &pdf());
    write(&h.root.join("Documents/dir.pdf/inner.txt"), b"x");
    write(&h.root.join("Documents/huge.pdf"), b"");
    std::fs::File::options()
        .write(true)
        .open(h.root.join("Documents/huge.pdf"))
        .unwrap()
        .set_len(lautta_pdf::MAX_PDF_BYTES + 1)
        .unwrap();
    std::os::unix::fs::symlink("doc.PDF", h.root.join("Documents/link.pdf")).unwrap();
    let rows = trashed(&h, &["doc.PDF", "dir.pdf", "huge.pdf", "link.pdf"]).await;
    assert_eq!(rows.len(), 4);

    let doc = &rows["doc.PDF"];
    assert_eq!(
        doc.mime_type, "application/pdf",
        "the type comes from the original name: the thumbnailer draws PDFs by it"
    );
    assert_eq!(
        doc.thumbnail_source,
        stored_url(&h, doc),
        "the system thumbnailer draws the stored copy"
    );
    assert_eq!(rows["dir.pdf"].thumbnail_source, "", "a folder");
    let huge = &rows["huge.pdf"];
    assert_eq!(
        huge.thumbnail_source,
        stored_url(&h, huge),
        "no size limit: the app reads none of it"
    );
    assert_eq!(
        rows["link.pdf"].thumbnail_source, "",
        "a link would show its target"
    );
}

#[tokio::test]
async fn trashed_pdfs_follow_the_local_thumbnail_switch() {
    let h = home().await;
    write(&h.root.join("Documents/doc.pdf"), &pdf());
    let rows = trashed(&h, &["doc.pdf"]).await;
    assert!(!rows["doc.pdf"].thumbnail_source.is_empty());
    let source = |h: &Home| {
        h.core.trash_entries(lautta_core::trash::now_secs()).unwrap()[0]
            .thumbnail_source
            .clone()
    };

    let mut settings = h.core.settings();
    settings.thumbnails_remote = false;
    h.core.apply_settings(settings.clone());
    assert!(!source(&h).is_empty(), "the servers' switch is for servers");
    settings.thumbnails_local = false;
    h.core.apply_settings(settings);
    assert_eq!(source(&h), "", "thumbnails off");

    let mut settings = h.core.settings();
    settings.thumbnails_local = true;
    h.core.apply_settings(settings);
    let item = h.core.trash.list().unwrap().remove(0);
    std::fs::remove_file(item.stored_path()).unwrap();
    assert_eq!(source(&h), "");
}

#[tokio::test]
async fn the_thumbnails_setting_decides_whether_trashed_media_show_them() {
    let h = home().await;
    write(&h.root.join("Documents/photo.png"), b"png");
    let rows = trashed(&h, &["photo.png"]).await;
    assert!(!rows["photo.png"].thumbnail_source.is_empty());

    let mut settings = h.core.settings();
    settings.thumbnails_local = false;
    h.core.apply_settings(settings);
    let off = h.core.trash_entries(lautta_core::trash::now_secs()).unwrap();
    assert_eq!(off[0].thumbnail_source, "", "thumbnails switched off");
    assert_eq!(off[0].mime_type, "image/png", "the type does not depend on it");

    let mut settings = h.core.settings();
    settings.thumbnails_local = true;
    h.core.apply_settings(settings);
    let item = h.core.trash.list().unwrap().remove(0);
    std::fs::remove_file(item.stored_path()).unwrap();
    let gone = h.core.trash_entries(lautta_core::trash::now_secs()).unwrap();
    assert_eq!(gone[0].thumbnail_source, "");
}

#[tokio::test]
async fn shared_files_are_probed() {
    let h = home().await;
    write(&h.root.join("Downloads/shared.jpg"), b"123456");
    let outside = tempfile::tempdir().unwrap();
    write(&outside.path().join("elsewhere.bin"), b"zz");
    let probed = h.core.probe_shared(&[
        h.root.join("Downloads/shared.jpg"),
        outside.path().join("elsewhere.bin"),
        h.root.join("Downloads/nope.jpg"),
    ]);
    assert!(probed[0].readable);
    assert_eq!((probed[0].size, probed[0].name.as_str()), (6, "shared.jpg"));
    assert_eq!(probed[0].uri, "lautta://user-downloads/shared.jpg");
    assert!(
        !probed[1].readable,
        "files outside every location cannot be received"
    );
    assert!(!probed[2].readable);
    let folder = h.core.probe_shared(&[h.root.join("Downloads")]);
    assert!(!folder[0].readable, "a folder is not a file to receive");
}

#[tokio::test]
async fn share_starts_in_downloads_then_where_it_last_saved() {
    let h = home().await;
    let first = h.core.share_places();
    assert_eq!(first.start, "lautta://user-downloads/");
    assert!(first.recent.is_empty());

    let _remote = register_remote(&h);
    std::fs::create_dir_all(h.root.join("Documents/Uni/Thesis")).unwrap();
    let saved_to = |folders: &[&str]| {
        let mut settings = h.core.settings();
        settings.share_folders = folders.iter().map(|f| (*f).to_owned()).collect();
        h.core.apply_settings(settings);
        let places = h.core.share_places();
        let shown: Vec<(String, String, String, bool)> = places
            .recent
            .into_iter()
            .map(|f| (f.uri, f.name, f.place, f.remote))
            .collect();
        (places.start, shown)
    };
    let row = |uri: &str, name: &str, place: &str, remote: bool| {
        (uri.to_owned(), name.to_owned(), place.to_owned(), remote)
    };

    let (start, shown) = saved_to(&[
        "lautta://user-documents/Uni/Thesis",
        "lautta://user-documents/Gone",
        "lautta://nas/photos/2026",
    ]);
    assert_eq!(start, "lautta://user-documents/Uni/Thesis");
    assert_eq!(
        shown,
        [
            row(
                "lautta://user-documents/Uni/Thesis",
                "Thesis",
                "Documents \u{203a} Uni",
                false
            ),
            row("lautta://nas/photos/2026", "2026", "NAS \u{203a} /photos", true),
        ],
        "a deleted folder is left out, a server folder is taken on trust"
    );

    let (start, shown) = saved_to(&["lautta://removed/x", "junk", "lautta://user-documents/"]);
    assert_eq!(start, "lautta://user-documents/");
    assert_eq!(shown, [row("lautta://user-documents/", "Documents", "", false)]);

    write(&h.root.join("Documents/Uni/notes.txt"), b"x");
    let (start, shown) = saved_to(&[
        "lautta://user-documents/Gone",
        "lautta://user-documents/Uni/notes.txt",
    ]);
    assert_eq!(start, "lautta://user-downloads/");
    assert!(shown.is_empty(), "only folders that are still there");
}

#[tokio::test]
async fn empty_archives_are_refused_and_display_paths() {
    let h = home().await;
    assert_eq!(
        h.core.display_path(&uri("lautta://user-documents/Uni/x")),
        "Documents › Uni › x"
    );
    assert_eq!(
        h.core.display_folder(&uri("lautta://user-documents/Uni/x")),
        "Documents › Uni"
    );
    assert_eq!(h.core.display_path(&uri("lautta://nope/a")), "nope › a");
    write(&h.root.join("Documents/not-an-archive.zip"), b"junk");
    let err = h
        .core
        .extract(&uri("lautta://user-documents/not-an-archive.zip"), None)
        .await;
    err.unwrap_err();
}

#[tokio::test]
async fn extract_runs_as_extract_titled_by_its_archive() {
    let h = home().await;
    write(&h.root.join("Documents/src/a.txt"), b"alpha");
    write(&h.root.join("Documents/src/b.txt"), b"beta");
    let zip = compressed(
        &h.core,
        &[uri("lautta://user-documents/src")],
        &uri("lautta://user-downloads/"),
        "bundle",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let done = |id| {
        let core = Arc::clone(&h.core);
        async move { core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap() }
    };

    let Started::Transfer(id) = h.core.extract(&zip, None).await.unwrap() else {
        panic!("a small extract starts at once");
    };
    let s = done(id).await;
    assert_eq!(
        (s.state, s.kind, s.title.as_str()),
        (TransferState::Completed, OperationKind::Extract, "bundle.zip")
    );

    std::fs::create_dir(h.root.join("Documents/copied")).unwrap();
    let Started::Transfer(id) = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri("lautta://user-documents/src")],
            uri("lautta://user-documents/copied"),
        )
        .await
        .unwrap()
    else {
        panic!("a small copy starts at once");
    };
    assert_eq!(done(id).await.title, "src", "a copy is titled by its first item");

    h.core.apply_settings(Settings {
        large_op_items: 1,
        ..Settings::default()
    });
    let Started::NeedsSummary(plan) = h.core.extract(&zip, None).await.unwrap() else {
        panic!("a large extract needs the summary");
    };
    assert_eq!(plan.kind, OperationKind::Extract);
    let summary = h.core.plan_summary(&plan).await;
    assert_eq!(summary.kind, "extract");
    let origin = summary.origin.expect("an extract has its archive as origin");
    assert_eq!(
        (
            origin.name.as_str(),
            origin.folder.as_str(),
            origin.more,
            origin.is_dir
        ),
        ("bundle.zip", "Downloads", 0, false)
    );
    assert_eq!(origin.uri, zip.to_string());
    assert_eq!(origin.look.category, "archive");
    assert_eq!(
        h.core.plan_summary(&plan).await.conflicts,
        0,
        "a taken name is no question"
    );
    let s = done(h.core.start_plan(*plan).await.unwrap()).await;
    assert_eq!(
        (s.state, s.kind, s.title.as_str()),
        (TransferState::Completed, OperationKind::Extract, "bundle.zip")
    );
    assert_eq!(
        std::fs::read(h.root.join("Downloads/src 2/b.txt")).unwrap(),
        b"beta"
    );
}

#[tokio::test]
async fn extract_summary_left_unstarted_leaves_no_folder() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"alpha");
    write(&h.root.join("Documents/b.txt"), b"beta");
    let zip = compressed(
        &h.core,
        &[
            uri("lautta://user-documents/a.txt"),
            uri("lautta://user-documents/b.txt"),
        ],
        &uri("lautta://user-documents/"),
        "bundle",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    h.core.apply_settings(Settings {
        large_op_items: 1,
        ..Settings::default()
    });
    let summary = || {
        let (core, zip) = (Arc::clone(&h.core), zip.clone());
        async move {
            match core.extract(&zip, None).await.unwrap() {
                Started::NeedsSummary(plan) => *plan,
                Started::Transfer(_) | Started::Nothing => panic!("a large extract needs the summary"),
            }
        }
    };

    let new_folder = summary().await;
    assert_eq!(new_folder.destination, uri("lautta://user-documents/bundle"));
    assert!(
        !h.root.join("Documents/bundle").exists(),
        "no folder while the summary is open, none after Cancel"
    );
    assert!(
        h.core.plan_summary(&new_folder).await.free_bytes.is_some(),
        "free space of the folder the new one goes in"
    );

    let documents = uri("lautta://user-documents/");
    h.core.list(&documents, |_| {}).await.unwrap();
    let id = h.core.start_plan(new_folder).await.unwrap();
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    assert_eq!(
        std::fs::read(h.root.join("Documents/bundle/a.txt")).unwrap(),
        b"alpha"
    );
    let mut stale = false;
    h.core
        .list(&documents, |cached| {
            stale = !cached.iter().any(|e| e.name == b"bundle");
        })
        .await
        .unwrap();
    assert!(!stale, "cached listing of the parent shows the made folder");

    let numbered = summary().await;
    assert_eq!(numbered.destination, uri("lautta://user-documents/bundle 2"));
    assert!(!h.root.join("Documents/bundle 2").exists());
    assert_eq!(
        std::fs::read(h.root.join("Documents/bundle/b.txt")).unwrap(),
        b"beta",
        "the folder that was there stays as it was"
    );
}

#[tokio::test]
async fn extract_follows_the_macos_rule() {
    let h = home().await;
    write(&h.root.join("Documents/one.txt"), b"one");
    write(&h.root.join("Documents/two.txt"), b"two");
    let docs = uri("lautta://user-documents/");
    let pack = |sources: Vec<&'static str>, name: &'static str| {
        let (core, docs) = (Arc::clone(&h.core), docs.clone());
        async move {
            let sources: Vec<Uri> = sources.into_iter().map(uri).collect();
            compressed(&core, &sources, &docs, name, ArchiveKind::Zip, None)
                .await
                .unwrap()
        }
    };
    let file_zip = pack(vec!["lautta://user-documents/one.txt"], "file").await;
    let many_zip = pack(
        vec![
            "lautta://user-documents/one.txt",
            "lautta://user-documents/two.txt",
        ],
        "many",
    )
    .await;

    finish(&h, h.core.extract(&file_zip, None).await.unwrap()).await;
    assert_eq!(
        std::fs::read(h.root.join("Documents/one 2.txt")).unwrap(),
        b"one",
        "one top file comes out as is; taken name gets a number"
    );
    assert_eq!(std::fs::read(h.root.join("Documents/one.txt")).unwrap(), b"one");

    std::fs::create_dir(h.root.join("Documents/many")).unwrap();
    finish(&h, h.core.extract(&many_zip, None).await.unwrap()).await;
    assert_eq!(
        std::fs::read(h.root.join("Documents/many 2/two.txt")).unwrap(),
        b"two",
        "several top items go in a new folder named after the archive"
    );
    assert_eq!(
        std::fs::read_dir(h.root.join("Documents/many")).unwrap().count(),
        0,
        "nothing merges into a folder that was there"
    );
}

#[tokio::test]
async fn extract_leaves_out_what_a_mac_adds_to_a_zip() {
    let h = home().await;
    write(&h.root.join("Downloads/Photos/a.jpg"), b"jpeg");
    write(&h.root.join("Downloads/__MACOSX/Photos/._a.jpg"), b"junk");
    let docs = uri("lautta://user-documents/");
    let (photos, junk) = (
        uri("lautta://user-downloads/Photos"),
        uri("lautta://user-downloads/__MACOSX"),
    );
    let both = [photos, junk.clone()];
    let mac = compressed(&h.core, &both, &docs, "mac", ArchiveKind::Zip, None)
        .await
        .unwrap();
    finish(&h, h.core.extract(&mac, None).await.unwrap()).await;
    assert_eq!(
        std::fs::read(h.root.join("Documents/Photos/a.jpg")).unwrap(),
        b"jpeg"
    );
    assert!(!h.root.join("Documents/mac").exists());
    assert!(!h.root.join("Documents/__MACOSX").exists());

    let only = compressed(&h.core, &[junk], &docs, "only", ArchiveKind::Zip, None)
        .await
        .unwrap();
    finish(&h, h.core.extract(&only, None).await.unwrap()).await;
    assert!(
        h.root.join("Documents/__MACOSX/Photos/._a.jpg").is_file(),
        "a zip with nothing else still extracts"
    );
}

#[tokio::test]
async fn single_compressed_file_extracts_and_browses_as_its_one_file() {
    use std::io::Write;
    let h = home().await;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(b"line one\nline two\n").unwrap();
    write(&h.root.join("Documents/notes.txt.gz"), &gz.finish().unwrap());
    let archive = uri("lautta://user-documents/notes.txt.gz");

    finish(&h, h.core.extract(&archive, None).await.unwrap()).await;
    assert_eq!(
        std::fs::read(h.root.join("Documents/notes.txt")).unwrap(),
        b"line one\nline two\n"
    );

    let (location, _hold) = h.core.open_archive(&archive, None).await.unwrap();
    let inner = Uri::root(location).join(b"notes.txt").unwrap();
    let entry = h.core.stat(&inner).await.unwrap();
    assert_eq!((entry.name.as_slice(), entry.size), (&b"notes.txt"[..], Some(18)));
}

#[tokio::test]
async fn extract_never_merges_into_a_folder_made_meanwhile() {
    let h = home().await;
    write(&h.root.join("Documents/one.txt"), b"one");
    write(&h.root.join("Documents/two.txt"), b"two");
    let mem = Arc::new(MemoryProvider::new(Capabilities::with(&[cap::WRITE])));
    h.core.locations.register(
        Location::remote(
            "nas",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            None,
        ),
        Arc::<MemoryProvider>::clone(&mem),
    );
    compressed(
        &h.core,
        &[
            uri("lautta://user-documents/one.txt"),
            uri("lautta://user-documents/two.txt"),
        ],
        &uri("lautta://user-documents/"),
        "many",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let bytes = std::fs::read(h.root.join("Documents/many.zip")).unwrap();
    mem.add_file("many.zip", &bytes, 1_700_000_000_000);
    let zip = uri("lautta://nas/many.zip");
    mem.fail_next("make_dir", "many", Error::kind(ErrorKind::AlreadyExists));
    let err = h.core.extract(&zip, None).await.err().map(|e| e.kind);
    assert_eq!(err, Some(ErrorKind::AlreadyExists));
    assert_eq!(mem.paths(), ["many.zip"], "nothing lands in the other folder");
}

#[tokio::test]
async fn extract_needs_a_folder_it_may_add_to() {
    let h = home().await;
    write(&h.root.join("Documents/inner/x.txt"), b"x");
    let inner = compressed(
        &h.core,
        &[uri("lautta://user-documents/inner")],
        &uri("lautta://user-documents/"),
        "inner",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let outer = compressed(
        &h.core,
        &[inner],
        &uri("lautta://user-documents/"),
        "outer",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let (location, _hold) = h.core.open_archive(&outer, None).await.unwrap();
    let nested = Uri::root(location).join(b"inner.zip").unwrap();
    let err = h.core.extract(&nested, None).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnlyFilesystem, "{err:?}");
}

#[tokio::test]
async fn compress_and_extract_need_a_folder_whose_permissions_allow_adding() {
    use std::os::unix::fs::PermissionsExt;
    let h = home().await;
    write(&h.root.join("Documents/locked/a.txt"), b"a");
    let locked = uri("lautta://user-documents/locked");
    let zip = compressed(
        &h.core,
        &[uri("lautta://user-documents/locked/a.txt")],
        &locked,
        "a",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let dir = h.root.join("Documents/locked");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let allowed = lautta_core::sys::effective_ids().0 == 0;
    let may_add = h.core.may_add_to(&locked);
    let compressed = compressed(
        &h.core,
        std::slice::from_ref(&zip),
        &locked,
        "b",
        ArchiveKind::Zip,
        None,
    )
    .await;
    let extracted = h
        .core
        .extract(&zip, None)
        .await
        .map(|_| ())
        .map_err(|e| e.kind.to_string());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(h.core.may_add_to(&uri("lautta://user-documents/")));
    assert_eq!(may_add, allowed);
    let refused = (!allowed).then(|| "ReadOnlyFilesystem".to_owned());
    assert_eq!(compressed.err(), refused);
    assert_eq!(extracted.err(), refused);
}

async fn locked_zip(h: &Home, password: &str) -> Uri {
    write(&h.root.join("Documents/src/a.txt"), b"alpha");
    write(&h.root.join("Documents/src/b.txt"), b"beta");
    compressed(
        &h.core,
        &[uri("lautta://user-documents/src")],
        &uri("lautta://user-documents/"),
        "locked",
        ArchiveKind::Zip,
        pw(password),
    )
    .await
    .unwrap()
}

fn pw(text: &str) -> Option<Password> {
    Password::new(text)
}

async fn until_closed(h: &Home, id: &str, mut changed: tokio::sync::watch::Receiver<u64>) {
    let closed = async {
        while h.core.location(id).is_some() {
            changed.changed().await.unwrap();
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), closed)
        .await
        .expect("archive closes");
}

#[tokio::test]
async fn a_locked_archive_stays_open_while_held_and_forgets_its_password_after() {
    let h = home().await;
    let zip = locked_zip(&h, "pw").await;
    let kind = |r: Result<(String, ArchiveHold), Error>| r.err().map(|e| e.kind);
    assert_eq!(
        kind(h.core.open_archive(&zip, None).await),
        Some(ErrorKind::PasswordRequired)
    );
    assert_eq!(
        kind(h.core.open_archive(&zip, pw("PW")).await),
        Some(ErrorKind::WrongPassword)
    );
    let (id, first) = h.core.open_archive(&zip, pw("pw")).await.unwrap();
    assert!(!first.is_empty());
    let second = h.core.hold_archive(&id);
    let (again, third) = h.core.open_archive(&zip, None).await.unwrap();
    assert_eq!(again, id, "an open archive needs no password again");
    drop(first);
    drop(third);
    assert!(h.core.location(&id).is_some(), "one hold left");
    let listed = h.core.list(&Uri::root(id.clone()), |_| {}).await.unwrap();
    assert_eq!(listed.len(), 1);
    drop(second);
    assert!(h.core.location(&id).is_none(), "last hold gone: closed");
    assert_eq!(
        kind(h.core.open_archive(&zip, None).await),
        Some(ErrorKind::PasswordRequired),
        "password forgotten with it"
    );
    assert!(h.core.hold_archive(&id).is_empty(), "nothing to hold once closed");
}

#[tokio::test]
async fn a_hold_prints_and_compares_without_its_archive() {
    let h = home().await;
    let zip = locked_zip(&h, "pw").await;
    let (_, held) = h.core.open_archive(&zip, pw("pw")).await.unwrap();
    let none = ArchiveHold::default();
    assert_eq!(format!("{held:?}"), "ArchiveHold(held)");
    assert_eq!(format!("{none:?}"), "ArchiveHold(none)");
    assert_eq!(held, none, "plans compare equal whatever they hold");
    let whole = |archive: ArchiveHold| PlanHold {
        archive,
        reading: Some(Arc::new(h.core.engine.reading(OperationKind::Copy, &[]))),
    };
    assert_eq!(format!("{:?}", whole(held.clone())), "ArchiveHold(held)");
    assert_eq!(whole(held), PlanHold::default());
}

#[tokio::test]
async fn items_opened_inside_an_archive_leave_no_recents_even_from_before() {
    use lautta_core::org::recents::{RecentKind, RecentsFilter};
    let h = home().await;
    let zip = plain_zip(&h).await;
    let (location, _hold) = h.core.open_archive(&zip, None).await.unwrap();
    let inside = Uri::root(location).join(b"src").unwrap().join(b"a.txt").unwrap();
    h.core.recents.clear().unwrap();
    h.core.note_viewed(&inside, RecentKind::Previewed);
    assert!(h.core.recents.list(&RecentsFilter::default()).unwrap().is_empty());
    h.core
        .db
        .lock()
        .execute(
            "INSERT INTO recents(uri, name, kind, location_id, at_ms) VALUES (?1, 'a.txt', 'opened', ?2, 1)",
            [&inside.to_string(), &inside.location],
        )
        .unwrap();
    assert_eq!(h.core.recents.list(&RecentsFilter::default()).unwrap().len(), 1);
    drop(h.core);
    let paths = AppPaths::new(&h.root);
    let registry = LocationRegistry::with_media_root(paths.clone(), h.root.join("media"));
    let core = Core::open_with(paths, registry).await.unwrap();
    assert!(core.recents.list(&RecentsFilter::default()).unwrap().is_empty());
}

#[tokio::test]
async fn an_unlocked_archive_closes_with_its_last_hold() {
    let h = home().await;
    write(&h.root.join("Documents/src/a.txt"), b"alpha");
    let zip = compressed(
        &h.core,
        &[uri("lautta://user-documents/src")],
        &uri("lautta://user-documents/"),
        "plain",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let (id, first) = h.core.open_archive(&zip, pw("unused")).await.unwrap();
    assert!(!first.is_empty());
    let second = h.core.hold_archive(&id);
    drop(first);
    assert!(h.core.location(&id).is_some(), "one hold left");
    drop(second);
    assert!(h.core.location(&id).is_none(), "last hold gone: closed");
    assert!(h.core.hold_archive(&id).is_empty(), "nothing to hold once closed");
}

fn gz(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(data).unwrap();
    gz.finish().unwrap()
}

fn archive_copies(h: &Home) -> usize {
    std::fs::read_dir(h.core.paths.cache_dir().join("archives"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"archive-")
        })
        .count()
}

#[tokio::test]
async fn an_idle_compressed_archive_releases_its_cache_copy() {
    let h = home().await;
    nas(&h).add_file("notes.txt.gz", &gz(b"some notes"), 0);
    let (id, hold) = h
        .core
        .open_archive(&uri("lautta://nas/notes.txt.gz"), None)
        .await
        .unwrap();
    assert_eq!(archive_copies(&h), 1, "opened through a cache copy");
    drop(hold);
    assert!(h.core.location(&id).is_none());
    assert_eq!(archive_copies(&h), 0, "copy deleted with its archive");
}

#[tokio::test]
async fn clear_cache_keeps_the_copy_of_an_archive_still_open() {
    let h = home().await;
    nas(&h).add_file("notes.txt.gz", &gz(b"notes"), 0);
    let stale = h.core.paths.cache_dir().join("archives/archive-1-1");
    write(&stale, &[0u8; 7]);
    let (id, hold) = h
        .core
        .open_archive(&uri("lautta://nas/notes.txt.gz"), None)
        .await
        .unwrap();
    assert_eq!(archive_copies(&h), 1, "the stale copy is swept on open");
    write(&stale, &[0u8; 7]);
    let file = Uri::root(id).join(b"notes.txt").unwrap();
    let freed = h.core.clear_cache().unwrap();
    assert_eq!(freed, 7, "only the unused copy counts as freed");
    assert!(!stale.exists());
    assert_eq!(archive_copies(&h), 1);
    let reader = h.core.open_reader(&file).await.unwrap();
    assert_eq!(reader.read_at(0, 5).await.unwrap(), b"notes");
    drop(reader);
    drop(hold);
    assert_eq!(archive_copies(&h), 0, "the last holder removes its copy");
}

#[tokio::test]
async fn reopening_a_replaced_archive_shows_its_new_contents() {
    let h = home().await;
    let path = h.root.join("Documents/notes.txt.gz");
    let archive = uri("lautta://user-documents/notes.txt.gz");
    let read = |id: String| {
        let core = Arc::clone(&h.core);
        async move {
            let inner = Uri::root(id).join(b"notes.txt").unwrap();
            core.stat(&inner).await.unwrap().size
        }
    };
    write(&path, &gz(b"old"));
    let (id, hold) = h.core.open_archive(&archive, None).await.unwrap();
    assert_eq!(read(id).await, Some(3));
    drop(hold);
    write(&path, &gz(b"the new text"));
    let (id, _hold) = h.core.open_archive(&archive, None).await.unwrap();
    assert_eq!(read(id).await, Some(12));
}

#[tokio::test]
async fn an_extract_is_prepared_once_and_cancelled_it_leaves_no_folder() {
    let h = home().await;
    let nas = nas(&h);
    write(&h.root.join("Documents/a.txt"), b"alpha");
    write(&h.root.join("Documents/b.txt"), b"beta");
    let files = [
        uri("lautta://user-documents/a.txt"),
        uri("lautta://user-documents/b.txt"),
    ];
    let zip = compressed(
        &h.core,
        &files,
        &uri("lautta://nas/"),
        "two",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let held = nas.hold_next("stat", "/two");
    let extract = |core: Arc<Core>, zip: Uri| async move { core.extract(&zip, None).await };
    let first = tokio::spawn(extract(Arc::clone(&h.core), zip.clone()));
    held.reached.await.unwrap();
    let again = extract(Arc::clone(&h.core), zip.clone()).await.unwrap();
    assert_eq!(again, Started::Nothing, "tapped twice");
    wait::eventually("the preparation shows", || !h.core.preparations.list().is_empty()).await;
    let row = h.core.preparations.list().remove(0);
    assert_eq!(
        (row.kind, row.title.as_str()),
        (OperationKind::Extract, "two.zip")
    );
    h.core.preparations.cancel(row.id);
    assert_eq!(first.await.unwrap().unwrap_err().kind, ErrorKind::Canceled);
    assert!(!nas.exists("/two"));
}

#[tokio::test]
async fn a_plan_fits_on_a_server_by_its_free_space_unless_nothing_leaves_its_place() {
    let h = home().await;
    let mem = MemoryProvider::default();
    mem.set_free(1_000);
    let nas = nas_on(&h, mem);
    nas.add_dir("/to");
    nas.add_file("/a.txt", b"a", 1_000);
    write(&h.root.join("Documents/a.txt"), b"a");
    let fits = |kind: OperationKind, from: &str, bytes: u64| {
        let (core, from) = (Arc::clone(&h.core), uri(from));
        async move {
            let mut plan = core.plan(kind, vec![from], uri("lautta://nas/to")).await.unwrap();
            plan.totals.bytes = bytes;
            core.plan_summary(&plan).await.fits
        }
    };
    let phone = "lautta://user-documents/a.txt";
    assert!(fits(OperationKind::Copy, phone, 1_000).await);
    assert!(!fits(OperationKind::Copy, phone, 1_001).await);
    assert!(
        !fits(OperationKind::Move, phone, 1_001).await,
        "it leaves the phone"
    );
    assert!(
        fits(OperationKind::Move, "lautta://nas/a.txt", 1_001).await,
        "it stays there"
    );
}

async fn plain_zip(h: &Home) -> Uri {
    write(&h.root.join("Documents/src/a.txt"), b"alpha");
    compressed(
        &h.core,
        &[uri("lautta://user-documents/src")],
        &uri("lautta://user-documents/"),
        "plain",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap()
}

fn nas(h: &Home) -> Arc<MemoryProvider> {
    nas_on(
        h,
        MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::ATOMIC_PUT])),
    )
}

fn nas_on(h: &Home, mem: MemoryProvider) -> Arc<MemoryProvider> {
    let mem = Arc::new(mem);
    h.core.locations.register(
        Location::remote(
            "nas",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            None,
        ),
        Arc::<MemoryProvider>::clone(&mem),
    );
    mem
}

#[tokio::test]
async fn a_failed_copy_from_an_archive_keeps_it_open_until_retried() {
    let h = home().await;
    let zip = plain_zip(&h).await;
    let mem = nas(&h);
    let faulty = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |part| {
        faulty.fail_next("upload_from", part, Error::kind(ErrorKind::PermissionDenied));
    });
    let (id, hold) = h.core.open_archive(&zip, None).await.unwrap();
    let Started::Transfer(t) = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri(&format!("lautta://{id}/src/a.txt"))],
            uri("lautta://nas/"),
        )
        .await
        .unwrap()
    else {
        panic!("small copies start at once")
    };
    let s = h
        .core
        .engine
        .wait_for(t, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Failed, "{s:?}");
    drop(hold);
    drop(h.core.hold_archive(&id));
    assert!(h.core.location(&id).is_some(), "a retry can still read it");
    let changed = h.core.locations.subscribe();
    h.core.engine.retry_failed(t).unwrap();
    let s = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.core.engine.wait_for(t, |s| s.state.is_finished()),
    )
    .await
    .expect("the retry finishes")
    .unwrap();
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    assert_eq!(s.items_done, 1);
    until_closed(&h, &id, changed).await;
}

#[tokio::test]
async fn a_failed_transfer_that_cannot_be_retried_leaves_its_archive_closed() {
    let h = home().await;
    write(&h.root.join("Documents/bs/ok.txt"), b"ok");
    write(&h.root.join("Documents/bs/..\\..\\up.txt"), b"up");
    let zip = compressed(
        &h.core,
        &[uri("lautta://user-documents/bs")],
        &uri("lautta://user-downloads/"),
        "bs",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let changed = h.core.locations.subscribe();
    let Started::Transfer(t) = h.core.extract(&zip, None).await.unwrap() else {
        panic!("a small extract starts at once");
    };
    let s = h
        .core
        .engine
        .wait_for(t, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Failed, "{s:?}");
    assert!(!h.core.engine.may_still_run(t), "only a refused item failed");
    let id = h.core.engine.first_item(t).unwrap().src.location;
    until_closed(&h, &id, changed).await;
}

#[tokio::test]
async fn reopening_a_held_archive_that_changed_shows_its_new_contents() {
    use lautta_core::provider::Provider;

    let h = home().await;
    let server = nas(&h);
    let archive = uri("lautta://nas/notes.txt.gz");
    server.add_file("notes.txt.gz", &gz(b"old"), 0);
    let (id, first) = h.core.open_archive(&archive, None).await.unwrap();
    let opened = Arc::as_ptr(&h.core.provider(&id).unwrap()).cast::<()>();
    let (_, unchanged) = h.core.open_archive(&archive, None).await.unwrap();
    let reused = Arc::as_ptr(&h.core.provider(&id).unwrap()).cast::<()>();
    assert_eq!(reused, opened, "an unchanged archive is not opened twice");
    assert_eq!(archive_copies(&h), 1);
    server.add_file("notes.txt.gz", &gz(b"the new text"), 1000);
    let (again, second) = h.core.open_archive(&archive, None).await.unwrap();
    assert_eq!(again, id);
    let inner = Uri::root(id.clone()).join(b"notes.txt").unwrap();
    assert_eq!(h.core.stat(&inner).await.unwrap().size, Some(12));
    assert_eq!(archive_copies(&h), 1, "the old copy goes with the old contents");
    server.remove_file(&archive.path).await.unwrap();
    let gone = h.core.open_archive(&archive, None).await.err().map(|e| e.kind);
    assert_eq!(gone, Some(ErrorKind::NotFound));
    drop((first, unchanged, second));
    assert!(h.core.location(&id).is_none());
}

#[tokio::test]
async fn releasing_an_archive_a_transfer_still_reads_waits_for_it_once() {
    let h = home().await;
    let zip = locked_zip(&h, "pw").await;
    write(&h.root.join("Downloads/a.txt"), b"old");
    let (id, hold) = h.core.open_archive(&zip, pw("pw")).await.unwrap();
    let Started::Transfer(t) = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri(&format!("lautta://{id}/src/a.txt"))],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap()
    else {
        panic!("small copies start at once")
    };
    h.core
        .engine
        .wait_for(t, |s| s.state == TransferState::Waiting(WaitReason::Question))
        .await
        .unwrap();
    drop(hold);
    let metrics = tokio::runtime::Handle::current().metrics();
    let tasks = metrics.num_alive_tasks();
    for _ in 0..20 {
        drop(h.core.hold_archive(&id));
    }
    assert_eq!(metrics.num_alive_tasks(), tasks, "one waiter per archive");
    let changed = h.core.locations.subscribe();
    h.core.answer_question(t, 0, "Replace", false).unwrap();
    until_closed(&h, &id, changed).await;
}

#[tokio::test]
async fn a_locked_archive_stays_open_until_a_transfer_from_it_ends() {
    let h = home().await;
    let zip = locked_zip(&h, "pw").await;
    write(&h.root.join("Downloads/a.txt"), b"old");
    let (id, hold) = h.core.open_archive(&zip, pw("pw")).await.unwrap();
    let Started::Transfer(t) = h
        .core
        .copy_or_move(
            OperationKind::Copy,
            vec![uri(&format!("lautta://{id}/src/a.txt"))],
            uri("lautta://user-downloads/"),
        )
        .await
        .unwrap()
    else {
        panic!("small copies start at once")
    };
    h.core
        .engine
        .wait_for(t, |s| s.state == TransferState::Waiting(WaitReason::Question))
        .await
        .unwrap();
    let changed = h.core.locations.subscribe();
    drop(hold);
    assert!(h.core.location(&id).is_some(), "the waiting copy still reads it");
    h.core.answer_question(t, 0, "Replace", false).unwrap();
    let s = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.core.engine.wait_for(t, |s| s.state.is_finished()),
    )
    .await
    .expect("the answered copy finishes")
    .unwrap();
    assert_eq!(s.state, TransferState::Completed);
    assert_eq!(std::fs::read(h.root.join("Downloads/a.txt")).unwrap(), b"alpha");
    until_closed(&h, &id, changed).await;
}

#[tokio::test]
async fn an_archive_closes_while_a_copy_of_something_else_runs() {
    let h = home().await;
    let mem = nas(&h);
    nested_zips(&h, &mem, 1).await;
    let uploading = first_upload(&mem);
    let other = vec![uri("lautta://user-documents/a.txt")];
    let copying = h
        .core
        .copy_or_move(OperationKind::Copy, other, uri("lautta://nas/"));
    let Started::Transfer(copy) = copying.await.unwrap() else {
        panic!("small copies start at once");
    };
    let mut hold = uploading.await.unwrap();
    (&mut hold.reached).await.unwrap();
    let zip = uri("lautta://nas/outer.zip");
    let (id, page) = h.core.open_archive(&zip, None).await.unwrap();
    drop(page);
    assert!(h.core.location(&id).is_none(), "nothing reads it");
    drop(hold);
    assert_eq!(ended(&h.core, copy).await.state, TransferState::Completed);
}

#[tokio::test]
async fn extract_of_a_locked_archive_takes_its_password_then_closes_it() {
    let h = home().await;
    let zip = locked_zip(&h, "pw").await;
    let kind = |r: Result<Started, Error>| r.err().map(|e| e.kind);
    assert_eq!(
        kind(h.core.extract(&zip, None).await),
        Some(ErrorKind::PasswordRequired)
    );
    assert_eq!(
        kind(h.core.extract(&zip, pw("nope")).await),
        Some(ErrorKind::WrongPassword)
    );
    let id = lautta_core::provider::archive::archive_location_id(&zip);
    let changed = h.core.locations.subscribe();
    finish(&h, h.core.extract(&zip, pw("pw")).await.unwrap()).await;
    assert_eq!(
        std::fs::read(h.root.join("Documents/src 2/b.txt")).unwrap(),
        b"beta"
    );
    until_closed(&h, &id, changed).await;
}

#[tokio::test]
async fn a_locked_extract_waiting_for_its_summary_keeps_the_archive_open() {
    let h = home().await;
    let zip = locked_zip(&h, "pw").await;
    h.core.apply_settings(Settings {
        large_op_items: 1,
        ..Settings::default()
    });
    let id = lautta_core::provider::archive::archive_location_id(&zip);
    let Started::NeedsSummary(plan) = h.core.extract(&zip, pw("pw")).await.unwrap() else {
        panic!("a large extract needs the summary");
    };
    assert!(h.core.location(&id).is_some(), "open while the summary shows");
    drop(plan);
    assert!(h.core.location(&id).is_none(), "summary dismissed: closed");

    let Started::NeedsSummary(plan) = h.core.extract(&zip, pw("pw")).await.unwrap() else {
        panic!("a large extract needs the summary");
    };
    let changed = h.core.locations.subscribe();
    finish(&h, Started::Transfer(h.core.start_plan(*plan).await.unwrap())).await;
    assert_eq!(
        std::fs::read(h.root.join("Documents/src 2/a.txt")).unwrap(),
        b"alpha"
    );
    until_closed(&h, &id, changed).await;
}

#[tokio::test]
async fn an_entry_three_thousand_folders_deep_extracts_as_far_as_paths_allow() {
    let h = home().await;
    let mut zip = std::io::Cursor::new(Vec::new());
    let mut w = zip::ZipWriter::new(&mut zip);
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    w.start_file(format!("{}bottom.txt", "d/".repeat(3000)), stored)
        .unwrap();
    std::io::Write::write_all(&mut w, b"hello").unwrap();
    w.finish().unwrap();
    write(&h.root.join("Documents/deep.zip"), &zip.into_inner());
    let Started::NeedsSummary(plan) = h
        .core
        .extract(&uri("lautta://user-documents/deep.zip"), None)
        .await
        .unwrap()
    else {
        panic!("3001 items need the summary");
    };
    assert_eq!(plan.items.len(), 3001);
    let id = h.core.start_plan(*plan).await.unwrap();
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Failed, "paths past PATH_MAX fail: {s:?}");
    assert!(
        h.root.join("Documents/d/d/d").is_dir(),
        "the shallow part is extracted"
    );
}

#[tokio::test]
async fn an_archive_that_needs_too_much_memory_is_refused_by_name() {
    let h = home().await;
    let gibibyte_dictionary: [u8; 60] = [
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4, 0x46, 0x02, 0x00, 0x21, 0x01, 0x24,
        0x00, 0x00, 0x00, 0x5e, 0x1f, 0xc7, 0xf9, 0x01, 0x00, 0x00, 0x78, 0x00, 0x00, 0x00, 0x00, 0x45, 0xae,
        0xef, 0x83, 0xf8, 0xee, 0x16, 0x0a, 0x00, 0x01, 0x19, 0x01, 0xa5, 0x2c, 0x81, 0xcc, 0x1f, 0xb6, 0xf3,
        0x7d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x59, 0x5a,
    ];
    std::fs::write(h.root.join("Documents/big.xz"), gibibyte_dictionary).unwrap();
    let archive = Uri::parse("lautta://user-documents/big.xz").unwrap();
    let Err(err) = h.core.open_archive(&archive, None).await else {
        panic!("opened although it needs a 1 GiB dictionary");
    };
    assert_eq!(err.kind, ErrorKind::TooMuchMemory, "{err:?}");
    assert_eq!(err.subject, Some(archive));
}

#[tokio::test]
async fn a_large_move_to_trash_from_one_folder_knows_each_kind_and_passes_over_a_vanished_item() {
    let h = home().await;
    trash_in_background_from(&h, 1);
    let mut items = Vec::new();
    for i in 0..100 {
        write(&h.root.join(format!("Documents/big/f{i:03}")), b"x");
        items.push(uri(&format!("lautta://user-documents/big/f{i:03}")));
    }
    std::fs::create_dir(h.root.join("Documents/big/sub")).unwrap();
    items.push(uri("lautta://user-documents/big/sub"));
    let gone = uri("lautta://user-documents/big/gone");
    let mut with_gone = items.clone();
    with_gone.push(gone.clone());
    let deleted = h.core.delete(&with_gone).await.unwrap();
    assert!(deleted.error.is_none(), "{:?}", deleted.error);
    assert_eq!(deleted.gone, with_gone);
    let id = deleted.transfer.expect("a transfer");
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    let kinds: Vec<Kind> = h
        .core
        .engine
        .items(id)
        .unwrap()
        .iter()
        .map(|i| i.plan.kind)
        .collect();
    assert_eq!(kinds.iter().filter(|k| **k == Kind::Dir).count(), 1);
    assert_eq!(kinds.iter().filter(|k| **k == Kind::File).count(), 100);
    assert_eq!(h.core.trash.list().unwrap().len(), 101);
}

#[tokio::test]
async fn an_archive_entry_lautta_cannot_unpack_is_reported_as_a_failed_item() {
    let h = home().await;
    write(&h.root.join("Documents/bs/ok.txt"), b"ok");
    write(&h.root.join("Documents/bs/..\\..\\up.txt"), b"up");
    let zip = compressed(
        &h.core,
        &[uri("lautta://user-documents/bs")],
        &uri("lautta://user-downloads/"),
        "bs",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let Started::Transfer(id) = h.core.extract(&zip, None).await.unwrap() else {
        panic!("a small extract starts at once");
    };
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!((s.items_total, s.items_failed), (3, 1), "{s:?}");
    assert_eq!(std::fs::read(h.root.join("Downloads/bs/ok.txt")).unwrap(), b"ok");
    let items = h.core.engine.items(id).unwrap();
    let failed: Vec<_> = items
        .iter()
        .filter(|i| i.plan.failure.is_some())
        .map(|i| (i.plan.dst.to_string(), i.error.clone()))
        .collect();
    assert_eq!(
        failed,
        [(
            uri("lautta://user-downloads/bs/..\\..\\up.txt").to_string(),
            Some("InvalidName".to_owned())
        )]
    );

    h.core.apply_settings(Settings {
        large_op_items: 1,
        ..Settings::default()
    });
    let Started::NeedsSummary(plan) = h.core.extract(&zip, None).await.unwrap() else {
        panic!("a large extract needs the summary");
    };
    assert_eq!(
        (plan.totals.dirs, plan.totals.files),
        (1, 2),
        "the summary counts the entry left out"
    );
}

#[tokio::test]
async fn extracting_an_entry_packed_in_an_unknown_way_fails_that_entry_as_unknown_packing() {
    let h = home().await;
    write(
        &h.root.join("Documents/zstd.7z"),
        include_bytes!("fixtures/zstd.7z"),
    );
    let Started::Transfer(id) = h
        .core
        .extract(&uri("lautta://user-documents/zstd.7z"), None)
        .await
        .unwrap()
    else {
        panic!("a small extract starts at once");
    };
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    assert_eq!(s.state, TransferState::Failed, "{s:?}");
    let failed: Vec<(String, String)> = h
        .core
        .engine
        .items(id)
        .unwrap()
        .iter()
        .filter_map(|i| Some((i.plan.src.path.display(), split_error(i.error.as_deref()?).0)))
        .collect();
    assert_eq!(failed, [("a.txt".to_owned(), "UnknownPacking".to_owned())]);
}

#[tokio::test]
async fn a_leftover_of_an_interrupted_local_compress_blocks_no_later_one() {
    let h = home().await;
    write(&h.root.join("Documents/a.txt"), b"content");
    let src = [uri("lautta://user-documents/a.txt")];
    let dest = uri("lautta://user-downloads/");
    let leftover = h.root.join("Downloads/.pack.zip.lautta-part");
    write(&leftover, b"unfinished");
    let long = "x".repeat(240);
    for stem in ["pack", long.as_str()] {
        let made = compressed(&h.core, &src, &dest, stem, ArchiveKind::Zip, None)
            .await
            .unwrap();
        assert_eq!(made, dest.join(format!("{stem}.zip").as_bytes()).unwrap());
    }
    assert_eq!(std::fs::read(&leftover).unwrap(), b"unfinished");
    let mut names: Vec<String> = std::fs::read_dir(h.root.join("Downloads"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ".pack.zip.lautta-part".to_owned(),
            "pack.zip".into(),
            format!("{long}.zip")
        ]
    );
}

#[tokio::test]
async fn an_archive_whose_name_is_taken_meanwhile_gets_the_next_free_one() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let other_client = Arc::clone(&mem);
    mem.call_on_next_of_any_path("rename", move |_| {
        other_client.add_file("out.zip", b"keep", 0);
    });
    assert_eq!(
        compress_f_to_nas(&h).await.unwrap(),
        uri("lautta://nas/out%202.zip")
    );
    assert_eq!(mem.read_file("out.zip").as_deref(), Some(b"keep".as_slice()));
    assert!(mem.read_file("out 2.zip").unwrap().starts_with(b"PK"));
    assert_eq!(mem.paths(), ["out 2.zip", "out.zip"]);
}

#[tokio::test]
async fn a_remote_archive_appears_under_its_name_only_once_complete() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let seen = Arc::new(std::sync::Mutex::new(None));
    let (probe, record) = (Arc::clone(&mem), Arc::clone(&seen));
    mem.call_on_next_of_any_path("rename", move |part| {
        let written = probe.read_file(part).unwrap_or_default();
        *record.lock().unwrap() = Some((probe.exists("out.zip"), written.starts_with(b"PK")));
    });
    let made = compressed(
        &h.core,
        &[uri("lautta://user-documents/f.txt")],
        &uri("lautta://nas/"),
        "out",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    assert_eq!(made, uri("lautta://nas/out.zip"));
    assert_eq!(
        *seen.lock().unwrap(),
        Some((false, true)),
        "(final name taken, part written)"
    );
    assert!(mem.read_file("out.zip").unwrap().starts_with(b"PK"));
    assert_eq!(mem.paths(), ["out.zip"]);
}

#[tokio::test]
async fn compress_to_a_server_that_ignores_case_numbers_a_name_taken_in_other_case() {
    let h = home().await;
    write(&h.root.join("Documents/Photos/a.jpg"), b"jpeg");
    let mem = Arc::new(MemoryProvider::new(Capabilities::with(&[
        cap::WRITE,
        cap::CASE_INSENSITIVE,
    ])));
    mem.add_file("photos.zip", b"keep", 0);
    h.core.locations.register(
        Location::remote(
            "smb",
            LocationKind::Server {
                provider: "smb".into(),
            },
            "Share",
            None,
        ),
        Arc::<MemoryProvider>::clone(&mem),
    );
    let made = compressed(
        &h.core,
        &[uri("lautta://user-documents/Photos")],
        &uri("lautta://smb/"),
        "Photos",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    assert_eq!(made, uri("lautta://smb/Photos 2.zip"));
    assert_eq!(mem.read_file("photos.zip").as_deref(), Some(b"keep".as_slice()));
}

async fn compress_f_to_nas(h: &Home) -> Result<Uri, String> {
    compressed(
        &h.core,
        &[uri("lautta://user-documents/f.txt")],
        &uri("lautta://nas/"),
        "out",
        ArchiveKind::Zip,
        None,
    )
    .await
}

#[tokio::test]
async fn remote_compress_uploads_once_into_a_new_part_of_its_own() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    mem.add_file(".out.zip.lautta-part", b"other upload", 0);
    compress_f_to_nas(&h).await.unwrap();
    compress_f_to_nas(&h).await.unwrap();
    let uploads: Vec<String> = mem
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("upload_from "))
        .collect();
    assert_eq!(uploads.len(), 2, "one upload per archive: {uploads:?}");
    assert_ne!(uploads[0], uploads[1]);
    assert!(!mem.calls().iter().any(|c| c.starts_with("make_file ")));
    assert_eq!(
        mem.read_file(".out.zip.lautta-part").as_deref(),
        Some(b"other upload".as_slice())
    );
    assert_eq!(mem.paths(), [".out.zip.lautta-part", "out 2.zip", "out.zip"]);
}

#[tokio::test]
async fn remote_compress_keeps_a_part_file_it_found_already_there() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let other = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |part| {
        other.add_file(part, b"other upload", 0);
    });
    assert_eq!(compress_f_to_nas(&h).await.unwrap_err(), "AlreadyExists");
    let left: Vec<Vec<u8>> = mem.paths().iter().filter_map(|p| mem.read_file(p)).collect();
    assert_eq!(left, [b"other upload".to_vec()]);
}

#[tokio::test]
async fn remote_compress_removes_what_a_refused_upload_left() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |part| {
        server.add_file(part, b"half", 0);
        server.fail_next("upload_from", part, Error::kind(ErrorKind::NoSpace));
    });
    assert_eq!(compress_f_to_nas(&h).await.unwrap_err(), "NoSpace");
    assert_eq!(mem.paths(), Vec::<String>::new());
}

#[tokio::test]
async fn a_server_that_runs_full_while_an_archive_streams_to_it_is_named_as_full() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), &vec![7u8; 1 << 20]);
    let mem = nas_on(
        &h,
        MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::RESUME_UPLOAD])),
    );
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |part| {
        server.fail_next("upload_from", part, Error::kind(ErrorKind::NoSpace));
    });
    assert_eq!(compress_f_to_nas(&h).await.unwrap_err(), "NoSpace");
    assert_eq!(mem.paths(), Vec::<String>::new());
}

#[tokio::test]
async fn remote_compress_starts_over_by_itself_after_the_link_drops() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |part| {
        server.add_file(part, b"half", 0);
        server.fail_next("upload_from", part, Error::kind(ErrorKind::ConnectionLost));
    });
    assert_eq!(compress_f_to_nas(&h).await.unwrap(), uri("lautta://nas/out.zip"));
    assert!(mem.read_file("out.zip").unwrap().starts_with(b"PK"));
    assert_eq!(mem.paths(), ["out.zip"]);
}

#[tokio::test]
async fn remote_compress_of_a_long_name_stays_within_the_name_limit() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let stem = "x".repeat(251);
    let made = compressed(
        &h.core,
        &[uri("lautta://user-documents/f.txt")],
        &uri("lautta://nas/"),
        &stem,
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    assert_eq!(made, uri(&format!("lautta://nas/{stem}.zip")));
    let written: Vec<String> = mem
        .calls()
        .into_iter()
        .filter_map(|c| c.strip_prefix("upload_from ").map(str::to_owned))
        .collect();
    assert_eq!(written.len(), 1);
    assert!(
        written[0].trim_start_matches('/').len() <= 255,
        "{}",
        written[0].len()
    );
}

mod wait;

async fn upload_canceled_on_a_dead_link(h: &Home) -> Arc<MemoryProvider> {
    let mem = nas(h);
    let (id, _hold) = held_compress_to_nas(h, &mem, None).await;
    let part = mem
        .calls()
        .iter()
        .find_map(|c| Some(c.strip_prefix("upload_from ")?.to_owned()));
    let part = part.unwrap();
    mem.add_file(&part, b"incomplete", 0);
    mem.fail_next("remove_file", &part, Error::kind(ErrorKind::ConnectionLost));
    h.core.engine.cancel(id).unwrap();
    let s = ended(&h.core, id).await;
    assert_eq!(s.state, TransferState::Canceled);
    wait::eventually("part noted for later", || pending_parts(&h.core) == 1).await;
    assert_eq!(mem.paths(), [part.trim_start_matches('/')]);
    mem
}

fn pending_parts(core: &Core) -> i64 {
    core.db
        .lock()
        .query_row("SELECT COUNT(*) FROM archive_parts", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn remote_compress_retries_only_its_own_part_after_restarting_and_reconnecting() {
    let h = home().await;
    let mem = upload_canceled_on_a_dead_link(&h).await;
    let mut location = h.core.location("nas").unwrap();
    assert_eq!(pending_parts(&h.core), 1);
    drop(h.core);
    let paths = AppPaths::new(&h.root);
    let registry = LocationRegistry::with_media_root(paths.clone(), h.root.join("media"));
    let core = Core::open_with(paths, registry).await.unwrap();
    mem.add_file(".out.zip.lautta-deadbeef.partial", b"other", 0);
    mem.add_file("out.zip", b"finished", 0);
    location.connection = lautta_core::locations::ConnectionState::Connected;
    core.locations
        .register(location, Arc::<MemoryProvider>::clone(&mem));
    wait::eventually("completed cleanup", || pending_parts(&core) == 0).await;
    assert_eq!(mem.paths(), [".out.zip.lautta-deadbeef.partial", "out.zip"]);
}

#[tokio::test]
async fn remote_compress_retries_after_another_failure_and_forgets_missing_parts() {
    use lautta_core::provider::Provider;

    let h = home().await;
    let mem = upload_canceled_on_a_dead_link(&h).await;
    let part = mem.paths().pop().unwrap();
    let dir = uri("lautta://nas/");
    mem.fail_next("remove_file", &part, Error::kind(ErrorKind::ConnectionLost));
    h.core.list(&dir, |_| {}).await.unwrap();
    wait::eventually("second removal", || {
        mem.calls()
            .iter()
            .filter(|s| s.starts_with("remove_file "))
            .count()
            == 2
    })
    .await;
    assert_eq!(pending_parts(&h.core), 1);
    mem.remove_file(&dir.join(part.as_bytes()).unwrap().path)
        .await
        .unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    h.core.list_stream(&dir, false, tx).await;
    wait::eventually("missing part forgotten", || pending_parts(&h.core) == 0).await;
}

async fn held_compress_to_nas(
    h: &Home,
    mem: &Arc<MemoryProvider>,
    password: Option<Password>,
) -> (TransferId, Hold) {
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let server = Arc::clone(mem);
    let (started, uploading) = tokio::sync::oneshot::channel();
    mem.call_on_next_of_any_path("upload_from", move |part| {
        started.send(server.hold_next("upload_from", part)).ok();
    });
    let sources = [uri("lautta://user-documents/f.txt")];
    let nas = uri("lautta://nas/");
    let id = h
        .core
        .compress(&sources, &nas, "out", ArchiveKind::Zip, password)
        .await
        .unwrap();
    let mut hold = uploading.await.unwrap();
    (&mut hold.reached).await.unwrap();
    (id, hold)
}

#[tokio::test]
async fn compressing_is_listed_as_a_task_from_start_to_end() {
    let h = home().await;
    let mem = nas(&h);
    h.core.dircache.put(&uri("lautta://nas/"), &[]).unwrap();
    let (id, hold) = held_compress_to_nas(&h, &mem, None).await;
    assert!(
        h.core.dircache.get(&uri("lautta://nas/")).unwrap().is_none(),
        "the kept listing misses the new file"
    );
    let listed = h.core.engine.list();
    assert_eq!(listed.len(), 1);
    let s = &listed[0];
    assert_eq!(
        (s.kind, s.state, s.title.as_str(), s.items_total, s.bytes_total),
        (OperationKind::Compress, TransferState::Running, "f.txt", 1, 11)
    );
    hold.release.send(()).unwrap();
    let s = ended(&h.core, id).await;
    assert_eq!((s.state, s.bytes_done), (TransferState::Completed, 11));
    write(&h.root.join("Documents/g.txt"), b"more");
    let both = ["f.txt", "g.txt"].map(|n| uri(&format!("lautta://user-documents/{n}")));
    compressed(
        &h.core,
        &both,
        &uri("lautta://nas/"),
        "both",
        ArchiveKind::Zip,
        None,
    )
    .await
    .unwrap();
    let titles: Vec<String> = h.core.engine.list().into_iter().map(|s| s.title).collect();
    assert_eq!(titles, ["f.txt", "both"]);
}

#[tokio::test]
async fn a_name_an_unfinished_archive_will_take_is_spoken_for() {
    let h = home().await;
    let mem = nas(&h);
    let (first, hold) = held_compress_to_nas(&h, &mem, None).await;
    let second = h
        .core
        .compress(
            &[uri("lautta://user-documents/f.txt")],
            &uri("lautta://nas/"),
            "out",
            ArchiveKind::Zip,
            None,
        )
        .await
        .unwrap();
    let planned = h.core.engine.first_item(second).unwrap().dst;
    assert_eq!(planned, uri("lautta://nas/out%202.zip"));
    hold.release.send(()).unwrap();
    for id in [first, second] {
        let s = ended(&h.core, id).await;
        assert_eq!(s.state, TransferState::Completed);
    }
    assert_eq!(mem.paths(), ["out 2.zip", "out.zip"]);
}

#[tokio::test]
async fn a_finished_archive_gives_its_name_back_once_it_is_deleted() {
    use lautta_core::provider::Provider;
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let made = compress_f_to_nas(&h).await.unwrap();
    assert_eq!(made, uri("lautta://nas/out.zip"));
    mem.remove_file(&made.path).await.unwrap();
    assert_eq!(compress_f_to_nas(&h).await.unwrap(), made);
}

#[tokio::test]
#[allow(clippy::case_sensitive_file_extension_comparisons)]
async fn a_compress_that_may_not_rename_its_part_fails_instead_of_taking_another_name() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"remote data");
    let mem = nas(&h);
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("rename", move |part| {
        server.fail_next("rename", part, Error::kind(ErrorKind::PermissionDenied));
    });
    assert_eq!(compress_f_to_nas(&h).await.unwrap_err(), "PermissionDenied");
    let archives = mem.paths().into_iter().filter(|p| p.ends_with(".zip")).count();
    assert_eq!(archives, 0, "{:?}", mem.paths());
}

#[tokio::test]
async fn a_folder_that_loops_back_to_where_its_archive_goes_is_packed_once() {
    use lautta_core::provider::Provider;
    let h = home().await;
    let mem = nas_on(&h, MemoryProvider::default().hiding_links());
    for file in ["s/first", "s/x/f", "s/zlast"] {
        mem.add_file(file, b"data", 0);
    }
    mem.add_symlink("s/x/up", "..");
    let server = Arc::clone(&mem);
    let (tx, walking) = tokio::sync::oneshot::channel();
    mem.call_on_next("open_read", "s/first", move || {
        tx.send((
            server.hold_next("stat", "s/x"),
            server.hold_next("stat", "s/zlast"),
        ))
        .ok();
    });
    let sources = ["s/first", "s/x", "s/zlast"].map(|p| uri(&format!("lautta://nas/{p}")));
    let id = h
        .core
        .compress(&sources, &uri("lautta://nas/s"), "out", ArchiveKind::Zip, None)
        .await
        .unwrap();
    let (before, after) = walking.await.unwrap();
    before.reached.await.unwrap();
    let uploading = || {
        let calls = mem.calls();
        calls
            .iter()
            .find_map(|c| Some(c.strip_prefix("upload_from ")?.to_owned()))
    };
    wait::eventually("the upload to start", || uploading().is_some()).await;
    let part = uploading().unwrap();
    let (server, seen) = (Arc::clone(&mem), part.clone());
    mem.call_on_next("open_read", "s/x/f", move || server.add_file(&seen, b"half", 0));
    before.release.send(()).unwrap();
    after.reached.await.unwrap();
    assert!(mem.exists(&part), "the part was there during the walk");
    let part = uri("lautta://nas/")
        .join(b"s")
        .unwrap()
        .join(part.rsplit('/').next().unwrap().as_bytes());
    mem.remove_file(&part.unwrap().path).await.unwrap();
    after.release.send(()).unwrap();
    assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    let zip = std::io::Cursor::new(mem.read_file("s/out.zip").unwrap());
    let mut zip = zip::ZipArchive::new(zip).unwrap();
    let names: Vec<String> = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    assert_eq!(names, ["first", "x/", "x/f", "zlast"]);
}

#[tokio::test]
async fn canceling_a_compress_leaves_nothing_behind() {
    let h = home().await;
    let mem = nas(&h);
    let (id, _hold) = held_compress_to_nas(&h, &mem, None).await;
    let part = mem
        .calls()
        .iter()
        .find_map(|c| Some(c.strip_prefix("upload_from ")?.to_owned()));
    mem.add_file(&part.unwrap(), b"half", 0);
    h.core.engine.cancel(id).unwrap();
    let s = ended(&h.core, id).await;
    assert_eq!(s.state, TransferState::Canceled);
    wait::eventually("part removed", || mem.paths().is_empty()).await;
}

#[tokio::test]
async fn a_compress_cut_off_by_a_restart_runs_again_unless_its_password_is_gone() {
    for (password, end) in [
        (None, TransferState::Completed),
        (pw("secret"), TransferState::Canceled),
    ] {
        let h = home().await;
        let mem = nas(&h);
        let (id, _hold) = held_compress_to_nas(&h, &mem, password).await;
        h.core.engine.pause(id).unwrap();
        h.core.engine.flush().await;
        let saved: String = h
            .core
            .db
            .lock()
            .query_row("SELECT options FROM transfers", [], |row| row.get(0))
            .unwrap();
        assert!(!saved.contains("secret"), "{saved}");
        let mut location = h.core.location("nas").unwrap();
        location.connection = lautta_core::locations::ConnectionState::Connected;
        drop(h.core);
        let paths = AppPaths::new(&h.root);
        let registry = LocationRegistry::with_media_root(paths.clone(), h.root.join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        core.locations
            .register(location, Arc::<MemoryProvider>::clone(&mem));
        core.engine.load(false).await.unwrap();
        if end == TransferState::Completed {
            core.engine.resume(id).unwrap();
        }
        let s = ended(&core, id).await;
        assert_eq!(s.state, end);
        assert_eq!(mem.exists("out.zip"), end == TransferState::Completed);
    }
}

#[tokio::test]
async fn a_compress_that_cannot_read_a_file_names_that_file() {
    let h = home().await;
    write(&h.root.join("Documents/f.txt"), b"data");
    let mem = nas(&h);
    mem.add_file("album/a.jpg", b"a", 0);
    mem.add_file("album/b.jpg", b"b", 0);
    mem.fail_next(
        "open_read",
        "album/b.jpg",
        Error::kind(ErrorKind::PermissionDenied),
    );
    let id = h
        .core
        .compress(
            &[uri("lautta://nas/album")],
            &uri("lautta://user-downloads/"),
            "album",
            ArchiveKind::Zip,
            None,
        )
        .await
        .unwrap();
    let s = ended(&h.core, id).await;
    assert_eq!(s.state, TransferState::Failed);
    let item = h.core.engine.items(id).unwrap().remove(0);
    assert_eq!(split_error(&item.error.unwrap()).0, "PermissionDenied");
    assert_eq!(item.unreadable, Some(uri("lautta://nas/album/b.jpg")));
    h.core.engine.retry_failed(id).unwrap();
    let s = h
        .core
        .engine
        .wait_for(id, |s| s.state == TransferState::Completed)
        .await
        .unwrap();
    assert_eq!(s.items_failed, 0);
    assert_eq!(h.core.engine.items(id).unwrap()[0].unreadable, None);

    mem.call_on_next_of_any_path("upload_from", {
        let server = Arc::clone(&mem);
        move |part| server.fail_next("upload_from", part, Error::kind(ErrorKind::PermissionDenied))
    });
    let sources = [uri("lautta://user-documents/f.txt")];
    let nas = uri("lautta://nas/");
    let id = h
        .core
        .compress(&sources, &nas, "x", ArchiveKind::Zip, None)
        .await
        .unwrap();
    let s = ended(&h.core, id).await;
    assert_eq!(s.state, TransferState::Failed);
    assert_eq!(
        h.core.engine.items(id).unwrap()[0].unreadable,
        None,
        "writing failed, not reading"
    );
}

async fn extract_cut_off_by_closing(h: Home, mem: &Arc<MemoryProvider>, zip: &str) -> (Home, TransferId) {
    let uploading = first_upload(mem);
    let password = zip.starts_with("in/locked").then(|| pw("pw")).flatten();
    let zip = uri(&format!("lautta://nas/{zip}"));
    let Started::Transfer(id) = h.core.extract(&zip, password).await.unwrap() else {
        panic!("a small extract starts at once");
    };
    let h = closed_and_opened(h, mem, uploading).await;
    h.core.start_transfers(true).await.unwrap();
    (h, id)
}

fn first_upload(mem: &Arc<MemoryProvider>) -> tokio::sync::oneshot::Receiver<Hold> {
    let server = Arc::clone(mem);
    let (started, uploading) = tokio::sync::oneshot::channel();
    mem.call_on_next_of_any_path("upload_from", move |part| {
        started.send(server.hold_next("upload_from", part)).ok();
    });
    uploading
}

#[allow(clippy::used_underscore_binding)]
async fn closed_and_opened(
    h: Home,
    mem: &Arc<MemoryProvider>,
    uploading: tokio::sync::oneshot::Receiver<Hold>,
) -> Home {
    let mut hold = uploading.await.unwrap();
    (&mut hold.reached).await.unwrap();
    h.core.engine.halt();
    h.core.engine.flush().await;
    let place = h.core.location("nas").unwrap();
    let Home { _dir, root, core } = h;
    drop(core);
    let paths = AppPaths::new(&root);
    let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
    registry.register(place, Arc::<MemoryProvider>::clone(mem));
    let core = Core::open_with(paths, registry).await.unwrap();
    Home { _dir, root, core }
}

async fn zip_on_the_nas(h: &Home, mem: &MemoryProvider, path: &str, files: &[(&str, &[u8])], date: i64) {
    let sources: Vec<Uri> = files
        .iter()
        .map(|(name, content)| {
            let file = h.root.join("Documents").join(name);
            write(&file, content);
            let file = std::fs::File::options().write(true).open(file).unwrap();
            file.set_modified(ms_to_system_time(1_600_000_000_000)).unwrap();
            uri(&format!("lautta://user-documents/{name}"))
        })
        .collect();
    let made = uri("lautta://user-downloads/");
    let zip = compressed(&h.core, &sources, &made, "made", ArchiveKind::Zip, None);
    zip.await.unwrap();
    let zip = h.root.join("Downloads/made.zip");
    mem.add_file(path, &std::fs::read(&zip).unwrap(), date);
    std::fs::remove_file(zip).unwrap();
}

async fn failed_because_changed(h: &Home, id: TransferId, changed: &str) {
    assert_eq!(ended(&h.core, id).await.state, TransferState::Failed);
    let items = h.core.engine.items(id).unwrap();
    let errors: Vec<_> = items
        .into_iter()
        .filter_map(|i| Some((i.error?, i.unreadable)))
        .collect();
    assert!(!errors.is_empty());
    for (error, unreadable) in errors {
        assert_eq!(split_error(&error).0, "SourceChanged");
        assert_eq!(unreadable, Some(uri(changed)));
    }
}

#[tokio::test]
async fn an_extract_never_goes_on_from_an_archive_that_was_replaced() {
    let yesterday: [(&str, &[u8]); 2] = [("a.txt", b"old a"), ("b.txt", b"old b")];
    let today: [(&str, &[u8]); 2] = [("a.txt", b"new a"), ("b.txt", b"new b")];
    for opened_before in [false, true] {
        let h = home().await;
        let mem = nas(&h);
        zip_on_the_nas(&h, &mem, "in/export.zip", &yesterday, 1_000).await;
        let zip = uri("lautta://nas/in/export.zip");
        let uploading = first_upload(&mem);
        let Started::Transfer(id) = h.core.extract(&zip, None).await.unwrap() else {
            panic!("a small extract starts at once");
        };
        let h = closed_and_opened(h, &mem, uploading).await;
        zip_on_the_nas(&h, &mem, "in/export.zip", &today, 2_000).await;
        let _shown = if opened_before {
            Some(h.core.open_archive(&zip, None).await.unwrap())
        } else {
            None
        };
        h.core.start_transfers(true).await.unwrap();
        failed_because_changed(&h, id, "lautta://nas/in/export.zip").await;
        let new = |path: &String| mem.read_file(path).is_some_and(|c| c.starts_with(b"new"));
        assert!(!mem.paths().iter().any(new), "{:?}", mem.paths());
    }
}

#[tokio::test(start_paused = true)]
async fn an_extract_that_waited_for_its_server_ends_if_the_archive_was_replaced_meanwhile() {
    let yesterday: [(&str, &[u8]); 2] = [("a.txt", b"old a"), ("b.txt", b"old b")];
    let today: [(&str, &[u8]); 2] = [("a.txt", b"new a"), ("b.txt", b"new b")];
    for replaced in [false, true] {
        let h = home().await;
        let mem = nas(&h);
        zip_on_the_nas(&h, &mem, "next.zip", &today, 2_000).await;
        zip_on_the_nas(&h, &mem, "in/export.zip", &yesterday, 1_000).await;
        let server = Arc::clone(&mem);
        mem.call_on_next_of_any_path("upload_from", move |part| {
            for _ in 0..5 {
                server.fail_next("upload_from", part, Error::kind(ErrorKind::ConnectionLost));
            }
        });
        let zip = uri("lautta://nas/in/export.zip");
        let Started::Transfer(id) = h.core.extract(&zip, None).await.unwrap() else {
            panic!("a small extract starts at once");
        };
        let away = TransferState::Waiting(WaitReason::Bridge);
        h.core.engine.wait_for(id, |s| s.state == away).await.unwrap();
        if replaced {
            mem.add_file("in/export.zip", &mem.read_file("next.zip").unwrap(), 2_000);
        }
        h.core.engine.server_connected("nas");
        if replaced {
            failed_because_changed(&h, id, "lautta://nas/in/export.zip").await;
        } else {
            assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
        }
    }
}

#[tokio::test]
async fn an_open_archive_is_not_looked_at_again_for_every_file_out_of_it() {
    let h = home().await;
    let mem = nas(&h);
    zip_on_the_nas(&h, &mem, "in.zip", &[("a.txt", b"a"), ("b.txt", b"b")], 1_000).await;
    let zip = uri("lautta://nas/in.zip");
    let (id, _hold) = h.core.open_archive(&zip, None).await.unwrap();
    let looks = || mem.calls().iter().filter(|c| *c == "stat in.zip").count();
    let before = looks();
    let sources = ["a.txt", "b.txt"].map(|n| uri(&format!("lautta://{id}/{n}")));
    let out = uri("lautta://user-downloads/");
    let copying = h.core.copy_or_move(OperationKind::Copy, sources.to_vec(), out);
    let Started::Transfer(id) = copying.await.unwrap() else {
        panic!("small copies start at once");
    };
    assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    assert_eq!(looks(), before);
}

#[tokio::test]
async fn a_copy_out_of_an_archive_in_an_archive_goes_on_after_the_next_start() {
    for replaced in [false, true] {
        let h = home().await;
        let mem = nas(&h);
        zip_on_the_nas(&h, &mem, "inner.zip", &[("a.txt", b"a"), ("b.txt", b"b")], 1_000).await;
        let inner = mem.read_file("inner.zip").unwrap();
        zip_on_the_nas(&h, &mem, "outer.zip", &[("inner.zip", &inner)], 1_000).await;
        let (outer, outer_hold) = h
            .core
            .open_archive(&uri("lautta://nas/outer.zip"), None)
            .await
            .unwrap();
        let inner = uri(&format!("lautta://{outer}/inner.zip"));
        let (inner, inner_hold) = h.core.open_archive(&inner, None).await.unwrap();
        mem.add_dir("out");
        let uploading = first_upload(&mem);
        let sources = ["a.txt", "b.txt"].map(|n| uri(&format!("lautta://{inner}/{n}")));
        let out = uri("lautta://nas/out/");
        let copying = h.core.copy_or_move(OperationKind::Copy, sources.to_vec(), out);
        let Started::Transfer(id) = copying.await.unwrap() else {
            panic!("small copies start at once");
        };
        drop((outer_hold, inner_hold));
        let h = closed_and_opened(h, &mem, uploading).await;
        if replaced {
            zip_on_the_nas(&h, &mem, "outer.zip", &[("c.txt", b"c")], 2_000).await;
        }
        let changed = h.core.locations.subscribe();
        h.core.start_transfers(true).await.unwrap();
        if replaced {
            failed_because_changed(&h, id, "lautta://nas/outer.zip").await;
            continue;
        }
        let s = ended(&h.core, id).await;
        assert_eq!((s.state, s.items_done), (TransferState::Completed, 2));
        assert_eq!(mem.read_file("out/b.txt").unwrap(), b"b");
        until_closed(&h, &inner, changed).await;
        assert!(h.core.location(&outer).is_none(), "the outer one closes too");
    }
}

async fn copied_to_the_clipboard_from_nested_archives(
    h: &Home,
    outermost: &str,
    password: Option<Password>,
    depth: usize,
) -> (String, ArchiveHold) {
    let (mut id, hold) = h.core.open_archive(&uri(outermost), password).await.unwrap();
    let mut pages = vec![hold];
    for _ in 1..depth {
        let next = uri(&format!("lautta://{id}/inner.zip"));
        let (inner, hold) = h.core.open_archive(&next, None).await.unwrap();
        pages.push(hold);
        id = inner;
    }
    let clipboard = h.core.hold_archive(&id);
    let changed = h.core.locations.subscribe();
    let outer = Uri::parse(&h.core.location(&id).unwrap().url.unwrap())
        .unwrap()
        .location;
    drop(pages);
    until_closed(h, &outer, changed).await;
    (id, clipboard)
}

async fn pasted_on_the_nas(h: &Home, mem: &MemoryProvider, id: &str) -> TransferId {
    mem.add_dir("out");
    let sources = ["a.txt", "b.txt"].map(|n| uri(&format!("lautta://{id}/{n}")));
    let out = uri("lautta://nas/out/");
    let copying = h.core.copy_or_move(OperationKind::Copy, sources.to_vec(), out);
    let Started::Transfer(copy) = copying.await.unwrap() else {
        panic!("small copies start at once");
    };
    copy
}

async fn nested_zips(h: &Home, mem: &MemoryProvider, depth: usize) -> Vec<u8> {
    zip_on_the_nas(h, mem, "outer.zip", &[("a.txt", b"a"), ("b.txt", b"b")], 1_000).await;
    for _ in 1..depth {
        let inner = mem.read_file("outer.zip").unwrap();
        zip_on_the_nas(h, mem, "outer.zip", &[("inner.zip", &inner)], 1_000).await;
    }
    mem.read_file("outer.zip").unwrap()
}

#[tokio::test]
async fn a_copy_pasted_after_leaving_the_archives_around_it_goes_on_after_the_next_start() {
    for depth in [2, 3] {
        let h = home().await;
        let mem = nas(&h);
        nested_zips(&h, &mem, depth).await;
        let uploading = first_upload(&mem);
        let outermost = "lautta://nas/outer.zip";
        let (inner, clipboard) =
            copied_to_the_clipboard_from_nested_archives(&h, outermost, None, depth).await;
        let id = pasted_on_the_nas(&h, &mem, &inner).await;
        drop(clipboard);
        let h = closed_and_opened(h, &mem, uploading).await;
        h.core.start_transfers(true).await.unwrap();
        let s = ended(&h.core, id).await;
        let failed: Vec<_> = h
            .core
            .engine
            .items(id)
            .unwrap()
            .into_iter()
            .filter_map(|i| i.error)
            .collect();
        assert_eq!(
            (s.state, s.items_done),
            (TransferState::Completed, 2),
            "{depth}: {failed:?}"
        );
        assert_eq!(mem.read_file("out/a.txt").unwrap(), b"a");
        assert_eq!(mem.read_file("out/b.txt").unwrap(), b"b");
    }
}

#[tokio::test]
async fn deleting_an_archive_waits_for_a_copy_out_of_the_one_inside_it() {
    for goes_on in [true, false] {
        let h = home().await;
        let mem = nas(&h);
        nested_zips(&h, &mem, 3).await;
        let outermost = "lautta://nas/outer.zip";
        let (inner, _clipboard) = copied_to_the_clipboard_from_nested_archives(&h, outermost, None, 3).await;

        let first = uri(&format!("lautta://{inner}/a.txt"));
        let preparing = h.core.engine.reading(OperationKind::Copy, &[first]);
        let delete = deleting(&h, outermost).await;
        assert_eq!(state(&h, delete), COPYING);

        let uploading = first_upload(&mem);
        let copy = pasted_on_the_nas(&h, &mem, &inner).await;
        let mut hold = uploading.await.unwrap();
        (&mut hold.reached).await.unwrap();
        preparing.hand_over();
        assert_eq!(state(&h, delete), COPYING);
        h.core.engine.pause(copy).unwrap();
        assert_eq!(state(&h, delete), COPYING);

        if goes_on {
            h.core.engine.resume(copy).unwrap();
            drop(hold);
            assert_eq!(ended(&h.core, copy).await.state, TransferState::Completed);
            assert_eq!(ended(&h.core, delete).await.state, TransferState::Completed);
        } else {
            h.core.engine.cancel(copy).unwrap();
            assert_eq!(ended(&h.core, delete).await.state, TransferState::Failed);
        }
        assert_eq!(mem.exists("outer.zip"), !goes_on);
    }
}

#[tokio::test]
async fn what_failed_out_of_an_archive_is_asked_again_once_the_server_around_it_is_back() {
    for depth in [1, 2] {
        let h = home().await;
        let mem = nas(&h);
        nested_zips(&h, &mem, depth).await;
        let mut place = uri("lautta://nas/outer.zip");
        let mut pages = Vec::new();
        for _ in 0..depth {
            let (id, page) = h.core.open_archive(&place, None).await.unwrap();
            pages.push(page);
            place = uri(&format!("lautta://{id}/inner.zip"));
        }
        let photo = Uri::root(place.location.clone()).join(b"a.txt").unwrap();
        let tries = std::sync::atomic::AtomicU32::new(0);
        let shown = h.core.once_reached(&photo, true, || async {
            match tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Err(Error::kind(ErrorKind::ConnectionLost)),
                _ => Ok(()),
            }
        });
        let returns = async {
            let mut away = h.core.watch_out_of_reach();
            away.wait_for(|list| !list.is_empty()).await.unwrap();
            h.core.server_returned("nas");
        };
        let both = async { tokio::join!(shown, returns).0 };
        let shown = tokio::time::timeout(std::time::Duration::from_secs(10), both).await;
        assert!(matches!(shown, Ok(Ok(()))), "{depth}: {shown:?}");
    }
}

async fn export_on_the_nas(h: &Home, mem: &MemoryProvider, a: &[u8], date: i64) -> usize {
    zip_on_the_nas(h, mem, "outer.zip", &[("a.txt", a), ("b.txt", b"b")], date).await;
    let inner = mem.read_file("outer.zip").unwrap();
    zip_on_the_nas(h, mem, "outer.zip", &[("inner.zip", &inner)], date).await;
    inner.len()
}

#[tokio::test]
async fn an_archive_that_looks_the_same_in_a_replaced_one_is_opened_again() {
    let h = home().await;
    let mem = nas(&h);
    let outer = uri("lautta://nas/outer.zip");
    let mut lengths = Vec::new();
    let mut pages = Vec::new();
    for (a, date) in [(b"old", 1_000), (b"new", 2_000)] {
        lengths.push(export_on_the_nas(&h, &mem, a, date).await);
        let (id, page) = h.core.open_archive(&outer, None).await.unwrap();
        pages.push(page);
        let inner = uri(&format!("lautta://{id}/inner.zip"));
        let (id, page) = h.core.open_archive(&inner, None).await.unwrap();
        pages.push(page);
        let provider = h.core.provider(&id).unwrap();
        let shown = provider
            .open_read(&VPath::parse(b"a.txt").unwrap(), Lane::Interactive)
            .await
            .unwrap()
            .read_at(0, 10)
            .await
            .unwrap();
        assert_eq!(shown, a);
    }
    assert_eq!(lengths[0], lengths[1], "the inner ones look the same");
}

#[tokio::test]
async fn a_copy_never_goes_on_from_an_archive_that_looks_the_same_in_a_replaced_one() {
    let h = home().await;
    let mem = nas(&h);
    let before = export_on_the_nas(&h, &mem, b"old", 1_000).await;
    let uploading = first_upload(&mem);
    let outermost = "lautta://nas/outer.zip";
    let (inner, clipboard) = copied_to_the_clipboard_from_nested_archives(&h, outermost, None, 2).await;
    let id = pasted_on_the_nas(&h, &mem, &inner).await;
    drop(clipboard);
    let h = closed_and_opened(h, &mem, uploading).await;
    let after = export_on_the_nas(&h, &mem, b"new", 2_000).await;
    assert_eq!(before, after, "the inner ones look the same");
    let (outer, _page) = h.core.open_archive(&uri(outermost), None).await.unwrap();
    let shown = uri(&format!("lautta://{outer}/inner.zip"));
    let (_, _inner_page) = h.core.open_archive(&shown, None).await.unwrap();
    h.core.start_transfers(true).await.unwrap();
    failed_because_changed(&h, id, outermost).await;
    assert_ne!(mem.read_file("out/a.txt").as_deref(), Some(b"new".as_slice()));
}

#[tokio::test]
async fn a_copy_out_of_an_archive_in_a_locked_one_goes_on_once_that_is_unlocked() {
    let h = home().await;
    let mem = nas(&h);
    let inner = nested_zips(&h, &mem, 1).await;
    write(&h.root.join("Documents/inner.zip"), &inner);
    let sources = [uri("lautta://user-documents/inner.zip")];
    let made = uri("lautta://user-downloads/");
    let locked = compressed(&h.core, &sources, &made, "locked", ArchiveKind::Zip, pw("pw"));
    locked.await.unwrap();
    mem.add_file(
        "locked.zip",
        &std::fs::read(h.root.join("Downloads/locked.zip")).unwrap(),
        0,
    );

    let zip = uri("lautta://nas/locked.zip");
    let uploading = first_upload(&mem);
    let outermost = "lautta://nas/locked.zip";
    let (inner, clipboard) = copied_to_the_clipboard_from_nested_archives(&h, outermost, pw("pw"), 2).await;
    let id = pasted_on_the_nas(&h, &mem, &inner).await;
    drop(clipboard);
    let h = closed_and_opened(h, &mem, uploading).await;
    h.core.start_transfers(true).await.unwrap();
    assert_eq!(ended(&h.core, id).await.state, TransferState::Failed);
    let items = h.core.engine.items(id).unwrap().into_iter();
    let blamed: Vec<_> = items
        .filter_map(|i| Some((split_error(&i.error?).0, i.unreadable)))
        .collect();
    assert!(
        blamed.contains(&("PasswordRequired".to_owned(), Some(zip.clone()))),
        "{blamed:?}"
    );

    let (locked, page) = h.core.open_archive(&zip, pw("pw")).await.unwrap();
    let changed = h.core.locations.subscribe();
    drop(page);
    h.core.engine.retry_failed(id).unwrap();
    assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    until_closed(&h, &locked, changed).await;
    assert_eq!(mem.read_file("out/a.txt").unwrap(), b"a");
    assert_eq!(mem.read_file("out/b.txt").unwrap(), b"b");
}

#[tokio::test]
async fn an_extract_cut_off_by_closing_lautta_goes_on_after_the_next_start() {
    let h = home().await;
    let mem = nas(&h);
    plain_zip(&h).await;
    let bytes = std::fs::read(h.root.join("Documents/plain.zip")).unwrap();
    mem.add_file("in/plain.zip", &bytes, 0);

    let (h, id) = extract_cut_off_by_closing(h, &mem, "in/plain.zip").await;
    let changed = h.core.locations.subscribe();
    let s = ended(&h.core, id).await;
    let errors: Vec<_> = h
        .core
        .engine
        .items(id)
        .unwrap()
        .into_iter()
        .map(|i| i.error)
        .collect();
    assert_eq!(s.state, TransferState::Completed, "{errors:?}");
    assert_eq!(mem.read_file("in/src/a.txt").unwrap(), b"alpha");
    let opened = h.core.engine.first_item(id).unwrap().src.location;
    until_closed(&h, &opened, changed).await;
}

#[tokio::test]
async fn a_locked_extract_cut_off_by_closing_goes_on_once_its_archive_is_unlocked() {
    let h = home().await;
    let mem = nas(&h);
    locked_zip(&h, "pw").await;
    let bytes = std::fs::read(h.root.join("Documents/locked.zip")).unwrap();
    mem.add_file("in/locked.zip", &bytes, 0);

    let (h, id) = extract_cut_off_by_closing(h, &mem, "in/locked.zip").await;
    assert_eq!(ended(&h.core, id).await.state, TransferState::Failed);
    let zip = uri("lautta://nas/in/locked.zip");
    let blamed = h
        .core
        .engine
        .items(id)
        .unwrap()
        .into_iter()
        .filter_map(|i| i.unreadable);
    assert!(blamed.into_iter().any(|uri| uri == zip));

    drop(h.core.open_archive(&zip, pw("pw")).await.unwrap());
    h.core.engine.retry_failed(id).unwrap();
    assert_eq!(ended(&h.core, id).await.state, TransferState::Completed);
    assert_eq!(mem.read_file("in/src/a.txt").unwrap(), b"alpha");
    assert_eq!(mem.read_file("in/src/b.txt").unwrap(), b"beta");
}
