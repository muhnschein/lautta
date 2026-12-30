// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod wait;

use lautta_core::app_archives::ArchiveHold;
use lautta_core::db::Db;
use lautta_core::entry::Entry;
use lautta_core::entry::{cap, Capabilities, Kind};
use lautta_core::error::{Error, ErrorKind};
use lautta_core::num::Num as _;
use lautta_core::ops::{ConflictChoice, OperationKind, Plan, PlanItem, PlanTotals};
use lautta_core::provider::local::{new_io_semaphore, LocalProvider, IO_PERMITS};
use lautta_core::provider::memory::MemoryProvider;
use lautta_core::provider::{
    AttributeChanges, CopyOptions, Lane, ProgressSink, Provider, ProviderResolver, ReadHandle, ReadOptions,
    RenameMode, SpaceInfo, StaticResolver, WriteOptions,
};
use lautta_core::room::{Need, Room, PHONE};
use lautta_core::sys::VfsInfo;
use lautta_core::transfer::exec::temp_name_for;
use lautta_core::transfer::{
    ArchiveOpener, ArchiveSource, Check, Engine, EngineConfig, EngineDeps, ItemState, LeftoverKeeper,
    ManualClock, MoveListener, Store, TransferEvent, TransferId, TransferOptions, TransferState,
    TransferSummary, TrashWatch, Trasher, WaitReason,
};
use lautta_core::Result;
use lautta_core::{Uri, VPath};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LOCAL: &str = "user-documents";
const REMOTE: &str = "nv-srv";

fn vp(s: &str) -> VPath {
    VPath::parse(s.as_bytes()).unwrap()
}

fn item(sl: &str, src: &str, dl: &str, dst: &str, kind: Kind, size: u64) -> PlanItem {
    PlanItem {
        src: Uri::new(sl, vp(src)),
        dst: Uri::new(dl, vp(dst)),
        kind,
        size: Some(size),
        mtime_ms: Some(1_000),
        mode: None,
        link_target: None,
        conflict: None,
        proposed_name: None,
        resolution: None,
        keep_source: false,
        failure: None,
    }
}

fn plan(kind: OperationKind, dest: &str, items: Vec<PlanItem>) -> Plan {
    Plan {
        kind,
        destination: Uri::root(dest),
        items,
        totals: PlanTotals::default(),
        needs_summary: false,
        hold: lautta_core::ops::PlanHold::default(),
    }
}

struct Rig {
    engine: Engine,
    db: Db,
    local: MemoryProvider,
    remote: MemoryProvider,
    clock: Arc<ManualClock>,
}

fn config() -> EngineConfig {
    EngineConfig {
        backoff_base: Duration::from_millis(1),
        ..EngineConfig::default()
    }
}

fn rig() -> Rig {
    rig_on(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
    )
}

fn rig_cfg(cfg: EngineConfig) -> Rig {
    rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        cfg,
        None,
    )
}

fn rig_on(db: Db, local: MemoryProvider, remote: MemoryProvider) -> Rig {
    rig_with(db, local, remote, config(), None)
}

fn rig_with(
    db: Db,
    local: MemoryProvider,
    remote: MemoryProvider,
    cfg: EngineConfig,
    trasher: Option<Arc<dyn Trasher>>,
) -> Rig {
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(local.clone()))
        .with(REMOTE, Arc::new(remote.clone()));
    let clock = ManualClock::new(1_700_000_000_000);
    let mut deps = EngineDeps::new(db.clone(), Arc::new(resolver));
    deps.clock = Arc::<ManualClock>::clone(&clock);
    deps.trasher = trasher;
    Rig {
        engine: Engine::new(deps, cfg),
        db,
        local,
        remote,
        clock,
    }
}

async fn begin(r: &Rig, p: Plan) -> TransferId {
    r.engine.add(p, "", TransferOptions::default()).await.unwrap()
}

async fn settled(e: &Engine, id: TransferId) -> TransferSummary {
    tokio::time::timeout(Duration::from_secs(10), e.wait_for(id, |s| s.state.is_finished()))
        .await
        .expect("transfer finishes")
        .unwrap()
}

async fn in_state(e: &Engine, id: TransferId, state: TransferState) -> TransferSummary {
    tokio::time::timeout(Duration::from_secs(10), e.wait_for(id, |s| s.state == state))
        .await
        .unwrap_or_else(|_| panic!("transfer never reached {state:?}: {:?}", e.get(id)))
        .unwrap()
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<TransferEvent>) -> Vec<TransferEvent> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

fn copy_one(name: &str) -> Plan {
    plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, name, REMOTE, name, Kind::File, 5)],
    )
}

#[tokio::test]
async fn copies_a_tree_between_locations() {
    let r = rig();
    r.local.add_file("Photos/a.jpg", b"aaaaa", 1_000);
    r.local.add_file("Photos/sub/b.jpg", b"bbbbbbbb", 2_000);
    r.local.add_symlink("Photos/link", "a.jpg");
    let items = vec![
        item(LOCAL, "Photos", REMOTE, "Photos", Kind::Dir, 0),
        item(LOCAL, "Photos/a.jpg", REMOTE, "Photos/a.jpg", Kind::File, 5),
        item(LOCAL, "Photos/sub", REMOTE, "Photos/sub", Kind::Dir, 0),
        item(
            LOCAL,
            "Photos/sub/b.jpg",
            REMOTE,
            "Photos/sub/b.jpg",
            Kind::File,
            8,
        ),
        {
            let mut l = item(LOCAL, "Photos/link", REMOTE, "Photos/link", Kind::Symlink, 0);
            l.link_target = Some(b"a.jpg".to_vec());
            l
        },
    ];
    let mut rx = r.engine.subscribe();
    let id = r
        .engine
        .add(
            plan(OperationKind::Copy, REMOTE, items),
            "Copy Photos",
            TransferOptions::default(),
        )
        .await
        .unwrap();
    assert!(r.engine.is_busy());
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed);
    assert_eq!((s.items_total, s.items_done, s.items_failed), (5, 5, 0));
    assert_eq!((s.bytes_total, s.bytes_done), (13, 13));
    assert_eq!(s.title, "Copy Photos");
    assert!(s.finished_ms.is_some());
    assert_eq!(r.remote.read_file("Photos/a.jpg").unwrap(), b"aaaaa");
    assert_eq!(r.remote.read_file("Photos/sub/b.jpg").unwrap(), b"bbbbbbbb");
    assert!(r.remote.exists("Photos/link"));
    assert!(r.local.exists("Photos/a.jpg"), "a copy keeps the source");
    assert!(
        !r.remote.paths().iter().any(|p| p.contains(".lautta-")),
        "no temporary names left: {:?}",
        r.remote.paths()
    );
    assert!(!r.engine.is_busy());
    let events = drain(&mut rx);
    assert!(events.contains(&TransferEvent::Added(id)));
    assert!(events.contains(&TransferEvent::Finished(id)));
    let busy: Vec<bool> = events
        .iter()
        .filter_map(|e| match e {
            TransferEvent::Busy(b) => Some(*b),
            _ => None,
        })
        .collect();
    assert_eq!(busy, vec![true, false], "KeepAlive follows activity");
}

#[tokio::test]
async fn move_across_locations_verifies_then_removes_sources_and_folders() {
    let r = rig();
    r.local.add_file("d/f1", b"11111", 1);
    r.local.add_file("d/e/f2", b"22", 1);
    let items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/f1", REMOTE, "d/f1", Kind::File, 5),
        item(LOCAL, "d/e", REMOTE, "d/e", Kind::Dir, 0),
        item(LOCAL, "d/e/f2", REMOTE, "d/e/f2", Kind::File, 2),
    ];
    let id = begin(&r, plan(OperationKind::Move, REMOTE, items)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    assert_eq!(r.remote.read_file("d/e/f2").unwrap(), b"22");
    assert!(
        r.local.paths().is_empty(),
        "sources and folders gone: {:?}",
        r.local.paths()
    );
    let sums = r
        .local
        .calls()
        .iter()
        .filter(|c| c.starts_with("checksum"))
        .count();
    assert_eq!(sums, 2, "every moved file was verified first");
}

#[tokio::test]
async fn a_transfer_tells_the_weakest_check_its_files_got() {
    let r = rig();
    for name in ["a", "b", "c"] {
        r.local.add_file(name, b"data", 1);
    }
    let one = |name: &str| item(LOCAL, name, REMOTE, name, Kind::File, 4);
    let id = begin(&r, plan(OperationKind::Move, REMOTE, vec![one("a")])).await;
    settled(&r.engine, id).await;
    assert_eq!(r.engine.weakest_check(id).map(Check::name), Some("checksum"));

    let unsupported = Error::kind(ErrorKind::Unsupported);
    r.local.fail_next("checksum", "c", unsupported);
    let id = begin(&r, plan(OperationKind::Move, REMOTE, vec![one("b"), one("c")])).await;
    settled(&r.engine, id).await;
    assert_eq!(
        r.engine.weakest_check(id).map(Check::name),
        Some("size"),
        "one was not read again"
    );

    let renamed = item(REMOTE, "a", REMOTE, "d", Kind::File, 4);
    let id = begin(&r, plan(OperationKind::Move, REMOTE, vec![renamed])).await;
    settled(&r.engine, id).await;
    assert_eq!(
        r.engine.weakest_check(id).map(Check::name),
        None,
        "nothing was copied"
    );

    let moved = item(REMOTE, "b", REMOTE, "e", Kind::File, 4);
    let crossing = Error::kind(ErrorKind::CrossesDevice);
    r.remote.fail_next("rename", "b", crossing);
    let id = begin(&r, plan(OperationKind::Move, REMOTE, vec![moved])).await;
    settled(&r.engine, id).await;
    assert_eq!(r.remote.read_file("e").unwrap(), b"data");
    assert_eq!(
        r.engine.weakest_check(id).map(Check::name),
        Some("checksum"),
        "to another disk"
    );
}

#[derive(Default)]
struct MovesSeen(Mutex<Vec<(String, String)>>);

impl MoveListener for MovesSeen {
    fn moved(&self, from: &Uri, to: &Uri) {
        self.0.lock().unwrap().push((from.to_string(), to.to_string()));
    }
    fn deleted(&self, _: &Uri) {}
}

fn rig_seeing_moves() -> (Rig, Arc<MovesSeen>) {
    let local = MemoryProvider::default();
    let remote = MemoryProvider::default();
    let db = Db::open_in_memory().unwrap();
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(local.clone()))
        .with(REMOTE, Arc::new(remote.clone()));
    let clock = ManualClock::new(1_700_000_000_000);
    let seen = Arc::new(MovesSeen::default());
    let mut deps = EngineDeps::new(db.clone(), Arc::new(resolver));
    deps.clock = Arc::<ManualClock>::clone(&clock);
    deps.moves = Some(Arc::<MovesSeen>::clone(&seen));
    let rig = Rig {
        engine: Engine::new(deps, config()),
        db,
        local,
        remote,
        clock,
    };
    (rig, seen)
}

fn folder_move_across(r: &Rig, files: &[&str]) -> Plan {
    let mut items = vec![item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0)];
    for f in files {
        r.local.add_file(&format!("d/{f}"), b"12345", 1);
        let path = format!("d/{f}");
        items.push(item(LOCAL, &path, REMOTE, &path, Kind::File, 5));
    }
    plan(OperationKind::Move, REMOTE, items)
}

#[tokio::test]
async fn a_folder_moved_across_places_is_reported_after_its_files_once_its_source_is_gone() {
    let (r, seen) = rig_seeing_moves();
    let id = begin(&r, folder_move_across(&r, &["f"])).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert!(r.local.paths().is_empty());
    let src = |p: &str| Uri::new(LOCAL, vp(p)).to_string();
    let dst = |p: &str| Uri::new(REMOTE, vp(p)).to_string();
    assert_eq!(
        *seen.0.lock().unwrap(),
        [(src("d/f"), dst("d/f")), (src("d"), dst("d"))]
    );
}

#[tokio::test]
async fn a_folder_move_with_a_file_that_failed_reports_only_what_moved() {
    let (r, seen) = rig_seeing_moves();
    let plan = folder_move_across(&r, &["a", "b"]);
    r.local
        .fail_next("stat", "d/b", Error::kind(ErrorKind::PermissionDenied));
    let id = begin(&r, plan).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert!(r.local.exists("d/b"));
    assert_eq!(
        *seen.0.lock().unwrap(),
        [(
            Uri::new(LOCAL, vp("d/a")).to_string(),
            Uri::new(REMOTE, vp("d/a")).to_string()
        )]
    );
}

fn reported(seen: &MovesSeen) -> Vec<String> {
    seen.0
        .lock()
        .unwrap()
        .iter()
        .map(|(from, to)| format!("{from} -> {to}"))
        .collect()
}

fn across(p: &str) -> String {
    format!("{} -> {}", Uri::new(LOCAL, vp(p)), Uri::new(REMOTE, vp(p)))
}

#[tokio::test]
async fn a_file_a_move_only_copies_is_not_reported_as_moved() {
    let (r, seen) = rig_seeing_moves();
    let mut plan = folder_move_across(&r, &["a", "kept"]);
    plan.items[2].keep_source = true;
    let id = begin(&r, plan).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert!(r.local.exists("d/kept"));
    assert_eq!(r.remote.read_file("d/kept").unwrap(), b"12345");
    assert_eq!(reported(&seen), [across("d/a")]);
}

#[tokio::test]
async fn a_folder_move_retried_after_a_failed_file_reports_the_folder_last() {
    let (r, seen) = rig_seeing_moves();
    let plan = folder_move_across(&r, &["a", "b"]);
    r.local
        .fail_next("stat", "d/b", Error::kind(ErrorKind::PermissionDenied));
    let id = begin(&r, plan).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    r.engine.retry_failed(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert!(r.local.paths().is_empty());
    assert_eq!(reported(&seen), [across("d/a"), across("d/b"), across("d")]);
}

#[tokio::test]
async fn a_move_keeps_a_folder_that_still_holds_something() {
    let r = rig();
    r.local.add_file("d/f1", b"11111", 1);
    r.local.add_file("d/other", b"x", 1);
    let items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/f1", REMOTE, "d/f1", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Move, REMOTE, items)).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.local.paths(), vec!["d", "d/other"]);
}

#[tokio::test]
async fn a_move_keeps_an_empty_folder_it_could_not_make_at_the_destination() {
    let r = rig();
    r.local.add_dir("d");
    r.remote
        .fail_next("make_dir", "d", Error::kind(ErrorKind::PermissionDenied));
    let p = plan(
        OperationKind::Move,
        REMOTE,
        vec![item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0)],
    );
    let id = begin(&r, p).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert!(r.local.exists("d"));
}

#[tokio::test]
async fn a_moved_folder_left_empty_by_a_vanished_file_is_removed() {
    let r = rig();
    r.local.add_dir("d");
    let items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/gone", REMOTE, "d/gone", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Move, REMOTE, items)).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert!(r.remote.exists("d"));
    assert!(!r.local.exists("d"));
}

#[tokio::test]
async fn moving_a_followed_folder_link_removes_the_link_and_keeps_what_it_points_to() {
    use lautta_core::ops::plan::{PlanOptions, Planner};
    let local = MemoryProvider::default().rooted_at("/home/u");
    local.add_symlink("Documents/photos", "../Pictures");
    local.add_file("Pictures/me.jpg", b"12345", 1);
    let r = rig_on(Db::open_in_memory().unwrap(), local, MemoryProvider::default());
    r.remote.add_dir("d");
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(r.local.clone()))
        .with(REMOTE, Arc::new(r.remote.clone()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let p = Planner::plan(
        OperationKind::Move,
        vec![Uri::new(LOCAL, vp("Documents/photos"))],
        Uri::new(REMOTE, vp("d")),
        &resolver,
        &PlanOptions::default(),
        &cancel,
        &|_| {},
    )
    .await
    .unwrap();
    let id = begin(&r, p).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("d/photos/me.jpg").unwrap(), b"12345");
    assert_eq!(r.local.read_file("Pictures/me.jpg").unwrap(), b"12345");
    assert!(!r.local.exists("Documents/photos"));
}

#[tokio::test]
async fn moving_a_followed_folder_link_keeps_the_link_while_a_file_behind_it_failed() {
    use lautta_core::ops::plan::{PlanOptions, Planner};
    let local = MemoryProvider::default().rooted_at("/home/u");
    local.add_symlink("Documents/photos", "../Pictures");
    local.add_file("Pictures/me.jpg", b"12345", 1);
    local.add_file("Pictures/you.jpg", b"678", 1);
    let r = rig_on(Db::open_in_memory().unwrap(), local, MemoryProvider::default());
    r.remote.add_dir("d");
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(r.local.clone()))
        .with(REMOTE, Arc::new(r.remote.clone()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let p = Planner::plan(
        OperationKind::Move,
        vec![Uri::new(LOCAL, vp("Documents/photos"))],
        Uri::new(REMOTE, vp("d")),
        &resolver,
        &PlanOptions::default(),
        &cancel,
        &|_| {},
    )
    .await
    .unwrap();
    r.local.fail_next(
        "download_into",
        "Pictures/you.jpg",
        Error::kind(ErrorKind::PermissionDenied),
    );
    let id = begin(&r, p).await;
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_failed), (TransferState::Failed, 1));
    assert_eq!(r.remote.read_file("d/photos/me.jpg").unwrap(), b"12345");
    assert_eq!(r.local.read_file("Pictures/you.jpg").unwrap(), b"678");
    assert!(r.local.exists("Documents/photos"));
}

#[tokio::test]
async fn same_location_folder_move_is_a_single_rename() {
    let r = rig();
    r.local.add_file("d/f1", b"11111", 1);
    r.local.add_dir("target");
    let items = vec![
        item(LOCAL, "d", LOCAL, "target/d", Kind::Dir, 0),
        item(LOCAL, "d/f1", LOCAL, "target/d/f1", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Move, LOCAL, items)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_done), (TransferState::Completed, 2));
    assert_eq!(r.local.read_file("target/d/f1").unwrap(), b"11111");
    assert!(!r.local.exists("d"));
    let calls = r.local.calls();
    assert!(!calls.iter().any(|c| c.starts_with("upload_from")), "{calls:?}");
}

#[tokio::test]
async fn a_folder_move_whose_rename_crosses_devices_moves_its_children_planned_or_not() {
    for planned in [true, false] {
        let r = rig();
        r.local.add_file("d/f1", b"11111", 1);
        r.local.add_dir("target");
        r.local
            .fail_next("rename", "d", Error::kind(ErrorKind::CrossesDevice));
        let mut items = vec![item(LOCAL, "d", LOCAL, "target/d", Kind::Dir, 0)];
        if planned {
            items.push(item(LOCAL, "d/f1", LOCAL, "target/d/f1", Kind::File, 5));
        }
        let id = begin(&r, plan(OperationKind::Move, LOCAL, items)).await;
        let s = settled(&r.engine, id).await;
        assert_eq!((s.state, s.items_done), (TransferState::Completed, 2));
        assert_eq!(r.local.read_file("target/d/f1").unwrap(), b"11111");
        assert!(!r.local.exists("d"));
    }
}

#[tokio::test]
async fn a_folder_move_that_is_refused_fails_and_copies_nothing() {
    let r = rig();
    r.local.add_file("d/f1", b"11111", 1);
    r.local.add_dir("target");
    r.local
        .fail_next("rename", "d", Error::kind(ErrorKind::PermissionDenied));
    let folder = item(LOCAL, "d", LOCAL, "target/d", Kind::Dir, 0);
    let id = begin(&r, plan(OperationKind::Move, LOCAL, vec![folder])).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert_eq!(errors(&r, id).len(), 1);
    assert!(errors(&r, id)[0].starts_with("PermissionDenied"));
    assert_eq!(r.local.read_file("d/f1").unwrap(), b"11111");
    assert!(!r.local.exists("target/d"));
}

fn two_folders_for_another_disk(server: &MemoryProvider) -> Plan {
    server.add_file("films/a.mkv", b"aaaa", 1);
    server.add_file("films/old/b.mkv", b"bb", 1);
    server.add_file("songs/c.mp3", b"c", 1);
    server.add_dir("video");
    for refused in ["films", "films/a.mkv", "films/old", "films/old/b.mkv", "songs"] {
        server.fail_next("rename", refused, Error::kind(ErrorKind::ProtocolError));
    }
    let folders = ["films", "songs"].map(|n| item(REMOTE, n, REMOTE, &format!("video/{n}"), Kind::Dir, 0));
    plan(OperationKind::Move, REMOTE, folders.to_vec())
}

#[tokio::test]
async fn folders_go_to_another_disk_of_the_same_server() {
    let r = rig();
    let id = begin(&r, two_folders_for_another_disk(&r.remote)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r.engine.items(id));
    assert_eq!((s.items_total, s.items_done, s.bytes_done), (6, 6, 7));
    assert_eq!(r.remote.read_file("video/films/a.mkv").unwrap(), b"aaaa");
    assert_eq!(r.remote.read_file("video/films/old/b.mkv").unwrap(), b"bb");
    assert_eq!(r.remote.read_file("video/songs/c.mp3").unwrap(), b"c");
    assert!(!r.remote.exists("films") && !r.remote.exists("songs"));
    let changed = r.engine.items_since(id, 1).unwrap().items;
    assert_eq!(changed.len(), 6, "every row is news to an open page");
}

#[tokio::test]
async fn a_folder_on_its_way_to_another_disk_goes_on_after_the_app_was_closed() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    let copying = r.remote.hold_next("server_copy", "films/a.mkv");
    let id = begin(&r, two_folders_for_another_disk(&r.remote)).await;
    reached(copying.reached).await;
    r.engine.halt();
    r.engine.flush().await;
    let r = rig_on(db, r.local, r.remote);
    r.engine.load(true).await.unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r.engine.items(id));
    assert_eq!((s.items_total, s.items_done), (6, 6));
    assert_eq!(r.remote.read_file("video/films/a.mkv").unwrap(), b"aaaa");
    assert!(!r.remote.exists("films") && !r.remote.exists("songs"));
}

#[tokio::test]
async fn a_file_that_stays_behind_on_the_other_disk_can_be_tried_again() {
    let r = rig();
    r.remote.fail_next(
        "server_copy",
        "films/a.mkv",
        Error::kind(ErrorKind::PermissionDenied),
    );
    let id = begin(&r, two_folders_for_another_disk(&r.remote)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_failed), (TransferState::Failed, 1));
    assert!(r.remote.exists("films/a.mkv"));
    r.engine.retry_failed(id).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_done), (TransferState::Completed, 6));
    assert_eq!(r.remote.read_file("video/films/a.mkv").unwrap(), b"aaaa");
}

#[tokio::test(start_paused = true)]
async fn transient_errors_back_off_one_two_four_seconds() {
    let cfg = EngineConfig::default();
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        cfg,
        None,
    );
    r.local.add_file("f", b"hello", 1);
    for _ in 0..3 {
        r.local.fail_next("stat", "f", Error::kind(ErrorKind::TimedOut));
    }
    let start = tokio::time::Instant::now();
    let id = begin(&r, copy_one("f")).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed);
    let waited = start.elapsed();
    assert!(
        waited >= Duration::from_secs(7) && waited < Duration::from_secs(8),
        "1 + 2 + 4 s of backoff, got {waited:?}"
    );
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn a_failing_item_does_not_stop_the_rest_and_can_be_retried() {
    let r = rig();
    r.local.add_file("good", b"12345", 1);
    r.local.add_file("bad", b"12345", 1);
    for _ in 0..4 {
        r.local.fail_next("stat", "bad", Error::kind(ErrorKind::TimedOut));
    }
    let items = vec![
        item(LOCAL, "bad", REMOTE, "bad", Kind::File, 5),
        item(LOCAL, "good", REMOTE, "good", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Failed);
    assert_eq!((s.items_done, s.items_failed), (1, 1), "completed with 1 failure");
    assert_eq!(s.error.as_deref(), Some("1 items failed"));
    assert!(r.remote.exists("good") && !r.remote.exists("bad"));
    let items = r.engine.items(id).unwrap();
    assert_eq!(items[0].state, ItemState::Failed);
    assert!(items[0].error.as_deref().unwrap().contains("TimedOut"));

    let stats_of_good = || r.local.calls().iter().filter(|c| *c == "stat good").count();
    let before = stats_of_good();
    assert!(before > 0);
    r.engine.retry_failed(id).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    assert_eq!((s.items_done, s.items_failed), (2, 0));
    assert_eq!(s.error, None);
    assert_eq!(stats_of_good(), before, "only the failed item ran again");
    assert_eq!(r.remote.read_file("bad").unwrap(), b"12345");
}

#[tokio::test]
async fn permanent_errors_fail_at_once_and_remove_the_partial_file() {
    let r = rig();
    r.local.add_file("f", b"12345", 1);
    r.local
        .fail_next("download_into", "f", Error::kind(ErrorKind::PermissionDenied));
    let id = begin(&r, copy_one("f")).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Failed);
    let downloads = r
        .local
        .calls()
        .iter()
        .filter(|c| c.starts_with("download_into"))
        .count();
    assert_eq!(downloads, 1, "not retried");
    assert!(r.remote.paths().is_empty());
}

#[tokio::test]
async fn only_a_finished_file_counts_all_its_bytes_as_written() {
    let r = rig();
    r.local.add_file("a", b"12345", 1);
    r.local.add_file("b", b"12345", 1);
    r.local
        .fail_next("stat", "b", Error::kind(ErrorKind::PermissionDenied));
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "a", REMOTE, "a", Kind::File, 5),
            item(LOCAL, "b", REMOTE, "b", Kind::File, 5),
        ],
    );
    let id = begin(&r, p).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    let committed: Vec<(ItemState, u64)> = r
        .engine
        .items(id)
        .unwrap()
        .iter()
        .map(|i| (i.state, i.committed))
        .collect();
    assert_eq!(committed, [(ItemState::Done, 5), (ItemState::Failed, 0)]);
}

#[tokio::test]
async fn a_lost_bridge_makes_the_transfer_wait_and_resume_by_itself() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    for _ in 0..4 {
        r.local
            .fail_next("stat", "f", Error::kind(ErrorKind::ConnectionLost));
    }
    let id = begin(&r, copy_one("f")).await;
    let s = in_state(&r.engine, id, TransferState::Waiting(WaitReason::Bridge)).await;
    assert_eq!(s.items_failed, 0, "waiting is not failing");
    assert!(!r.remote.exists("f"));
    r.engine.bridge_available(false);
    r.engine.bridge_available(true);
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn a_server_outage_longer_than_the_retries_resumes_by_itself() {
    for kind in [ErrorKind::NetworkUnreachable, ErrorKind::ConnectionLost] {
        let cfg = EngineConfig {
            wait_retry: Duration::from_millis(20),
            ..config()
        };
        let r = rig_cfg(cfg);
        r.local.add_file("f", b"hello", 1);
        for _ in 0..9 {
            r.local.fail_next("stat", "f", Error::kind(kind));
        }
        let id = begin(&r, copy_one("f")).await;
        let s = settled(&r.engine, id).await;
        assert_eq!(s.state, TransferState::Completed, "{kind:?}");
        assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
        let stats = r.local.calls().iter().filter(|c| *c == "stat f").count();
        assert!(stats >= 10, "{kind:?}: retried after waiting, {stats} stats");
    }
}

#[tokio::test]
async fn a_transfer_stays_waiting_for_a_while_when_the_network_goes_down_meanwhile() {
    let cfg = EngineConfig {
        wait_retry: Duration::from_secs(1),
        ..config()
    };
    let r = rig_cfg(cfg);
    r.local.add_file("f", b"hello", 1);
    for _ in 0..4 {
        r.local
            .fail_next("stat", "f", Error::kind(ErrorKind::NetworkUnreachable));
    }
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Network)).await;
    r.engine.network_available(false);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Network)
    );
    r.engine.network_available(true);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
}

#[tokio::test(start_paused = true)]
async fn a_finished_item_starts_the_waits_over() {
    let cfg = EngineConfig {
        wait_retry: Duration::from_millis(100),
        ..config()
    };
    let r = rig_cfg(cfg);
    r.local.add_dir("d");
    r.local.add_file("d/f", b"hello", 1);
    for _ in 0..4 {
        r.remote
            .fail_next("make_dir", "d", Error::kind(ErrorKind::NetworkUnreachable));
        r.local
            .fail_next("stat", "d/f", Error::kind(ErrorKind::NetworkUnreachable));
    }
    let started = tokio::time::Instant::now();
    let id = begin(
        &r,
        plan(
            OperationKind::Copy,
            REMOTE,
            vec![
                item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
                item(LOCAL, "d/f", REMOTE, "d/f", Kind::File, 5),
            ],
        ),
    )
    .await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(200) && took < Duration::from_millis(250),
        "two waits of the first length and the retries: {took:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_wait_cut_short_by_the_bridge_leaves_the_next_wait_its_full_length() {
    let cfg = EngineConfig {
        wait_retry: Duration::from_millis(100),
        ..config()
    };
    let r = rig_cfg(cfg);
    r.local.add_file("f", b"hello", 1);
    for _ in 0..8 {
        r.local
            .fail_next("stat", "f", Error::kind(ErrorKind::NetworkUnreachable));
    }
    let started = tokio::time::Instant::now();
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Network)).await;
    r.engine.bridge_available(true);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(200),
        "the first wait's timer must not end the second: {took:?}"
    );
}

fn time_out(p: &MemoryProvider, op: &str, path: &str, times: usize) {
    for _ in 0..times {
        p.fail_next(op, path, Error::kind(ErrorKind::TimedOut));
    }
}

async fn settled_hours_later(e: &Engine, id: TransferId) -> TransferState {
    let finished = e.wait_for(id, |s| s.state.is_finished());
    let s = tokio::time::timeout(Duration::from_hours(3), finished).await;
    s.expect("transfer finishes").unwrap().state
}

fn waiting_config() -> EngineConfig {
    EngineConfig {
        backoff_base: Duration::from_secs(1),
        wait_retry: Duration::from_secs(15),
        wait_retry_max: Duration::from_mins(5),
        ..EngineConfig::default()
    }
}

#[tokio::test(start_paused = true)]
async fn an_upload_waits_when_the_server_stops_answering_and_tries_once_per_wait() {
    let r = rig_cfg(waiting_config());
    r.local.add_file("f", b"hello", 1);
    time_out(&r.remote, "stat", "f", 5);
    time_out(&r.remote, "stat", "", 2);
    let started = tokio::time::Instant::now();
    let id = begin(&r, copy_one("f")).await;
    let s = in_state(&r.engine, id, TransferState::Waiting(WaitReason::Network)).await;
    assert_eq!(s.items_failed, 0);
    assert_eq!(settled_hours_later(&r.engine, id).await, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
    assert_eq!(
        started.elapsed().as_secs(),
        1 + 2 + 4 + 15 + 30,
        "one round of retries, then a single try per wait"
    );
}

#[tokio::test(start_paused = true)]
async fn a_download_waits_when_the_server_stops_answering_and_keeps_its_part() {
    let r = rig_cfg(waiting_config());
    r.remote.add_file("f", b"hello", 1);
    time_out(&r.remote, "stat", "f", 4);
    time_out(&r.remote, "stat", "", 1);
    let download = plan(
        OperationKind::Copy,
        LOCAL,
        vec![item(REMOTE, "f", LOCAL, "f", Kind::File, 5)],
    );
    let id = begin(&r, download).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Network)).await;
    let part = format!("remove_file {}", part_name("f", id, 0));
    assert!(!r.local.calls().contains(&part));
    assert_eq!(settled_hours_later(&r.engine, id).await, TransferState::Completed);
}

#[tokio::test(start_paused = true)]
async fn a_step_that_times_out_on_a_server_that_answers_fails_after_the_retries() {
    let r = rig_cfg(waiting_config());
    r.local.add_file("f", b"hello", 1);
    time_out(&r.remote, "stat", "f", 4);
    let id = begin(&r, copy_one("f")).await;
    assert_eq!(settled_hours_later(&r.engine, id).await, TransferState::Failed);
    let asked = r.remote.calls().iter().filter(|c| *c == "stat ").count();
    assert_eq!(asked, 1, "asked once, after the last retry");
}

#[tokio::test(start_paused = true)]
async fn a_step_that_times_out_after_a_wait_still_gets_its_retries_when_the_server_answers() {
    let r = rig_cfg(waiting_config());
    r.local.add_file("f", b"hello", 1);
    time_out(&r.remote, "stat", "f", 7);
    time_out(&r.remote, "stat", "", 1);
    let id = begin(&r, copy_one("f")).await;
    assert_eq!(settled_hours_later(&r.engine, id).await, TransferState::Completed);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_transfer_goes_on_when_its_own_server_connects() {
    let r = rig_cfg(waiting_config());
    r.local.add_file("f", b"hello", 1);
    for _ in 0..4 {
        r.local
            .fail_next("stat", "f", Error::kind(ErrorKind::NetworkUnreachable));
    }
    let id = begin(&r, copy_one("f")).await;
    let waiting = TransferState::Waiting(WaitReason::Network);
    in_state(&r.engine, id, waiting).await;
    let started = tokio::time::Instant::now();
    r.engine.server_connected("nv-other");
    assert_eq!(r.engine.get(id).unwrap().state, waiting);
    r.engine.server_connected(REMOTE);
    assert_eq!(settled_hours_later(&r.engine, id).await, TransferState::Completed);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_connects_ends_no_other_wait() {
    let r = rig_cfg(waiting_config());
    r.local.add_file("f", b"hello", 1);
    let waiting = |reason| TransferState::Waiting(reason);
    r.engine.bridge_available(false);
    let id = begin(&r, copy_one("f")).await;
    r.engine.server_connected(REMOTE);
    assert_eq!(r.engine.get(id).unwrap().state, waiting(WaitReason::Bridge));
    r.remote.add_file("f", b"other", 1);
    r.engine.bridge_available(true);
    in_state(&r.engine, id, waiting(WaitReason::Question)).await;
    r.engine.pause(id).unwrap();
    r.engine.server_connected(REMOTE);
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Paused);
}

#[tokio::test(start_paused = true)]
async fn a_network_that_is_back_starts_the_waits_over() {
    let r = rig_cfg(waiting_config());
    r.local.add_file("f", b"hello", 1);
    for _ in 0..12 {
        r.local
            .fail_next("stat", "f", Error::kind(ErrorKind::NetworkUnreachable));
    }
    let id = begin(&r, copy_one("f")).await;
    let waiting = TransferState::Waiting(WaitReason::Network);
    in_state(&r.engine, id, waiting).await;
    tokio::time::sleep(Duration::from_secs(15 + 7 + 1)).await;
    assert_eq!(
        r.engine.get(id).unwrap().state,
        waiting,
        "the second, longer wait"
    );
    let started = tokio::time::Instant::now();
    r.engine.network_available(true);
    assert_eq!(settled_hours_later(&r.engine, id).await, TransferState::Completed);
    assert_eq!(
        started.elapsed().as_secs(),
        7 + 15,
        "the first wait's length again"
    );
}

#[tokio::test(start_paused = true)]
async fn a_transfer_paused_while_it_waits_stays_paused_after_the_wait() {
    let cfg = EngineConfig {
        wait_retry: Duration::from_millis(100),
        ..config()
    };
    let r = rig_cfg(cfg);
    r.local.add_file("f", b"hello", 1);
    for _ in 0..4 {
        r.local
            .fail_next("stat", "f", Error::kind(ErrorKind::NetworkUnreachable));
    }
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Network)).await;
    r.engine.pause(id).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Paused);
}

#[test]
fn the_wait_before_trying_again_doubles_up_to_its_cap() {
    let cfg = EngineConfig::default();
    let waits: Vec<u64> = [0, 1, 2, 3, 4, 5, 40]
        .iter()
        .map(|n| cfg.wait_delay(*n).as_secs())
        .collect();
    assert_eq!(waits, vec![15, 30, 60, 120, 240, 300, 300]);
}

#[tokio::test]
async fn transfers_added_while_the_bridge_is_down_wait_for_it() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    r.engine.bridge_available(false);
    let id = begin(&r, copy_one("f")).await;
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Bridge)
    );
    assert!(!r.engine.is_busy(), "nothing to keep the device awake for");
    r.local.add_file("local-only", b"x", 1);
    let local_only = begin(
        &r,
        plan(
            OperationKind::Copy,
            LOCAL,
            vec![item(LOCAL, "local-only", LOCAL, "copy", Kind::File, 1)],
        ),
    )
    .await;
    assert_eq!(
        settled(&r.engine, local_only).await.state,
        TransferState::Completed
    );
    r.engine.bridge_available(true);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
}

#[tokio::test]
async fn network_loss_waits_with_its_own_reason() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    r.engine.network_available(false);
    let id = begin(&r, copy_one("f")).await;
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Network)
    );
    r.engine.bridge_available(false);
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Bridge),
        "the bridge reason takes over"
    );
    r.engine.bridge_available(true);
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Network)
    );
    r.engine.network_available(true);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
}

#[tokio::test]
async fn a_vanished_volume_waits_until_it_is_back() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let p = plan(
        OperationKind::Copy,
        LOCAL,
        vec![item(LOCAL, "f", LOCAL, "g", Kind::File, 5)],
    );
    r.engine.volume_present(LOCAL, false);
    let id = begin(&r, p).await;
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Volume)
    );
    assert!(!r.local.exists("g"));
    r.engine.volume_present(LOCAL, true);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.local.read_file("g").unwrap(), b"hello");
}

#[tokio::test]
async fn a_retried_item_continues_its_own_partial_file_when_capable() {
    let r = rig();
    r.local.add_file("big", b"0123456789", 1_000);
    let temp = String::from_utf8(temp_name_for(b"big", 1, 0)).unwrap();
    r.remote
        .fail_next("rename", &temp, Error::kind(ErrorKind::TimedOut));
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, "big", REMOTE, "big", Kind::File, 10)],
    );
    let id = begin(&r, p).await;
    assert_eq!(id, 1);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("big").unwrap(), b"0123456789");
    assert!(!r.remote.exists(&temp));
    let uploads = r
        .remote
        .calls()
        .iter()
        .filter(|c| c.starts_with("upload_from"))
        .count();
    assert_eq!(
        uploads, 1,
        "the retry continues the partial file instead of uploading again"
    );
}

#[tokio::test]
async fn a_file_that_fails_for_good_leaves_no_partial_file_behind() {
    let r = rig();
    r.local.add_file("big", b"0123456789", 1_000);
    let temp = String::from_utf8(temp_name_for(b"big", 1, 0)).unwrap();
    r.remote
        .fail_next("rename", &temp, Error::kind(ErrorKind::PermissionDenied));
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, "big", REMOTE, "big", Kind::File, 10)],
    );
    let id = begin(&r, p).await;
    assert_eq!(id, 1);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert!(r.remote.paths().is_empty(), "{:?}", r.remote.paths());
}

#[tokio::test]
async fn a_new_transfer_never_continues_a_partial_file_left_by_an_earlier_one() {
    let r = rig();
    r.local.add_file("big", b"0123456789", 1_000);
    let temp = String::from_utf8(temp_name_for(b"big", 1, 0)).unwrap();
    r.remote.add_file(&temp, b"XXXX", 1);
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, "big", REMOTE, "big", Kind::File, 10)],
    );
    let id = begin(&r, p).await;
    assert_eq!(id, 1);
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("big").unwrap(), b"0123456789");
    assert!(!r.remote.exists(&temp));
}

#[tokio::test]
async fn restarts_the_file_when_the_destination_cannot_resume() {
    let remote = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::SET_MTIME]));
    let r = rig_on(Db::open_in_memory().unwrap(), MemoryProvider::default(), remote);
    r.local.add_file("big", b"0123456789", 1);
    let temp = String::from_utf8(temp_name_for(b"big", 1, 0)).unwrap();
    r.remote.add_file(&temp, b"XXXX", 1);
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, "big", REMOTE, "big", Kind::File, 10)],
    );
    let id = begin(&r, p).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("big").unwrap(), b"0123456789");
}

#[tokio::test]
async fn an_existing_destination_asks_and_replace_answers_it() {
    let r = rig();
    r.local.add_file("f", b"new!!", 1);
    r.remote.add_file("f", b"old", 1);
    let mut rx = r.engine.subscribe();
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    assert_eq!(
        r.remote.read_file("f").unwrap(),
        b"old",
        "nothing overwritten unasked"
    );
    assert!(drain(&mut rx).contains(&TransferEvent::NeedsAnswer { id, item: 0 }));
    let qs = r.engine.questions(id).unwrap();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].0, 0);
    assert!(qs[0].1.choices.contains(&ConflictChoice::Replace));
    assert_ne!(qs[0].1.choices[0], ConflictChoice::Replace, "never the default");

    let bad = r.engine.answer(id, 0, ConflictChoice::Merge, false).unwrap_err();
    assert_eq!(bad.kind, ErrorKind::InvalidArgument);
    assert_eq!(
        r.engine
            .answer(id, 9, ConflictChoice::Skip, false)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidArgument
    );

    r.engine.answer(id, 0, ConflictChoice::Replace, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"new!!");
}

#[tokio::test]
async fn a_cancelled_transfer_has_no_questions_and_refuses_answers() {
    let r = rig();
    r.local.add_file("f", b"new!!", 1);
    r.remote.add_file("f", b"old", 1);
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.cancel(id).unwrap();

    assert!(r.engine.questions(id).unwrap().is_empty());
    let refused = r.engine.answer(id, 0, ConflictChoice::Replace, true).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::InvalidArgument);
    assert_eq!(r.engine.items(id).unwrap()[0].state, ItemState::NeedsAnswer);
    assert!(!r.engine.is_busy(), "nothing requeued");
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Canceled);
    assert_eq!(r.remote.read_file("f").unwrap(), b"old");
}

#[tokio::test]
async fn keep_both_and_skip() {
    let r = rig();
    r.local.add_file("f", b"new!!", 1);
    r.remote.add_file("f", b"old", 1);
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.answer(id, 0, ConflictChoice::KeepBoth, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"old");
    assert_eq!(r.remote.read_file("f 2").unwrap(), b"new!!");

    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.answer(id, 0, ConflictChoice::Skip, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_done, s.bytes_total),
        (TransferState::Completed, 1, 0)
    );
    assert_eq!(r.remote.read_file("f").unwrap(), b"old");
}

#[tokio::test]
async fn apply_to_all_answers_the_other_open_and_future_questions() {
    let r = rig();
    for n in ["a", "b", "c"] {
        r.local.add_file(n, b"new!!", 1);
        r.remote.add_file(n, b"old", 1);
    }
    let items = ["a", "b", "c"]
        .iter()
        .map(|n| item(LOCAL, n, REMOTE, n, Kind::File, 5))
        .collect();
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while r.engine.questions(id).unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let first = r.engine.questions(id).unwrap()[0].0;
    r.engine.answer(id, first, ConflictChoice::Replace, true).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    for n in ["a", "b", "c"] {
        assert_eq!(r.remote.read_file(n).unwrap(), b"new!!", "{n}");
    }
    assert_eq!(s.items_done, 3);
}

#[tokio::test]
async fn answering_skip_on_a_folder_skips_what_is_inside() {
    let r = rig();
    r.local.add_file("d/f", b"12345", 1);
    r.remote.add_dir("d");
    let items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/f", REMOTE, "d/f", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    let q = &r.engine.questions(id).unwrap()[0].1;
    assert!(q.choices.contains(&ConflictChoice::Merge));
    r.engine.answer(id, 0, ConflictChoice::Skip, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_done), (TransferState::Completed, 2));
    assert!(!r.remote.exists("d/f"));
}

#[tokio::test]
async fn skip_chosen_ahead_for_a_folder_skips_what_is_inside() {
    let r = rig();
    r.local.add_file("d/f", b"12345", 1);
    r.remote.add_dir("d");
    let mut items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/f", REMOTE, "d/f", Kind::File, 5),
    ];
    items[0].resolution = Some(ConflictChoice::Skip);
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_done, s.items_skipped),
        (TransferState::Completed, 2, 2)
    );
    assert!(!r.remote.exists("d/f"));
}

#[tokio::test]
async fn keep_both_on_a_folder_moves_the_children_along() {
    let r = rig();
    r.local.add_file("d/f", b"12345", 1);
    r.remote.add_dir("d");
    let items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/f", REMOTE, "d/f", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.answer(id, 0, ConflictChoice::KeepBoth, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("d 2/f").unwrap(), b"12345");
    assert!(!r.remote.exists("d/f"));
}

#[tokio::test]
async fn an_answer_for_all_leaves_questions_it_does_not_fit_open() {
    let r = rig();
    r.local.add_file("a", b"new!!", 1);
    r.local.add_file("b", b"new!!", 1);
    r.remote.add_dir("a");
    r.remote.add_file("b", b"old", 1);
    let items = vec![
        item(LOCAL, "a", REMOTE, "a", Kind::File, 5),
        item(LOCAL, "b", REMOTE, "b", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    let asked = || -> Vec<u32> { r.engine.questions(id).unwrap().iter().map(|(s, _)| *s).collect() };
    wait::eventually("questions about both files", || asked() == [0, 1]).await;
    r.engine.answer(id, 1, ConflictChoice::Replace, true).unwrap();
    assert_eq!(asked(), [0]);
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Question)
    );
    r.engine.answer(id, 0, ConflictChoice::Skip, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("b").unwrap(), b"new!!");
    assert!(r.remote.paths().contains(&"a".to_owned()));
    assert!(!r.remote.exists("a 2"));
}

fn a_folder_copied_again(r: &Rig) -> Plan {
    r.remote.add_file("d/a", b"old", 1);
    r.remote.add_file("d/sub/b", b"old", 1);
    let mut items = vec![item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0)];
    items.push(item(LOCAL, "d/a", REMOTE, "d/a", Kind::File, 5));
    items.push(item(LOCAL, "d/sub", REMOTE, "d/sub", Kind::Dir, 0));
    for file in ["d/sub/b", "d/sub/new"] {
        items.push(item(LOCAL, file, REMOTE, file, Kind::File, 5));
    }
    for file in ["d/a", "d/sub/b", "d/sub/new"] {
        r.local.add_file(file, b"new!!", 1);
    }
    plan(OperationKind::Copy, REMOTE, items)
}

async fn a_folder_copied_again_answering(folder: (ConflictChoice, bool), file: ConflictChoice) -> Rig {
    let r = rig();
    let p = a_folder_copied_again(&r);
    let id = begin(&r, p).await;
    for (seq, choice, for_all) in [(0, folder.0, folder.1), (1, file, true)] {
        in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
        r.engine.answer(id, seq, choice, for_all).unwrap();
    }
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    r
}

#[tokio::test]
async fn an_answer_for_all_given_for_a_file_still_brings_new_files_into_existing_folders() {
    for folder_for_all in [false, true] {
        for file in [
            ConflictChoice::Skip,
            ConflictChoice::KeepBoth,
            ConflictChoice::Replace,
        ] {
            let r = a_folder_copied_again_answering((ConflictChoice::Merge, folder_for_all), file).await;
            let case = format!("{file:?}, folder for all: {folder_for_all}");
            assert_eq!(
                r.remote.read_file("d/sub/new").as_deref(),
                Some(&b"new!!"[..]),
                "{case}"
            );
            assert!(!r.remote.exists("d/sub 2"), "{case}");
            let replaced = file == ConflictChoice::Replace;
            let kept: &[u8] = if replaced { b"new!!" } else { b"old" };
            for old in ["d/a", "d/sub/b"] {
                assert_eq!(r.remote.read_file(old).as_deref(), Some(kept), "{case} {old}");
                assert_eq!(
                    r.remote.exists(&format!("{old} 2")),
                    file == ConflictChoice::KeepBoth,
                    "{case} {old}"
                );
            }
        }
    }
}

#[tokio::test]
async fn an_answer_for_all_given_for_a_folder_covers_folders_and_files() {
    for (choice, second) in [(ConflictChoice::Skip, false), (ConflictChoice::KeepBoth, true)] {
        let r = rig();
        let mut items = Vec::new();
        for dir in ["d", "e"] {
            let file = format!("{dir}/f");
            r.local.add_file(&file, b"new!!", 1);
            r.remote.add_dir(dir);
            items.push(item(LOCAL, dir, REMOTE, dir, Kind::Dir, 0));
            items.push(item(LOCAL, &file, REMOTE, &file, Kind::File, 5));
        }
        r.local.add_file("g", b"new!!", 1);
        r.remote.add_file("g", b"old", 1);
        items.push(item(LOCAL, "g", REMOTE, "g", Kind::File, 5));
        let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
        in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
        r.engine.answer(id, 0, choice, true).unwrap();
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
        for file in ["d/f", "e/f"] {
            assert!(!r.remote.exists(file), "{choice:?} {file}");
        }
        for copy in ["d 2/f", "e 2/f", "g 2"] {
            assert_eq!(r.remote.exists(copy), second, "{choice:?} {copy}");
        }
        assert_eq!(r.remote.read_file("g").unwrap(), b"old");
    }
}

#[tokio::test]
async fn keeping_both_for_all_when_copying_in_place_doubles_the_folder_too() {
    let r = rig();
    r.local.add_file("a", b"12345", 1);
    r.local.add_file("d/f", b"12345", 1);
    let items = vec![
        item(LOCAL, "a", LOCAL, "a", Kind::File, 5),
        item(LOCAL, "d", LOCAL, "d", Kind::Dir, 0),
        item(LOCAL, "d/f", LOCAL, "d/f", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, LOCAL, items)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.answer(id, 0, ConflictChoice::KeepBoth, true).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    for copy in ["a 2", "d 2/f"] {
        assert_eq!(r.local.read_file(copy).as_deref(), Some(&b"12345"[..]), "{copy}");
    }
}

#[tokio::test]
async fn answering_the_last_question_of_a_paused_transfer_keeps_it_paused() {
    let r = rig();
    r.local.add_file("b", b"new!!", 1);
    r.remote.add_file("b", b"old", 1);
    let items = vec![item(LOCAL, "b", REMOTE, "b", Kind::File, 5)];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.pause(id).unwrap();
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Paused);
    r.engine.answer(id, 0, ConflictChoice::Replace, false).unwrap();
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Paused);
    r.engine.resume(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("b").unwrap(), b"new!!");
}

#[tokio::test]
async fn merge_answer_for_folders() {
    let r = rig();
    r.local.add_file("d/f", b"12345", 1);
    r.remote.add_file("d/keep", b"k", 1);
    let items = vec![
        item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
        item(LOCAL, "d/f", REMOTE, "d/f", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.answer(id, 0, ConflictChoice::Merge, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("d/f").unwrap(), b"12345");
    assert_eq!(r.remote.read_file("d/keep").unwrap(), b"k");
}

#[tokio::test(start_paused = true)]
async fn cancel_during_backoff_stops_the_transfer_and_removes_the_partial_file() {
    let cfg = EngineConfig {
        backoff_base: Duration::from_millis(300),
        ..EngineConfig::default()
    };
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        cfg,
        None,
    );
    r.local.add_file("f", b"hello", 1);
    let temp = String::from_utf8(temp_name_for(b"f", 1, 0)).unwrap();
    r.remote.add_file(&temp, b"he", 1);
    r.local.fail_next("stat", "f", Error::kind(ErrorKind::TimedOut));
    let id = begin(&r, copy_one("f")).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while r.engine.items(id).unwrap()[0].attempts == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    r.engine.cancel(id).unwrap();
    let s = r.engine.get(id).unwrap();
    assert_eq!(s.state, TransferState::Canceled);
    assert!(s.finished_ms.is_some());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!r.remote.exists("f"), "the retry never ran");
    assert!(!r.remote.exists(&temp), "partial file cleaned up");
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Canceled);
    assert!(!r.engine.is_busy());
    assert_eq!(r.engine.cancel(id).unwrap_err().kind, ErrorKind::InvalidArgument);
    assert_eq!(r.engine.pending_summary(), 0);
}

#[tokio::test(start_paused = true)]
async fn pause_during_backoff_and_resume_completes() {
    let cfg = EngineConfig {
        backoff_base: Duration::from_millis(100),
        ..EngineConfig::default()
    };
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        cfg,
        None,
    );
    r.local.add_file("f", b"hello", 1);
    r.local.fail_next("stat", "f", Error::kind(ErrorKind::TimedOut));
    let id = begin(&r, copy_one("f")).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while r.engine.items(id).unwrap()[0].attempts == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    r.engine.pause(id).unwrap();
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Paused);
    assert_eq!(r.engine.items(id).unwrap()[0].state, ItemState::Pending);
    assert_eq!(r.engine.pending_summary(), 1);
    assert_eq!(r.engine.pause(id).unwrap_err().kind, ErrorKind::InvalidArgument);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!r.remote.exists("f"), "paused means paused");
    r.engine.resume(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.engine.resume(id).unwrap_err().kind, ErrorKind::InvalidArgument);
}

#[tokio::test]
async fn the_first_refused_item_is_the_first_one_denied_access() {
    let r = rig();
    for n in ["a", "b", "c"] {
        r.local.add_file(n, b"12345", 1);
    }
    r.local
        .fail_next("download_into", "a", Error::kind(ErrorKind::Unsupported));
    r.local
        .fail_next("download_into", "b", Error::kind(ErrorKind::PermissionDenied));
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        ["a", "b", "c"]
            .iter()
            .map(|n| item(LOCAL, n, REMOTE, n, Kind::File, 5))
            .collect(),
    );
    let id = begin(&r, p).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    let refused = r.engine.first_refused(id).expect("b was refused");
    assert_eq!(refused.src.path, vp("b"));
}

#[tokio::test]
async fn pausing_a_paused_transfer_says_it_cannot_pause() {
    let r = rig();
    r.local.add_file("f", b"12345", 1);
    let hold = r.remote.hold_next("stat", "f");
    let id = begin(&r, copy_one("f")).await;
    hold.reached.await.unwrap();
    r.engine.pause(id).unwrap();
    let e = r.engine.pause(id).unwrap_err();
    assert!(e.message.starts_with("cannot pause"), "{e:?}");
}

#[tokio::test]
async fn a_cancel_asks_to_remove_only_the_partial_files_of_unfinished_items() {
    let r = rig();
    for n in ["a", "b"] {
        r.local.add_file(n, b"12345", 1);
    }
    let hold = r.remote.hold_next("stat", "b");
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "a", REMOTE, "a", Kind::File, 5),
            item(LOCAL, "b", REMOTE, "b", Kind::File, 5),
        ],
    );
    let id = begin(&r, p).await;
    hold.reached.await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        r.engine.wait_for(id, |s| s.items_done == 1),
    )
    .await
    .expect("a lands")
    .unwrap();
    let temp = |n: &str, seq| String::from_utf8(temp_name_for(n.as_bytes(), id, seq)).unwrap();
    let (temp_a, temp_b) = (temp("a", 0), temp("b", 1));
    r.engine.cancel(id).unwrap();
    let removals = |t: &str| {
        let call = format!("remove_file {t}");
        r.remote.calls().iter().filter(|c| **c == call).count()
    };
    wait::eventually("b's partial file to be removed", || removals(&temp_b) == 1).await;
    assert_eq!(removals(&temp_a), 1, "{:?}", r.remote.calls());
}

#[derive(Default)]
struct Kept(Mutex<Vec<Uri>>);

#[async_trait::async_trait]
impl LeftoverKeeper for Kept {
    async fn keep(&self, part: Uri) {
        self.0.lock().unwrap().push(part);
    }
}

fn rig_keeping_leftovers() -> (Rig, Arc<Kept>) {
    let db = Db::open_in_memory().unwrap();
    let (local, remote) = (MemoryProvider::default(), MemoryProvider::default());
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(local.clone()))
        .with(REMOTE, Arc::new(remote.clone()));
    let clock = ManualClock::new(1_700_000_000_000);
    let mut deps = EngineDeps::new(db.clone(), Arc::new(resolver));
    let kept = Arc::new(Kept::default());
    deps.clock = Arc::<ManualClock>::clone(&clock);
    deps.leftovers = Some(Arc::<Kept>::clone(&kept));
    let rig = Rig {
        engine: Engine::new(deps, config()),
        db,
        local,
        remote,
        clock,
    };
    (rig, kept)
}

async fn reached(hold: tokio::sync::oneshot::Receiver<()>) {
    tokio::time::timeout(Duration::from_secs(10), hold)
        .await
        .expect("the held step starts")
        .unwrap();
}

#[tokio::test]
async fn a_running_file_shows_how_far_it_is() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let part = part_name("f", 1, 0);
    r.remote.report_next("upload_from", &part, 3);
    let hold = r.remote.hold_next("upload_from", &part);
    let id = begin(&r, copy_one("f")).await;
    reached(hold.reached).await;
    assert_eq!(r.engine.items(id).unwrap()[0].committed, 4);
    let first = r.engine.items_since(id, 0).unwrap();
    assert_eq!(first.items[0].committed, 4);
    let later = r.engine.items_since(id, first.rev).unwrap();
    assert!(!later.all);
    assert_eq!(later.items.len(), 1, "a running file is news each time");
    assert_eq!(later.items[0].committed, 4);
    hold.release.send(()).unwrap();
    settled(&r.engine, id).await;
    let last = r.engine.items_since(id, first.rev).unwrap();
    assert_eq!(last.items[0].committed, 5);
    assert!(r.engine.items_since(id, last.rev).unwrap().items.is_empty());
}

async fn sending_the_second_file(r: &Rig) -> (TransferId, tokio::sync::oneshot::Sender<()>) {
    let part = part_name("g", 1, 1);
    for name in ["f", "g"] {
        r.local.add_file(name, b"hello", 1);
    }
    r.remote.report_next("upload_from", &part, 3);
    let hold = r.remote.hold_next("upload_from", &part);
    let items = ["f", "g"].map(|n| item(LOCAL, n, REMOTE, n, Kind::File, 5));
    let id = begin(r, plan(OperationKind::Copy, REMOTE, items.to_vec())).await;
    reached(hold.reached).await;
    r.engine.wait_for(id, |s| s.items_done == 1).await.unwrap();
    (id, hold.release)
}

fn bytes_done(r: &Rig, id: TransferId) -> (u64, u64) {
    let part = r.engine.items(id).unwrap()[1].committed;
    (r.engine.get(id).unwrap().bytes_done, part)
}

#[tokio::test]
async fn a_paused_or_waiting_copy_still_counts_what_it_wrote_of_its_file() {
    let r = rig();
    let (id, _release) = sending_the_second_file(&r).await;
    assert_eq!(bytes_done(&r, id), (9, 4));
    r.engine.pause(id).unwrap();
    assert_eq!(bytes_done(&r, id), (9, 4), "paused");
    let hold = r.remote.hold_next("upload_from", &part_name("g", 1, 1));
    r.engine.resume(id).unwrap();
    reached(hold.reached).await;
    r.engine.network_available(false);
    let waiting = r.engine.get(id).unwrap();
    assert_eq!(waiting.state, TransferState::Waiting(WaitReason::Network));
    assert!(waiting.bytes_done > 5, "waiting: {}", waiting.bytes_done);
    r.engine.network_available(true);
    let done = settled(&r.engine, id).await;
    assert_eq!((done.bytes_done, done.bytes_total), (10, 10));
}

#[tokio::test]
async fn a_cancelled_copy_counts_only_the_files_it_finished() {
    for paused in [false, true] {
        let r = rig();
        let (id, _release) = sending_the_second_file(&r).await;
        if paused {
            r.engine.pause(id).unwrap();
        }
        r.engine.cancel(id).unwrap();
        assert_eq!(bytes_done(&r, id), (5, 0), "paused before: {paused}");
    }
}

#[tokio::test]
async fn a_server_that_deletes_whole_folders_is_asked_once() {
    let remote = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::RECURSIVE_DELETE]));
    remote.add_file("album/2025/a.jpg", b"1", 1);
    remote.add_file("album.txt", b"1", 1);
    let r = rig_on(Db::open_in_memory().unwrap(), MemoryProvider::default(), remote);
    let album = item(REMOTE, "album", REMOTE, "album", Kind::Dir, 0);
    let id = begin(&r, plan(OperationKind::Delete, REMOTE, vec![album])).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert!(!r.remote.exists("album") && r.remote.exists("album.txt"));
    let removals = r
        .remote
        .calls()
        .iter()
        .filter(|c| c.starts_with("remove"))
        .count();
    assert_eq!(removals, 1);
}

#[tokio::test]
async fn deleting_and_moving_on_a_server_do_not_wait_for_the_files_on_their_way_to_it() {
    let r = rig();
    let mut held = Vec::new();
    for (id, name) in [(1, "f"), (2, "g")] {
        r.local.add_file(name, b"hello", 1);
        let upload = r.remote.hold_next("upload_from", &part_name(name, id, 0));
        assert_eq!(begin(&r, copy_one(name)).await, id);
        reached(upload.reached).await;
        held.push(upload.release);
    }
    r.remote.add_file("old", b"x", 1);
    r.remote.add_file("a/moved", b"y", 1);
    r.remote.add_dir("b");
    let old = item(REMOTE, "old", REMOTE, "old", Kind::File, 1);
    let moved = item(REMOTE, "a/moved", REMOTE, "b/moved", Kind::File, 1);
    let deletes = begin(&r, plan(OperationKind::Delete, REMOTE, vec![old])).await;
    let renames = begin(&r, plan(OperationKind::Move, REMOTE, vec![moved])).await;
    for id in [deletes, renames] {
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    }
    assert!(!r.remote.exists("old") && r.remote.exists("b/moved"));
    assert!(!r.remote.exists("f") && !r.remote.exists("g"));
}

#[tokio::test]
async fn deleting_or_moving_files_that_are_still_being_copied_waits_for_the_copy() {
    let moved = item(REMOTE, "a", REMOTE, "c", Kind::Dir, 0);
    let deleted = item(REMOTE, "a/y", REMOTE, "a/y", Kind::File, 1);
    for (kind, item_after, slots) in [
        (OperationKind::Delete, deleted, 1),
        (OperationKind::Move, moved.clone(), 1),
        (OperationKind::Move, moved, 2),
    ] {
        let r = rig();
        r.engine.set_remote_limit(REMOTE, slots);
        r.remote.add_file("a/x", b"x", 1);
        r.remote.add_file("a/y", b"y", 1);
        r.remote.add_dir("b");
        let hold = r.remote.hold_next("server_copy", "a/x");
        let copies = ["x", "y"].map(|n| {
            let (from, to) = (format!("a/{n}"), format!("b/{n}"));
            item(REMOTE, &from, REMOTE, &to, Kind::File, 1)
        });
        let copy = begin(&r, plan(OperationKind::Copy, REMOTE, copies.to_vec())).await;
        reached(hold.reached).await;
        let after = begin(&r, plan(kind, REMOTE, vec![item_after])).await;
        assert_eq!(state(&r, after), COPYING, "{kind:?}");
        hold.release.send(()).unwrap();
        for id in [copy, after] {
            assert_eq!(
                settled(&r.engine, id).await.state,
                TransferState::Completed,
                "{kind:?}"
            );
        }
        assert!(r.remote.exists("b/x") && r.remote.exists("b/y"));
        assert!(!r.remote.exists("a/y"));
    }
}

const COPYING: TransferState = TransferState::Waiting(WaitReason::Copying);

fn deleting(server: &str, names: &[&str]) -> Plan {
    let items = names.iter().map(|n| item(server, n, server, n, Kind::File, 1));
    plan(OperationKind::Delete, server, items.collect())
}

fn photos(from: &str, to: &str, names: &[&str]) -> Plan {
    let items = names
        .iter()
        .map(|n| item(from, &format!("p/{n}"), to, &format!("q/{n}"), Kind::File, 1));
    plan(OperationKind::Copy, to, items.collect())
}

fn rig_with_photos() -> Rig {
    let r = rig();
    for side in [&r.local, &r.remote] {
        side.add_dir("q");
        for name in ["1", "2", "3"] {
            side.add_file(&format!("p/{name}"), name.as_bytes(), 1);
        }
    }
    r
}

fn state(r: &Rig, id: TransferId) -> TransferState {
    r.engine.get(id).unwrap().state
}

fn errors(r: &Rig, id: TransferId) -> Vec<String> {
    let items = r.engine.items(id).unwrap();
    items.into_iter().filter_map(|i| i.error).collect()
}

#[tokio::test]
async fn deleting_files_waits_until_every_one_of_them_is_copied() {
    for (from, to) in [(REMOTE, LOCAL), (REMOTE, REMOTE), (LOCAL, REMOTE), (LOCAL, LOCAL)] {
        let r = rig_with_photos();
        let (source, target) = match (from, to) {
            (LOCAL, LOCAL) => (&r.local, &r.local),
            (LOCAL, _) => (&r.local, &r.remote),
            (_, LOCAL) => (&r.remote, &r.local),
            _ => (&r.remote, &r.remote),
        };
        let hold = source.hold_next("stat", "p/1");
        let copy = begin(&r, photos(from, to, &["1", "2", "3"])).await;
        reached(hold.reached).await;
        let delete = begin(&r, deleting(from, &["p/1", "p/2", "p/3"])).await;
        assert_eq!(state(&r, delete), COPYING, "{from} to {to}");
        hold.release.send(()).unwrap();
        for id in [copy, delete] {
            let s = settled(&r.engine, id).await;
            assert_eq!(s.state, TransferState::Completed, "{from} to {to}: {s:?}");
        }
        for name in ["1", "2", "3"] {
            assert_eq!(
                target.read_file(&format!("q/{name}")).unwrap(),
                name.as_bytes(),
                "{from} to {to}"
            );
            assert!(!source.exists(&format!("p/{name}")), "{from} to {to}");
        }
    }
}

#[tokio::test]
async fn deleting_other_files_does_not_wait_for_a_copy() {
    let r = rig_with_photos();
    let hold = r.remote.hold_next("stat", "p/1");
    begin(&r, photos(REMOTE, LOCAL, &["1", "2"])).await;
    reached(hold.reached).await;
    let other = begin(&r, deleting(REMOTE, &["p/3"])).await;
    assert_eq!(settled(&r.engine, other).await.state, TransferState::Completed);
    let same_name_here = begin(&r, deleting(LOCAL, &["p/1"])).await;
    assert_eq!(
        settled(&r.engine, same_name_here).await.state,
        TransferState::Completed
    );
    assert!(r.remote.exists("p/1"));
}

#[tokio::test]
async fn deleting_a_folder_waits_for_a_copy_of_something_inside_and_the_other_way_round() {
    let r = rig_with_photos();
    let hold = r.remote.hold_next("stat", "p/1");
    let copy = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    reached(hold.reached).await;
    let folder = item(REMOTE, "p", REMOTE, "p", Kind::Dir, 0);
    let above = begin(&r, plan(OperationKind::Delete, REMOTE, vec![folder.clone()])).await;
    assert_eq!(state(&r, above), COPYING);
    r.engine.cancel(above).unwrap();
    r.engine.cancel(copy).unwrap();
    hold.release.send(()).unwrap();

    let hold = r.local.hold_next("make_dir", "p2");
    let mut whole = folder;
    whole.dst = Uri::new(LOCAL, vp("p2"));
    begin(&r, plan(OperationKind::Copy, LOCAL, vec![whole])).await;
    reached(hold.reached).await;
    let inside = begin(&r, deleting(REMOTE, &["p/2"])).await;
    assert_eq!(state(&r, inside), COPYING);
}

#[tokio::test]
async fn a_delete_waits_for_a_copy_that_asks_a_question_or_is_paused() {
    let r = rig_with_photos();
    r.local.add_file("q/1", b"old", 1);
    let copy = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    in_state(&r.engine, copy, TransferState::Waiting(WaitReason::Question)).await;
    let delete = begin(&r, deleting(REMOTE, &["p/1"])).await;
    assert_eq!(state(&r, delete), COPYING);
    r.engine.pause(copy).unwrap();
    r.engine.bridge_available(false);
    assert_eq!(state(&r, delete), TransferState::Waiting(WaitReason::Bridge));
    r.engine.bridge_available(true);
    assert_eq!(state(&r, delete), COPYING);
    r.engine.resume(copy).unwrap();
    in_state(&r.engine, copy, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.answer(copy, 0, ConflictChoice::Replace, false).unwrap();
    for id in [copy, delete] {
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    }
    assert_eq!(r.local.read_file("q/1").unwrap(), b"1");
    assert!(!r.remote.exists("p/1"));
}

#[tokio::test]
async fn a_delete_keeps_what_was_not_copied_until_it_is_asked_again() {
    let r = rig_with_photos();
    r.remote
        .fail_next("download_into", "p/2", Error::kind(ErrorKind::PermissionDenied));
    let hold = r.remote.hold_next("stat", "p/1");
    let copy = begin(&r, photos(REMOTE, LOCAL, &["1", "2", "3"])).await;
    reached(hold.reached).await;
    let names = ["p", "p/1", "p/2", "p/3"];
    let mut whole = deleting(REMOTE, &names);
    whole.items[0].kind = Kind::Dir;
    let delete = begin(&r, whole).await;
    hold.release.send(()).unwrap();
    assert_eq!(settled(&r.engine, copy).await.state, TransferState::Failed);
    let s = settled(&r.engine, delete).await;
    assert_eq!(
        (s.state, s.items_done, s.items_failed),
        (TransferState::Failed, 2, 2)
    );
    assert_eq!(errors(&r, delete).len(), 2);
    assert!(errors(&r, delete).iter().all(|e| e.starts_with("NotCopied")));
    let left = names.map(|n| r.remote.exists(n));
    assert_eq!(left, [true, false, true, false], "only what was copied is gone");

    let hold = r.remote.hold_next("stat", "p/2");
    r.engine.retry_failed(copy).unwrap();
    reached(hold.reached).await;
    let folder = on_nas(&["p"]);
    assert_eq!(r.engine.kept_files(delete), folder, "nobody copies the folder");
    r.engine.retry_and_delete(delete, &folder).unwrap();
    assert_eq!(state(&r, delete), COPYING, "the copy goes first here too");
    hold.release.send(()).unwrap();
    for id in [copy, delete] {
        let s = settled(&r.engine, id).await;
        assert_eq!(s.state, TransferState::Completed, "{s:?}");
    }
    assert_eq!(r.local.read_file("q/2").unwrap(), b"2");
    assert!(!r.remote.exists("p"));
}

async fn a_delete_that_kept(r: &Rig, copied: Plan, deleted: Plan) -> (TransferId, TransferId) {
    r.engine.set_remote_limit(REMOTE, 1);
    let first = copied.items[0].src.path.display().clone();
    let hold = r.remote.hold_next("stat", &first);
    let copy = begin(r, copied).await;
    reached(hold.reached).await;
    let delete = begin(r, deleted).await;
    r.engine.cancel(copy).unwrap();
    drop(hold.release);
    assert_eq!(settled(&r.engine, delete).await.state, TransferState::Failed);
    (copy, delete)
}

fn on_nas(names: &[&str]) -> Vec<Uri> {
    names.iter().map(|n| Uri::new(REMOTE, vp(n))).collect()
}

async fn retried(r: &Rig, id: TransferId, agreed: &[Uri]) -> TransferSummary {
    r.engine.retry_and_delete(id, agreed).unwrap();
    settled(&r.engine, id).await
}

#[tokio::test]
async fn a_retried_delete_removes_what_was_never_copied_only_when_told_so() {
    let r = rig_with_photos();
    r.remote
        .fail_next("remove_file", "p/3", Error::kind(ErrorKind::PermissionDenied));
    let (_, delete) = a_delete_that_kept(
        &r,
        photos(REMOTE, LOCAL, &["1", "2"]),
        deleting(REMOTE, &["p/1", "p/2", "p/3"]),
    )
    .await;
    assert_eq!(r.engine.kept_files(delete), on_nas(&["p/1", "p/2"]));

    r.engine.retry_failed(delete).unwrap();
    let s = settled(&r.engine, delete).await;
    assert_eq!(
        (s.state, s.items_done, s.items_failed),
        (TransferState::Failed, 1, 2)
    );
    assert!(!r.remote.exists("p/3"), "this one had failed for another reason");
    assert!(errors(&r, delete).iter().all(|e| e.starts_with("NotCopied")));

    let s = retried(&r, delete, &on_nas(&["p/1"])).await;
    assert_eq!((s.state, s.items_failed), (TransferState::Failed, 1));
    assert!(!r.remote.exists("p/1") && r.remote.exists("p/2"));

    let s = retried(&r, delete, &on_nas(&["p/2"])).await;
    assert_eq!(s.state, TransferState::Completed);
    assert!(!r.remote.exists("p/2") && r.engine.kept_files(delete).is_empty());
}

#[tokio::test]
async fn a_retried_delete_asks_nothing_about_files_a_copy_still_brings() {
    let r = rig_with_photos();
    let names = ["p/1", "p/2", "p/3"];
    let (_, delete) = a_delete_that_kept(
        &r,
        photos(REMOTE, LOCAL, &["1", "2", "3"]),
        deleting(REMOTE, &names),
    )
    .await;
    let hold = r.remote.hold_next("stat", "p/2");
    let on_its_way = begin(&r, photos(REMOTE, REMOTE, &["2"])).await;
    reached(hold.reached).await;
    assert_eq!(r.engine.kept_files(delete), on_nas(&["p/1", "p/3"]));
    r.engine.retry_failed(delete).unwrap();
    assert_eq!(state(&r, delete), COPYING);
    r.engine.cancel(on_its_way).unwrap();
    assert_eq!(settled(&r.engine, delete).await.items_failed, 3);
    assert_eq!(r.engine.kept_files(delete), on_nas(&names));

    let hold = r.remote.hold_next("stat", "p/2");
    let on_its_way = begin(&r, photos(REMOTE, REMOTE, &["2"])).await;
    reached(hold.reached).await;
    r.engine.retry_failed(delete).unwrap();
    hold.release.send(()).unwrap();
    assert_eq!(
        settled(&r.engine, on_its_way).await.state,
        TransferState::Completed
    );
    assert_eq!(settled(&r.engine, delete).await.items_failed, 2);
    assert_eq!(names.map(|n| r.remote.exists(n)), [true, false, true]);
}

#[tokio::test]
async fn a_finished_copy_never_answers_for_a_kept_file() {
    let r = rig_with_photos();
    let one = photos(REMOTE, LOCAL, &["1"]);
    let (_, delete) = a_delete_that_kept(&r, one.clone(), deleting(REMOTE, &["p/1"])).await;
    let copy = begin(&r, one).await;
    assert_eq!(settled(&r.engine, copy).await.state, TransferState::Completed);
    let gone_again = begin(&r, deleting(LOCAL, &["q/1"])).await;
    settled(&r.engine, gone_again).await;
    assert_eq!(r.engine.kept_files(delete), on_nas(&["p/1"]));
    let s = retried(&r, delete, &[]).await;
    assert_eq!((s.state, s.items_failed), (TransferState::Failed, 1));
    assert!(r.remote.exists("p/1"), "the last one stays");
}

#[tokio::test]
async fn a_folder_on_its_way_is_asked_about_and_so_is_what_a_move_brings() {
    let r = rig_with_photos();
    let mut deleted = deleting(REMOTE, &["p", "p/1"]);
    deleted.items[0].kind = Kind::Dir;
    let (_, delete) = a_delete_that_kept(&r, photos(REMOTE, LOCAL, &["1"]), deleted).await;
    let hold = r.remote.hold_next("stat", "p/1");
    let away = begin(&r, moving(LOCAL, &["1"])).await;
    reached(hold.reached).await;
    assert_eq!(r.engine.kept_files(delete), on_nas(&["p/1", "p"]));
    r.engine.cancel(away).unwrap();

    r.engine.bridge_available(false);
    let mut whole = photos(REMOTE, LOCAL, &["1"]);
    whole.items.insert(0, item(REMOTE, "p", LOCAL, "q", Kind::Dir, 0));
    begin(&r, whole).await;
    assert_eq!(r.engine.kept_files(delete), on_nas(&["p"]));
}

struct PutsBack(MemoryProvider);

#[async_trait::async_trait]
impl Trasher for PutsBack {
    async fn trash(&self, _uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
        Ok(false)
    }

    async fn restore(&self, _id: i64, _how: &TrashWatch<'_>) -> Result<()> {
        self.0.add_file("p/2", b"2", 1);
        Ok(())
    }
}

#[tokio::test]
async fn a_restore_does_not_wait_for_a_copy_that_needs_the_file_back() {
    let local = MemoryProvider::default();
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        local.clone(),
        MemoryProvider::default(),
        config(),
        Some(Arc::new(PutsBack(local))),
    );
    r.remote.add_dir("q");
    let hold = r.local.hold_next("stat", "p/2");
    let copy = begin(&r, photos(LOCAL, REMOTE, &["2"])).await;
    reached(hold.reached).await;
    let mut back = item(LOCAL, "p/2", LOCAL, "p/2", Kind::File, 1);
    back.keep_source = true;
    let options = TransferOptions {
        restore: Some(7),
        ..TransferOptions::default()
    };
    let back = plan(OperationKind::Move, LOCAL, vec![back]);
    let restore = r.engine.add(back, "", options).await.unwrap();
    assert_eq!(settled(&r.engine, restore).await.state, TransferState::Completed);
    hold.release.send(()).unwrap();
    assert_eq!(settled(&r.engine, copy).await.state, TransferState::Completed);
}

#[tokio::test]
async fn a_folder_stays_while_a_file_in_it_is_kept() {
    let r = rig_with_photos();
    let mut deleted = deleting(REMOTE, &["p", "p/1"]);
    deleted.items[0].kind = Kind::Dir;
    let (_, delete) = a_delete_that_kept(&r, photos(REMOTE, LOCAL, &["1"]), deleted).await;
    let s = retried(&r, delete, &on_nas(&["p"])).await;
    assert_eq!((s.items_done, s.items_failed), (0, 2), "{s:?}");
    assert!(r.remote.exists("p/1"));
    let s = retried(&r, delete, &on_nas(&["p", "p/1"])).await;
    assert_eq!(
        s.items_failed, 1,
        "the folder still holds files nobody deletes: {s:?}"
    );
    assert!(!r.remote.exists("p/1") && r.remote.exists("p/2"));
}

#[tokio::test]
async fn a_delete_keeps_a_file_the_copy_skipped() {
    let r = rig_with_photos();
    r.local.add_file("q/1", b"old", 1);
    let copy = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    in_state(&r.engine, copy, TransferState::Waiting(WaitReason::Question)).await;
    let delete = begin(&r, deleting(REMOTE, &["p/1"])).await;
    r.engine.answer(copy, 0, ConflictChoice::Skip, false).unwrap();
    assert_eq!(settled(&r.engine, copy).await.state, TransferState::Completed);
    assert_eq!(settled(&r.engine, delete).await.state, TransferState::Failed);
    assert!(r.remote.exists("p/1"));
}

#[tokio::test]
async fn a_delete_goes_on_waiting_for_the_copy_after_a_restart() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.remote.add_file("p/1", b"1", 1);
    r.local.add_file("q/1", b"old", 1);
    let copy = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    in_state(&r.engine, copy, TransferState::Waiting(WaitReason::Question)).await;
    let delete = begin(&r, deleting(REMOTE, &["p/1"])).await;
    r.engine.flush().await;
    r.engine.halt();
    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(true).await.unwrap(), 2);
    assert_eq!(state(&r2, delete), COPYING);
    in_state(&r2.engine, copy, TransferState::Waiting(WaitReason::Question)).await;
    r2.engine.answer(copy, 0, ConflictChoice::Replace, false).unwrap();
    assert_eq!(settled(&r2.engine, delete).await.state, TransferState::Completed);
    assert_eq!(r2.local.read_file("q/1").unwrap(), b"1");
}

#[tokio::test]
async fn a_delete_whose_copy_was_never_started_keeps_its_files_after_a_restart() {
    for auto_resume in [false, true] {
        let db = Db::open_in_memory().unwrap();
        let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
        r.remote.add_file("p/1", b"1", 1);
        let _reading = r
            .engine
            .reading(OperationKind::Copy, &[Uri::new(REMOTE, vp("p"))]);
        let delete = begin(&r, deleting(REMOTE, &["p/1"])).await;
        assert_eq!(state(&r, delete), COPYING);
        r.engine.flush().await;
        r.engine.halt();
        let r2 = rig_on(db, r.local.clone(), r.remote.clone());
        r2.engine.load(auto_resume).await.unwrap();
        if !auto_resume {
            r2.engine.resume(delete).unwrap();
        }
        assert_eq!(settled(&r2.engine, delete).await.state, TransferState::Failed);
        assert!(r2.remote.exists("p/1"));
    }
}

#[tokio::test]
async fn a_copy_started_while_a_delete_runs_gets_the_files_that_are_left() {
    let r = rig_with_photos();
    let hold = r.remote.hold_next("remove_file", "p/1");
    let delete = begin(&r, deleting(REMOTE, &["p/1", "p/2"])).await;
    reached(hold.reached).await;
    let copy = begin(&r, photos(REMOTE, LOCAL, &["2"])).await;
    assert_eq!(state(&r, delete), COPYING);
    for id in [copy, delete] {
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    }
    assert_eq!(r.local.read_file("q/2").unwrap(), b"2");
    assert!(!r.remote.exists("p/1") && !r.remote.exists("p/2"));
}

#[tokio::test]
async fn space_on_the_phone_may_still_come_back_until_a_copy_that_ended_early_is_cleared_away() {
    let full = VfsInfo {
        free: 0,
        total: 0,
        used: 0,
        read_only: false,
        name_max: 255,
    };
    let room = Room::new(0, Arc::new(move |_| Ok(full)));
    let folder = tempfile::tempfile().unwrap();
    let may_fit = || room.may_fit(PHONE, folder.as_fd(), Need::lasting(1)).unwrap();
    for (to, cancelled) in [(LOCAL, true), (LOCAL, false), (REMOTE, true), (REMOTE, false)] {
        let mut cfg = config();
        cfg.room = room.clone();
        let r = rig_cfg(cfg);
        r.remote.add_file("a", b"1", 1);
        let copying = r.remote.hold_next("stat", "a");
        let items = vec![item(REMOTE, "a", to, "b", Kind::File, 1)];
        let copy = begin(&r, plan(OperationKind::Copy, to, items)).await;
        reached(copying.reached).await;
        let part = String::from_utf8(temp_name_for(b"b", copy, 0)).unwrap();
        let dst = if to == LOCAL { &r.local } else { &r.remote };
        dst.add_file(&part, b"half", 1);
        let clearing = dst.hold_next("remove_file", &part);
        if cancelled {
            r.engine.cancel(copy).unwrap();
        } else {
            r.remote.remove_file(&vp("a")).await.unwrap();
            copying.release.send(()).unwrap();
        }
        reached(clearing.reached).await;
        assert_eq!(may_fit(), to == LOCAL, "{to} {cancelled}");
        clearing.release.send(()).unwrap();
        wait::eventually("the leftover to be cleared away", || !may_fit()).await;
    }
}

#[tokio::test]
async fn a_file_on_its_way_between_servers_counts_until_its_copy_on_the_phone_is_gone() {
    let info = VfsInfo {
        free: 5,
        total: 0,
        used: 0,
        read_only: false,
        name_max: 255,
    };
    let room = Room::new(0, Arc::new(move |_| Ok(info)));
    let (from, to) = (MemoryProvider::default(), MemoryProvider::default());
    from.add_file("a", b"12345", 1);
    let part = String::from_utf8(temp_name_for(b"a", 1, 0)).unwrap();
    let upload = to.hold_next("upload_from", &part);
    let resolver = StaticResolver::default()
        .with(REMOTE, Arc::new(from))
        .with("nv-other", Arc::new(to));
    let mut cfg = config();
    cfg.room = room.clone();
    let deps = EngineDeps::new(Db::open_in_memory().unwrap(), Arc::new(resolver));
    let engine = Engine::new(deps, cfg);
    let item = item(REMOTE, "a", "nv-other", "a", Kind::File, 5);
    let copy = plan(OperationKind::Copy, "nv-other", vec![item]);
    let id = engine.add(copy, "", TransferOptions::default()).await.unwrap();
    reached(upload.reached).await;
    let folder = tempfile::tempfile().unwrap();
    let need = Need::until_the_original_goes(10);
    let may_fit = || room.may_fit(PHONE, folder.as_fd(), need).unwrap();
    assert!(may_fit());
    upload.release.send(()).unwrap();
    assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
    assert!(!may_fit());
}

#[tokio::test]
async fn what_waits_for_space_waits_until_the_writer_of_a_cancelled_copy_has_closed_its_file() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("big"), vec![7u8; 9 << 20]).unwrap();
    std::fs::create_dir(d.path().join("out")).unwrap();
    let (reached_tx, parked) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let (removed_tx, mut removed) = tokio::sync::mpsc::unbounded_channel();
    let folder = Parking {
        inner: LocalProvider::new(d.path().to_path_buf()).with_capability(cap::TRASH),
        park: Mutex::new(Some((reached_tx, release_rx))),
        removed: removed_tx,
    };
    let out = std::fs::canonicalize(d.path()).unwrap().join("out");
    let looks = Arc::new(AtomicUsize::new(0));
    let looked = Arc::clone(&looks);
    let being_written = move || {
        let open = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
        open.filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .any(|file| file.starts_with(&out))
    };
    let written = being_written.clone();
    let probe = move |_: BorrowedFd<'_>| {
        looked.fetch_add(1, Ordering::SeqCst);
        Ok(VfsInfo {
            free: if written() { 0 } else { 64 << 20 },
            total: 0,
            used: 0,
            read_only: false,
            name_max: 255,
        })
    };
    let room = Room::new(0, Arc::new(probe));
    let resolver = StaticResolver::default().with(LOCAL, Arc::new(folder));
    let mut cfg = config();
    cfg.room = room.clone();
    let engine = Engine::new(
        EngineDeps::new(Db::open_in_memory().unwrap(), Arc::new(resolver)),
        cfg,
    );
    let big = item(LOCAL, "big", LOCAL, "out/big", Kind::File, 9 << 20);
    let copy = plan(OperationKind::Copy, LOCAL, vec![big]);
    let id = engine.add(copy, "", TransferOptions::default()).await.unwrap();
    reached(parked).await;
    assert!(being_written());
    let disk = std::fs::File::open(d.path()).unwrap();
    let waiting = tokio::spawn(async move {
        let need = Need::until_the_original_goes(1);
        let space = || async { room.space(disk.as_fd()) };
        room.claim(PHONE, need, space).await.map(|_| ())
    });
    let looks = || looks.load(Ordering::SeqCst);
    wait::eventually("it to wait", || looks() > 0).await;
    let before = looks();
    engine.cancel(id).unwrap();
    let temp = vp("out").join(&temp_name_for(b"big", id, 0)).unwrap();
    while removed.recv().await.unwrap() != temp {}
    wait::eventually("it to look again", || looks() > before).await;
    assert!(being_written() && !d.path().join("out/big").exists());
    release.send(()).unwrap();
    let waited = tokio::time::timeout(Duration::from_secs(10), waiting).await;
    waited.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_cancelled_copy_leaves_another_copy_of_the_same_files_alone() {
    let r = rig_with_photos();
    let hold = r.remote.hold_next("stat", "p/1");
    let first = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    reached(hold.reached).await;
    r.engine.set_remote_limit(REMOTE, 1);
    let second = begin(&r, photos(REMOTE, REMOTE, &["1"])).await;
    assert_eq!(state(&r, second), TransferState::Queued);
    r.engine.cancel(first).unwrap();
    assert_eq!(settled(&r.engine, second).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("q/1").unwrap(), b"1");
}

#[tokio::test]
async fn uploads_take_slots_of_their_server_only() {
    let r = rig_with_photos();
    let holds = ["p/1", "p/2"].map(|p| r.local.hold_next("stat", p));
    let uploads = begin(&r, photos(LOCAL, REMOTE, &["1", "2"])).await;
    let items = r.engine.items(uploads).unwrap();
    assert!(items.iter().all(|i| i.state == ItemState::Running));
    let here = begin(&r, photos(LOCAL, LOCAL, &["3"])).await;
    assert_eq!(settled(&r.engine, here).await.state, TransferState::Completed);
    for hold in holds {
        reached(hold.reached).await;
        hold.release.send(()).unwrap();
    }
    assert_eq!(settled(&r.engine, uploads).await.state, TransferState::Completed);
}

struct Nested;

#[async_trait::async_trait]
impl ArchiveOpener for Nested {
    fn source(&self, location: &str) -> Option<ArchiveSource> {
        let source = |location: &str, file, inside| ArchiveSource {
            location: location.into(),
            file,
            version: None,
            inside,
        };
        let outer = source("arc-outer", Uri::new(REMOTE, vp("p/outer.zip")), None);
        let inner = Uri::new("arc-outer", vp("inner.zip"));
        (location == "arc-inner").then(|| source("arc-inner", inner, Some(Box::new(outer))))
    }

    fn is_open(&self, _: &ArchiveSource) -> bool {
        true
    }

    async fn reopen(&self, _: &Engine, _: &ArchiveSource) -> Result<ArchiveHold> {
        Ok(ArchiveHold::default())
    }
}

#[tokio::test]
async fn unpacking_an_archive_inside_another_reads_the_outer_one_from_its_server() {
    let remote = MemoryProvider::default();
    remote.add_file("p/outer.zip", b"zip", 1);
    remote.add_file("p/1", b"1", 1);
    let (local, inner) = (MemoryProvider::default(), MemoryProvider::default());
    inner.add_file("f", b"f", 1);
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(local.clone()))
        .with(REMOTE, Arc::new(remote.clone()))
        .with("arc-inner", Arc::new(inner));
    let db = Db::open_in_memory().unwrap();
    let mut deps = EngineDeps::new(db, Arc::new(resolver));
    deps.archives = Some(Arc::new(Nested));
    let engine = Engine::new(deps, config());
    engine.set_remote_limit(REMOTE, 1);
    let options = TransferOptions::default;
    let hold = remote.hold_next("stat", "p/1");
    engine
        .add(photos(REMOTE, LOCAL, &["1"]), "", options())
        .await
        .unwrap();
    reached(hold.reached).await;
    let f = item("arc-inner", "f", LOCAL, "f", Kind::File, 1);
    let unpack = engine
        .add(plan(OperationKind::Extract, LOCAL, vec![f]), "", options())
        .await
        .unwrap();
    assert_eq!(engine.get(unpack).unwrap().state, TransferState::Queued);
    let delete = engine
        .add(deleting(REMOTE, &["p/outer.zip"]), "", options())
        .await
        .unwrap();
    assert_eq!(engine.get(delete).unwrap().state, COPYING);
    hold.release.send(()).unwrap();
    for id in [unpack, delete] {
        assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
    }
    assert!(local.exists("f") && !remote.exists("p/outer.zip"));
}

#[tokio::test]
async fn a_delete_waits_for_a_copy_that_is_still_being_prepared() {
    let r = rig_with_photos();
    let sources = [Uri::new(REMOTE, vp("p"))];
    let reading = r.engine.reading(OperationKind::Copy, &sources);
    let delete = begin(&r, deleting(REMOTE, &["p/1"])).await;
    assert_eq!(state(&r, delete), COPYING);
    reading.hand_over();
    drop(reading);
    assert_eq!(settled(&r.engine, delete).await.state, TransferState::Completed);

    let reading = r.engine.reading(OperationKind::Copy, &sources);
    let delete = begin(&r, deleting(REMOTE, &["p/2"])).await;
    assert_eq!(state(&r, delete), COPYING);
    drop(reading);
    assert_eq!(settled(&r.engine, delete).await.state, TransferState::Failed);
    assert!(r.remote.exists("p/2"), "the copy never came");
}

#[tokio::test]
async fn deleting_into_recently_deleted_never_waits_for_a_copy() {
    let r = rig_with_photos();
    let hold = r.local.hold_next("stat", "p/1");
    begin(&r, photos(LOCAL, REMOTE, &["1"])).await;
    reached(hold.reached).await;
    let trash = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let delete = r.engine.add(deleting(LOCAL, &["p/1"]), "", trash).await.unwrap();
    assert_eq!(settled(&r.engine, delete).await.state, TransferState::Completed);
}

fn moving(to: &str, names: &[&str]) -> Plan {
    let mut p = photos(REMOTE, to, names);
    p.kind = OperationKind::Move;
    for i in &mut p.items {
        i.dst = Uri::new(
            to,
            vp(&format!("away-{}", i.src.path.display()).replace("p/", "")),
        );
    }
    p
}

#[tokio::test]
async fn moving_files_away_waits_for_their_copy_and_goes_on_whatever_came_of_it() {
    for (to, fails) in [(REMOTE, false), (REMOTE, true), (LOCAL, false), (LOCAL, true)] {
        let r = rig_with_photos();
        if fails {
            r.remote
                .fail_next("server_copy", "p/1", Error::kind(ErrorKind::PermissionDenied));
        }
        let hold = r.remote.hold_next("stat", "p/1");
        let copy = begin(&r, photos(REMOTE, REMOTE, &["1", "2"])).await;
        reached(hold.reached).await;
        let away = begin(&r, moving(to, &["1", "2"])).await;
        assert_eq!(state(&r, away), COPYING, "{to}");
        hold.release.send(()).unwrap();
        let s = settled(&r.engine, copy).await;
        assert_eq!(s.items_failed, u64::from(fails), "{to}: {s:?}");
        let s = settled(&r.engine, away).await;
        assert_eq!(
            s.state,
            TransferState::Completed,
            "{to}, copy fails: {fails}: {s:?}"
        );
        let target = if to == LOCAL { &r.local } else { &r.remote };
        for name in ["1", "2"] {
            let moved = target.read_file(&format!("away-{name}")).unwrap();
            assert_eq!(moved, name.as_bytes(), "{to}");
            assert!(!r.remote.exists(&format!("p/{name}")), "{to}");
        }
        assert_eq!(r.remote.exists("q/1"), !fails, "{to}");
        assert_eq!(r.remote.read_file("q/2").unwrap(), b"2", "{to}");
    }
}

#[tokio::test]
async fn two_moves_of_the_same_files_never_wait_for_each_other() {
    let r = rig_with_photos();
    let hold = r.remote.hold_next("stat", "p/1");
    let first = begin(&r, moving(LOCAL, &["1"])).await;
    reached(hold.reached).await;
    let second = begin(&r, moving(REMOTE, &["1"])).await;
    assert_eq!(state(&r, first), TransferState::Running);
    assert_eq!(state(&r, second), COPYING);
    hold.release.send(()).unwrap();
    assert_eq!(settled(&r.engine, first).await.state, TransferState::Completed);
    assert_eq!(settled(&r.engine, second).await.state, TransferState::Failed);
    assert_eq!(r.local.read_file("away-1").unwrap(), b"1");
}

#[tokio::test]
async fn a_move_waits_for_a_copy_being_prepared_but_not_for_a_move_being_prepared() {
    let r = rig_with_photos();
    let _own = r.engine.reading(OperationKind::Move, &on_nas(&["p/1"]));
    let copying = r.engine.reading(OperationKind::Copy, &on_nas(&["p/1"]));
    let away = begin(&r, moving(REMOTE, &["1"])).await;
    assert_eq!(state(&r, away), COPYING);
    let hold = r.remote.hold_next("stat", "p/1");
    let copy = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    copying.hand_over();
    reached(hold.reached).await;
    assert_eq!(state(&r, away), COPYING, "the copy itself came later");
    hold.release.send(()).unwrap();
    for id in [copy, away] {
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    }
    assert!(r.remote.exists("away-1"));
}

#[tokio::test]
async fn deleting_a_file_that_is_still_being_uploaded_waits_its_turn_on_the_server() {
    let r = rig();
    r.engine.set_remote_limit(REMOTE, 1);
    r.local.add_file("f", b"hello", 1);
    r.remote.add_file("old", b"x", 1);
    let hold = r.remote.hold_next("upload_from", &part_name("f", 1, 0));
    let upload = begin(&r, copy_one("f")).await;
    reached(hold.reached).await;
    let delete = begin(&r, deleting(REMOTE, &["f"])).await;
    let other = begin(&r, deleting(REMOTE, &["old"])).await;
    assert_eq!(settled(&r.engine, other).await.state, TransferState::Completed);
    assert_eq!(state(&r, delete), TransferState::Queued);
    hold.release.send(()).unwrap();
    for id in [upload, delete] {
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    }
    assert!(!r.remote.exists("f"));
}

#[tokio::test]
async fn a_move_that_waited_for_a_copy_goes_on_after_a_restart_and_takes_no_delete_with_it() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.remote.add_file("p/1", b"1", 1);
    r.remote.add_file("p/2", b"2", 1);
    let _reading = r.engine.reading(OperationKind::Copy, &on_nas(&["p/1"]));
    let away = begin(&r, moving(REMOTE, &["1", "2"])).await;
    assert_eq!(state(&r, away), COPYING);
    let delete = begin(&r, deleting(REMOTE, &["p/2"])).await;
    r.engine.pause(delete).unwrap();
    r.engine.flush().await;
    r.engine.halt();
    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    r2.engine.load(true).await.unwrap();
    for id in [away, delete] {
        assert_eq!(settled(&r2.engine, id).await.state, TransferState::Completed);
    }
    assert!(r2.remote.exists("away-1") && r2.remote.exists("away-2"));
}

#[tokio::test]
async fn one_connection_per_server_serves_one_download_at_a_time() {
    let r = rig_with_photos();
    r.engine.set_remote_limit(REMOTE, 1);
    let hold = r.remote.hold_next("stat", "p/1");
    let first = begin(&r, photos(REMOTE, LOCAL, &["1"])).await;
    reached(hold.reached).await;
    let second = begin(&r, photos(REMOTE, LOCAL, &["2"])).await;
    let upload = begin(&r, photos(LOCAL, REMOTE, &["3"])).await;
    let here = begin(&r, photos(LOCAL, LOCAL, &["3"])).await;
    assert_eq!(settled(&r.engine, here).await.state, TransferState::Completed);
    assert_eq!(state(&r, second), TransferState::Queued);
    assert_eq!(state(&r, upload), TransferState::Queued);
    hold.release.send(()).unwrap();
    for id in [first, second, upload] {
        assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    }
}

#[tokio::test]
async fn a_move_on_a_server_never_asks_on_the_connections_of_running_uploads() {
    let r = rig();
    r.remote.add_file("a/f", b"x", 1);
    r.remote.add_file("d/g", b"y", 1);
    r.remote.add_dir("b");
    let moves = vec![
        item(REMOTE, "a/f", REMOTE, "b/f", Kind::File, 1),
        item(REMOTE, "d", REMOTE, "b/d", Kind::Dir, 0),
    ];
    let id = begin(&r, plan(OperationKind::Move, REMOTE, moves)).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    let lanes = r.remote.lanes();
    assert!(!lanes.is_empty() && !lanes.contains(&Lane::Bulk), "{lanes:?}");
}

#[tokio::test]
async fn a_move_from_the_phone_waits_its_turn_like_any_upload() {
    let r = rig();
    r.engine.set_remote_limit(REMOTE, 1);
    r.local.add_file("f", b"hello", 1);
    r.local.add_file("g", b"hello", 1);
    let hold = r.remote.hold_next("upload_from", &part_name("f", 1, 0));
    begin(&r, copy_one("f")).await;
    reached(hold.reached).await;
    let g = item(LOCAL, "g", REMOTE, "g", Kind::File, 5);
    let id = begin(&r, plan(OperationKind::Move, REMOTE, vec![g])).await;
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Queued);
    hold.release.send(()).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
}

fn part_name(name: &str, id: TransferId, seq: u32) -> String {
    String::from_utf8(temp_name_for(name.as_bytes(), id, seq)).unwrap()
}

#[tokio::test]
async fn an_upload_cancelled_while_the_server_is_away_notes_its_part_for_later() {
    let (r, kept) = rig_keeping_leftovers();
    r.local.add_file("f", b"hello", 1);
    let hold = r.remote.hold_next("upload_from", &part_name("f", 1, 0));
    let id = begin(&r, copy_one("f")).await;
    reached(hold.reached).await;
    let part = part_name("f", id, 0);
    r.remote
        .fail_next("remove_file", &part, Error::kind(ErrorKind::ConnectionLost));
    r.engine.cancel(id).unwrap();
    wait::eventually("the part to be noted", || !kept.0.lock().unwrap().is_empty()).await;
    assert_eq!(*kept.0.lock().unwrap(), [Uri::new(REMOTE, vp(&part))]);
}

#[tokio::test]
async fn a_failed_upload_notes_the_part_it_left_and_a_retry_writes_another() {
    let (r, kept) = rig_keeping_leftovers();
    r.local.add_file("f", b"hello", 1);
    let part = part_name("f", 1, 0);
    r.remote
        .fail_next("rename", &part, Error::kind(ErrorKind::PermissionDenied));
    let remote = r.remote.clone();
    let left = part.clone();
    r.remote.call_on_next("rename", &part, move || {
        remote.fail_next("remove_file", &left, Error::kind(ErrorKind::ConnectionLost));
    });
    let id = begin(&r, copy_one("f")).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert_eq!(*kept.0.lock().unwrap(), [Uri::new(REMOTE, vp(&part))]);
    r.remote.clear_calls();
    r.engine.retry_failed(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
    let touched: Vec<String> = r
        .remote
        .calls()
        .into_iter()
        .filter(|c| c.contains(&part))
        .collect();
    assert!(
        touched.is_empty(),
        "the noted part may go at any time: {touched:?}"
    );
}

#[tokio::test]
async fn a_copy_inside_a_server_cancelled_while_the_server_copies_leaves_nothing() {
    let r = rig();
    r.remote.add_file("f", b"hello", 1);
    r.remote.add_dir("d");
    let hold = r.remote.hold_next("server_copy", "f");
    let copy = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(REMOTE, "f", REMOTE, "d/f", Kind::File, 5)],
    );
    let id = begin(&r, copy).await;
    reached(hold.reached).await;
    r.engine.cancel(id).unwrap();
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Canceled);
    r.remote.clear_calls();
    hold.release.send(()).unwrap();
    let removal = format!("remove_file d/{}", part_name("f", id, 0));
    wait::eventually("the part to be removed", || r.remote.calls().contains(&removal)).await;
    assert_eq!(r.remote.paths(), ["d", "f"]);
}

#[tokio::test]
async fn a_copy_inside_a_server_resumed_while_the_server_still_copies_waits_for_that_copy() {
    let r = rig();
    r.remote.add_file("f", b"hello", 1);
    r.remote.add_dir("d");
    let hold = r.remote.hold_next("server_copy", "f");
    let copy = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(REMOTE, "f", REMOTE, "d/f", Kind::File, 5)],
    );
    let id = begin(&r, copy).await;
    reached(hold.reached).await;
    r.engine.pause(id).unwrap();
    r.remote.clear_calls();
    r.engine.resume(id).unwrap();
    let part = format!("d/{}", part_name("f", id, 0));
    let looked = || r.remote.calls().contains(&"stat f".to_owned());
    wait::eventually("the resumed copy to look at its source", looked).await;
    assert!(!r.remote.calls().contains(&format!("remove_file {part}")));
    hold.release.send(()).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.paths(), ["d", "d/f", "f"]);
}

const HOMES: &str = "nv-homes";

fn rig_with_a_folder_seen_twice() -> Rig {
    let nas = MemoryProvider::default();
    let resolver = StaticResolver::default()
        .with(HOMES, Arc::new(nas.clone()))
        .with(REMOTE, Arc::new(nas.clone()));
    let db = Db::open_in_memory().unwrap();
    let clock = ManualClock::new(1_700_000_000_000);
    let mut deps = EngineDeps::new(db.clone(), Arc::new(resolver));
    deps.clock = Arc::<ManualClock>::clone(&clock);
    Rig {
        engine: Engine::new(deps, config()),
        db,
        local: nas.clone(),
        remote: nas,
        clock,
    }
}

fn move_replacing(src: &str, dst: &str) -> Plan {
    let mut moved = item(HOMES, src, REMOTE, dst, Kind::File, 5);
    moved.resolution = Some(ConflictChoice::Replace);
    plan(OperationKind::Move, REMOTE, vec![moved])
}

#[tokio::test]
async fn moving_a_file_onto_itself_through_a_second_share_keeps_it() {
    let r = rig_with_a_folder_seen_twice();
    r.remote.add_file("f", b"hello", 1_000);
    let id = begin(&r, move_replacing("f", "f")).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.paths(), ["f"]);
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn a_move_between_servers_that_replaces_another_file_removes_its_source() {
    let r = rig_with_a_folder_seen_twice();
    r.remote.add_file("a/f", b"hello", 1_000);
    r.remote.add_file("b/f", b"older", 500);
    let id = begin(&r, move_replacing("a/f", "b/f")).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.paths(), ["a", "b", "b/f"]);
    assert_eq!(r.remote.read_file("b/f").unwrap(), b"hello");
}

#[tokio::test]
async fn cancelling_a_move_while_its_source_is_set_aside_puts_the_only_copy_back() {
    let r = rig_with_a_folder_seen_twice();
    r.remote.add_file("f", b"hello", 1_000);
    let hold = r.remote.hold_next("rename", "f");
    let id = begin(&r, move_replacing("f", "f")).await;
    reached(hold.reached).await;
    assert!(!r.remote.exists("f"), "set aside");
    r.engine.cancel(id).unwrap();
    hold.release.send(()).unwrap();
    wait::eventually("the file to be back", || r.remote.paths() == ["f"]).await;
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn a_reload_saves_items_cut_off_mid_way_as_waiting_to_start() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.local.add_file("f", b"12345", 1);
    let hold = r.remote.hold_next("stat", "f");
    let id = begin(&r, copy_one("f")).await;
    hold.reached.await.unwrap();
    r.engine.flush().await;
    let running = Store::new(db.clone()).load_all().unwrap();
    assert_eq!(running[0].items[0].state, ItemState::Running);

    let r2 = rig_on(db.clone(), r.local.clone(), r.remote.clone());
    r2.engine.load(false).await.unwrap();
    r2.engine.flush().await;
    let stored = Store::new(db).load_all().unwrap();
    assert_eq!(stored[0].id, id);
    assert_eq!(stored[0].items[0].state, ItemState::Pending);
}

#[tokio::test]
async fn pause_all_and_resume_all() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    r.local.add_file("g", b"hello", 1);
    r.engine.volume_present(LOCAL, false);
    let mut ids = Vec::new();
    for n in ["f", "g"] {
        let p = plan(
            OperationKind::Copy,
            LOCAL,
            vec![item(LOCAL, n, LOCAL, &format!("out-{n}"), Kind::File, 5)],
        );
        ids.push(begin(&r, p).await);
    }
    r.engine.pause_all();
    for id in &ids {
        assert_eq!(r.engine.get(*id).unwrap().state, TransferState::Paused);
    }
    r.engine.volume_present(LOCAL, true);
    assert_eq!(
        r.engine.get(ids[0]).unwrap().state,
        TransferState::Paused,
        "gates do not unpause"
    );
    r.engine.resume_all();
    for id in &ids {
        assert_eq!(settled(&r.engine, *id).await.state, TransferState::Completed);
    }
    assert!(r.local.exists("out-f") && r.local.exists("out-g"));
}

#[tokio::test]
async fn reordering_changes_which_transfer_starts_first() {
    let r = rig();
    for n in ["a", "b", "c"] {
        r.local.add_file(n, b"hello", 1);
    }
    r.engine.volume_present(LOCAL, false);
    let mut ids = Vec::new();
    for n in ["a", "b", "c"] {
        let p = plan(
            OperationKind::Copy,
            LOCAL,
            vec![item(LOCAL, n, LOCAL, &format!("out-{n}"), Kind::File, 5)],
        );
        ids.push(begin(&r, p).await);
    }
    let positions = |e: &Engine| -> Vec<TransferId> { e.list().iter().map(|s| s.id).collect() };
    assert_eq!(positions(&r.engine), ids);
    assert!(r.engine.move_to_top(ids[2]));
    assert_eq!(positions(&r.engine), vec![ids[2], ids[0], ids[1]]);
    assert!(r.engine.move_down(ids[2]));
    assert!(r.engine.move_up(ids[1]));
    assert_eq!(positions(&r.engine), vec![ids[0], ids[1], ids[2]]);
    assert!(!r.engine.move_up(ids[0]));
    assert!(r.engine.move_to_top(ids[2]));

    r.engine.volume_present(LOCAL, true);
    for id in &ids {
        settled(&r.engine, *id).await;
    }
    let order: Vec<String> = r
        .local
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("stat out-"))
        .collect();
    assert_eq!(order[0], "stat out-c", "{order:?}");
    assert_eq!(order[1], "stat out-a", "{order:?}");
}

#[tokio::test]
async fn deletes_children_first_and_can_use_the_trasher() {
    struct Recorder(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl Trasher for Recorder {
        async fn trash(&self, uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            self.0.lock().unwrap().push(uri.path.display());
            Ok(true)
        }
    }

    let r = rig();
    r.local.add_file("d/e/f", b"12345", 1);
    r.local.add_file("d/g", b"1", 1);
    let items = vec![
        item(LOCAL, "d", LOCAL, "d", Kind::Dir, 0),
        item(LOCAL, "d/e", LOCAL, "d/e", Kind::Dir, 0),
        item(LOCAL, "d/e/f", LOCAL, "d/e/f", Kind::File, 5),
        item(LOCAL, "d/g", LOCAL, "d/g", Kind::File, 1),
    ];
    let id = begin(&r, plan(OperationKind::Delete, LOCAL, items.clone())).await;
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_done), (TransferState::Completed, 4), "{s:?}");
    assert!(r.local.paths().is_empty());

    let rec = Arc::new(Recorder(Mutex::default()));
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        config(),
        Some(Arc::<Recorder>::clone(&rec)),
    );
    r.local.add_file("d/e/f", b"12345", 1);
    let opts = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let id = r
        .engine
        .add(plan(OperationKind::Delete, LOCAL, items), "", opts)
        .await
        .unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_done), (TransferState::Completed, 4));
    assert_eq!(
        *rec.0.lock().unwrap(),
        vec!["d".to_owned()],
        "only the root is trashed"
    );
}

#[tokio::test]
async fn persistence_reload_brings_unfinished_transfers_back_paused() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.local.add_file("done", b"hello", 1);
    r.local.add_file("ask", b"new!!", 1);
    r.remote.add_file("ask", b"old", 1);
    let done = begin(&r, copy_one("done")).await;
    settled(&r.engine, done).await;
    let ask = r
        .engine
        .add(copy_one("ask"), "Copy ask", TransferOptions::default())
        .await
        .unwrap();
    in_state(&r.engine, ask, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.flush().await;

    let r2 = rig_on(db.clone(), r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(false).await.unwrap(), 1);
    let list = r2.engine.list();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].state, TransferState::Completed);
    assert_eq!((list[0].items_done, list[0].bytes_done), (1, 5));
    assert_eq!(list[1].state, TransferState::Paused);
    assert_eq!(list[1].title, "Copy ask");
    let items = r2.engine.items(ask).unwrap();
    assert_eq!(items[0].state, ItemState::NeedsAnswer);
    assert!(items[0].plan.conflict.is_some(), "the question survived");
    assert_eq!(r2.engine.pending_summary(), 1);
    assert!(!r2.engine.is_busy(), "paused transfers hold no KeepAlive");
    assert_eq!(r2.remote.read_file("ask").unwrap(), b"old");

    r2.engine.resume(ask).unwrap();
    in_state(&r2.engine, ask, TransferState::Waiting(WaitReason::Question)).await;
    r2.engine.answer(ask, 0, ConflictChoice::Replace, false).unwrap();
    assert_eq!(settled(&r2.engine, ask).await.state, TransferState::Completed);
    assert_eq!(r2.remote.read_file("ask").unwrap(), b"new!!");
    r2.engine.flush().await;

    let r3 = rig_on(db, r.local.clone(), r.remote.clone());
    assert_eq!(r3.engine.load(true).await.unwrap(), 0);
    assert!(r3
        .engine
        .list()
        .iter()
        .all(|s| s.state == TransferState::Completed));
}

#[tokio::test]
async fn auto_resume_runs_unfinished_work_after_a_restart() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.local.add_file("f", b"hello", 1);
    r.engine.volume_present(LOCAL, false);
    let id = begin(&r, copy_one("f")).await;
    r.engine.flush().await;
    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(true).await.unwrap(), 1);
    assert_eq!(settled(&r2.engine, id).await.state, TransferState::Completed);
    assert_eq!(r2.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn failed_transfers_reload_with_their_items_for_retry() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.local.add_file("f", b"hello", 1);
    r.local
        .fail_next("download_into", "f", Error::kind(ErrorKind::PermissionDenied));
    let id = begin(&r, copy_one("f")).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    r.engine.flush().await;
    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    r2.engine.load(false).await.unwrap();
    assert_eq!(r2.engine.get(id).unwrap().state, TransferState::Failed);
    r2.engine.retry_failed(id).unwrap();
    assert_eq!(settled(&r2.engine, id).await.state, TransferState::Completed);
    assert_eq!(r2.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn history_is_purged_after_the_retention() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_on(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    r.local.add_file("f", b"hello", 1);
    let id = begin(&r, copy_one("f")).await;
    settled(&r.engine, id).await;
    r.clock.advance(29 * 86_400_000);
    assert_eq!(r.engine.purge_history().await.unwrap(), 0);
    r.engine.flush().await;
    let kept = rig_with(
        db.clone(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        EngineConfig {
            retention_days: 7,
            ..config()
        },
        None,
    );
    kept.clock.advance(29 * 86_400_000);
    kept.engine.keep_history_for(30);
    kept.engine.load(false).await.unwrap();
    assert!(
        kept.engine.get(id).is_some(),
        "the chosen days count, not the first ones"
    );
    assert!(r.engine.get(id).is_some());
    r.clock.advance(2 * 86_400_000);
    assert_eq!(r.engine.purge_history().await.unwrap(), 1);
    assert!(r.engine.get(id).is_none());
    let n: i64 = db
        .lock()
        .query_row("SELECT count(*) FROM transfers", [], |row| row.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn forgetting_history_rows() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let id = begin(&r, copy_one("f")).await;
    settled(&r.engine, id).await;
    r.engine.forget(id).unwrap();
    assert!(r.engine.get(id).is_none());
    assert_eq!(r.engine.forget(id).unwrap_err().kind, ErrorKind::NotFound);
    r.engine.flush().await;
    let n: i64 =
        r.db.lock()
            .query_row("SELECT count(*) FROM transfers", [], |row| row.get(0))
            .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn progress_events_count_bytes_up_to_the_file_size() {
    let cfg = EngineConfig {
        progress_event_interval_ms: 0,
        ..EngineConfig::default()
    };
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        cfg,
        None,
    );
    r.local.add_file("f", b"hello", 1);
    let mut rx = r.engine.subscribe();
    let id = begin(&r, copy_one("f")).await;
    settled(&r.engine, id).await;
    let bytes: Vec<u64> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            TransferEvent::Progress {
                id: i, bytes_done, ..
            } if i == id => Some(bytes_done),
            _ => None,
        })
        .collect();
    assert_eq!(bytes.last(), Some(&5), "{bytes:?}");
    assert!(bytes.windows(2).all(|w| w[0] <= w[1]), "{bytes:?}");
}

#[tokio::test]
async fn progress_and_speed_go_on_after_the_clock_jumps_back() {
    let r = rig();
    r.local.add_file("f1", b"hello", 1);
    r.local.add_file("f2", b"hello", 1);
    let hold = r.remote.hold_next("stat", "f2");
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "f1", REMOTE, "f1", Kind::File, 5),
            item(LOCAL, "f2", REMOTE, "f2", Kind::File, 5),
        ],
    );
    let id = begin(&r, p).await;
    hold.reached.await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        r.engine.wait_for(id, |s| s.items_done == 1),
    )
    .await
    .expect("f1 lands")
    .unwrap();
    let mut rx = r.engine.subscribe();
    r.clock.set(1_700_000_000_000 - 60_000);
    r.clock.advance(1_000);
    hold.release.send(()).unwrap();
    settled(&r.engine, id).await;
    let rates: Vec<u64> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            TransferEvent::Progress { id: i, rate, .. } if i == id => Some(rate),
            _ => None,
        })
        .collect();
    assert!(!rates.is_empty(), "no progress after the jump");
    assert!(rates.iter().any(|r| *r > 0), "speed froze: {rates:?}");
}

#[tokio::test]
async fn items_since_hands_out_only_the_items_that_changed() {
    let r = rig();
    for n in ["f1", "f2", "f3"] {
        r.local.add_file(n, b"hello", 1);
    }
    let hold = r.remote.hold_next("stat", "f3");
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        ["f1", "f2", "f3"]
            .iter()
            .map(|n| item(LOCAL, n, REMOTE, n, Kind::File, 5))
            .collect(),
    );
    let id = begin(&r, p).await;
    let first = r.engine.items_since(id, 0).unwrap();
    assert!(first.all);
    let names: Vec<String> = first.items.iter().map(|i| i.plan.src.path.display()).collect();
    assert_eq!(names, ["f1", "f2", "f3"]);
    hold.reached.await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        r.engine.wait_for(id, |s| s.items_done == 2),
    )
    .await
    .expect("f1 and f2 land")
    .unwrap();
    let mid = r.engine.items_since(id, 0).unwrap();
    let quiet = r.engine.items_since(id, mid.rev).unwrap();
    assert_eq!((quiet.all, quiet.items.len(), quiet.rev), (false, 0, mid.rev));
    hold.release.send(()).unwrap();
    settled(&r.engine, id).await;
    let last = r.engine.items_since(id, mid.rev).unwrap();
    assert!(!last.all && last.rev > mid.rev);
    let seqs: Vec<u32> = last.items.iter().map(|i| i.seq).collect();
    assert_eq!(seqs, [2], "only f3 changed");
    assert_eq!(last.items[0].state, ItemState::Done);
    assert_eq!(
        r.engine.items_since(id + 1, 0).unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn items_since_hands_out_every_item_of_a_transfer_newer_than_the_reader() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let a = begin(&r, copy_one("f")).await;
    settled(&r.engine, a).await;
    let seen = r.engine.items_since(a, 0).unwrap().rev;
    let b = begin(&r, copy_one("f")).await;
    let fresh = r.engine.items_since(b, seen).unwrap();
    assert!(fresh.all, "a reader of another transfer gets all of this one");
    assert_eq!(fresh.items.len(), 1);
}

#[tokio::test]
async fn unknown_locations_fail_the_item_not_the_engine() {
    let r = rig();
    let p = plan(
        OperationKind::Copy,
        "nowhere",
        vec![item(LOCAL, "f", "nowhere", "f", Kind::File, 5)],
    );
    let id = begin(&r, p).await;
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_failed), (TransferState::Failed, 1));
    assert!(r.engine.items(id).unwrap()[0]
        .error
        .as_deref()
        .unwrap()
        .contains("nowhere"));
}

#[tokio::test]
async fn an_empty_plan_completes_at_once() {
    let r = rig();
    let id = r
        .engine
        .add(
            plan(OperationKind::Copy, LOCAL, vec![]),
            "Nothing",
            TransferOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Completed);
    assert_eq!(r.engine.get(id + 1), None);
    assert_eq!(r.engine.items(id + 1).unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(r.engine.pause(id + 1).unwrap_err().kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn the_local_limit_caps_parallel_items_at_two() {
    let r = rig();
    let mut items = Vec::new();
    for n in 0..6 {
        r.local.add_file(&format!("f{n}"), b"hello", 1);
        items.push(item(
            LOCAL,
            &format!("f{n}"),
            LOCAL,
            &format!("g{n}"),
            Kind::File,
            5,
        ));
    }
    let id = begin(&r, plan(OperationKind::Copy, LOCAL, items)).await;
    let running = r
        .engine
        .items(id)
        .unwrap()
        .iter()
        .filter(|i| i.state == ItemState::Running)
        .count();
    assert_eq!(running, 2);
    assert_eq!(settled(&r.engine, id).await.items_done, 6);
}

#[tokio::test]
async fn a_remote_limit_applies_to_remote_destinations() {
    let r = rig();
    r.engine.set_remote_limit(REMOTE, 1);
    let mut items = Vec::new();
    for n in 0..6 {
        r.local.add_file(&format!("f{n}"), b"hello", 1);
        items.push(item(
            LOCAL,
            &format!("f{n}"),
            REMOTE,
            &format!("g{n}"),
            Kind::File,
            5,
        ));
    }
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    let running = r
        .engine
        .items(id)
        .unwrap()
        .iter()
        .filter(|i| i.state == ItemState::Running)
        .count();
    assert_eq!(running, 1);
    assert_eq!(settled(&r.engine, id).await.items_done, 6);
}

#[tokio::test]
async fn persisted_rows_follow_the_state_changes() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let id = begin(&r, copy_one("f")).await;
    settled(&r.engine, id).await;
    r.engine.flush().await;
    let (state, done, finished): (String, i64, Option<i64>) =
        r.db.lock()
            .query_row(
                "SELECT state, items_done, finished_ms FROM transfers WHERE id=?",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
    assert_eq!((state.as_str(), done), ("completed", 1));
    assert_eq!(finished, Some(1_700_000_000_000));
    let item_state: String =
        r.db.lock()
            .query_row(
                "SELECT state FROM transfer_items WHERE transfer_id=?",
                [id],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(item_state, "done");
}

struct Parking {
    inner: LocalProvider,
    park: Mutex<Option<(tokio::sync::oneshot::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    removed: tokio::sync::mpsc::UnboundedSender<VPath>,
}

#[async_trait::async_trait]
impl Provider for Parking {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn list(&self, dir: &VPath, lane: Lane, out: tokio::sync::mpsc::Sender<Vec<Entry>>) -> Result<()> {
        self.inner.list(dir, lane, out).await
    }
    async fn stat(&self, path: &VPath, follow: bool, lane: Lane) -> Result<Entry> {
        self.inner.stat(path, follow, lane).await
    }
    async fn read_link(&self, path: &VPath) -> Result<Vec<u8>> {
        self.inner.read_link(path).await
    }
    async fn make_dir(&self, path: &VPath, exclusive: bool) -> Result<()> {
        self.inner.make_dir(path, exclusive).await
    }
    async fn make_file(&self, path: &VPath) -> Result<()> {
        self.inner.make_file(path).await
    }
    async fn remove_file(&self, path: &VPath) -> Result<()> {
        let res = self.inner.remove_file(path).await;
        self.removed.send(path.clone()).ok();
        res
    }
    async fn remove_dir(&self, path: &VPath) -> Result<()> {
        self.inner.remove_dir(path).await
    }
    async fn rename(&self, from: &VPath, to: &VPath, mode: RenameMode) -> Result<()> {
        self.inner.rename(from, to, mode).await
    }
    async fn set_attributes(&self, path: &VPath, changes: AttributeChanges) -> Result<()> {
        self.inner.set_attributes(path, changes).await
    }
    async fn make_symlink(&self, target: &[u8], link: &VPath) -> Result<()> {
        self.inner.make_symlink(target, link).await
    }
    async fn make_hardlink(&self, existing: &VPath, new_path: &VPath) -> Result<()> {
        self.inner.make_hardlink(existing, new_path).await
    }
    async fn open_read(&self, path: &VPath, lane: Lane) -> Result<Box<dyn ReadHandle>> {
        self.inner.open_read(path, lane).await
    }
    async fn upload_from(
        &self,
        src: OwnedFd,
        dst: &VPath,
        opts: WriteOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.inner.upload_from(src, dst, opts, progress).await
    }
    async fn download_into(
        &self,
        src: &VPath,
        dst: OwnedFd,
        opts: ReadOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.inner.download_into(src, dst, opts, progress).await
    }
    async fn server_copy(
        &self,
        from: &VPath,
        to: &VPath,
        opts: CopyOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        let park = Mutex::new(self.park.lock().unwrap().take());
        let parked: ProgressSink = Arc::new(move |done, total| {
            let parked = park.lock().unwrap().take();
            if let Some((reached, release)) = parked {
                reached.send(()).ok();
                release.recv().ok();
            }
            progress(done, total);
        });
        self.inner.server_copy(from, to, opts, parked).await
    }
    async fn checksum(&self, path: &VPath, algorithm: &str) -> Result<Vec<u8>> {
        self.inner.checksum(path, algorithm).await
    }
    async fn space(&self, dir: &VPath) -> Result<SpaceInfo> {
        self.inner.space(dir).await
    }
}

#[tokio::test]
async fn cancel_mid_copy_stops_the_copy_and_leaves_no_temporary() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("big"), vec![7u8; 9 << 20]).unwrap();
    std::fs::create_dir(d.path().join("out")).unwrap();
    let sem = new_io_semaphore();
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let (removed_tx, mut removed) = tokio::sync::mpsc::unbounded_channel();
    let folder = Parking {
        inner: LocalProvider::new(d.path().to_path_buf()).with_semaphore(Arc::clone(&sem)),
        park: Mutex::new(Some((reached_tx, release_rx))),
        removed: removed_tx,
    };
    let resolver = StaticResolver::default().with(LOCAL, Arc::new(folder));
    let db = Db::open_in_memory().unwrap();
    let engine = Engine::new(EngineDeps::new(db.clone(), Arc::new(resolver)), config());
    let copy = plan(
        OperationKind::Copy,
        LOCAL,
        vec![item(LOCAL, "big", LOCAL, "out/big", Kind::File, 9 << 20)],
    );
    let id = engine.add(copy, "", TransferOptions::default()).await.unwrap();
    let wait = Duration::from_secs(10);
    tokio::time::timeout(wait, reached).await.unwrap().unwrap();
    let temp = vp("out").join(&temp_name_for(b"big", id, 0)).unwrap();
    assert_eq!(
        removed.try_recv().unwrap(),
        temp,
        "copy clears a stale temporary first"
    );
    engine.cancel(id).unwrap();
    while tokio::time::timeout(wait, removed.recv()).await.unwrap().unwrap() != temp {}
    release.send(()).unwrap();
    let all = sem.acquire_many(IO_PERMITS.to_u32());
    drop(tokio::time::timeout(wait, all).await.unwrap());
    let left: Vec<_> = std::fs::read_dir(d.path().join("out")).unwrap().collect();
    assert!(left.is_empty(), "left behind: {left:?}");
    let s = engine.get(id).unwrap();
    assert_eq!(s.state, TransferState::Canceled);
    assert_eq!(s.bytes_done, 0, "progress after cancel counts no dropped bytes");
    assert_eq!(engine.items(id).unwrap()[0].state, ItemState::Pending);
    engine.flush().await;
    let stored: String = db
        .lock()
        .query_row(
            "SELECT state FROM transfer_items WHERE transfer_id=?",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, "pending", "the stored item stops running with the cancel");
}

#[tokio::test]
async fn phone_files_go_to_another_location_without_a_scratch_copy() {
    use lautta_core::provider::local::LocalProvider;
    let (a, b, cache) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let scratch = cache.path().join("scratch");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(a.path().join("big.bin"), &data).unwrap();
    std::fs::write(a.path().join("moved.bin"), b"moved").unwrap();
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(LocalProvider::new(a.path().to_path_buf())))
        .with(
            "user-pictures",
            Arc::new(LocalProvider::new(b.path().to_path_buf())),
        );
    let deps = EngineDeps::new(Db::open_in_memory().unwrap(), Arc::new(resolver));
    let engine = Engine::new(
        deps,
        EngineConfig {
            scratch_dir: scratch.clone(),
            ..config()
        },
    );
    for (kind, name, size) in [
        (OperationKind::Copy, "big.bin", data.len() as u64),
        (OperationKind::Move, "moved.bin", 5),
    ] {
        let p = plan(
            kind,
            "user-pictures",
            vec![item(LOCAL, name, "user-pictures", name, Kind::File, size)],
        );
        let id = engine.add(p, "t", TransferOptions::default()).await.unwrap();
        let s = settled(&engine, id).await;
        assert_eq!(s.state, TransferState::Completed, "{name}: {s:?}");
    }
    assert_eq!(std::fs::read(b.path().join("big.bin")).unwrap(), data);
    assert_eq!(std::fs::read(b.path().join("moved.bin")).unwrap(), b"moved");
    assert!(!a.path().join("moved.bin").exists(), "a move removes its source");
    assert!(a.path().join("big.bin").exists());
    assert!(!scratch.exists(), "no scratch file was needed");
}

async fn settled_or_asking(e: &Engine, id: TransferId) -> TransferSummary {
    let end = |s: &TransferSummary| {
        s.state.is_finished() || s.state == TransferState::Waiting(WaitReason::Question)
    };
    tokio::time::timeout(Duration::from_secs(10), e.wait_for(id, end))
        .await
        .expect("transfer settles")
        .unwrap()
}

async fn pause_during_last_step(op: &str, path: &str, p: Plan) {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let hold = r.remote.hold_next(op, path);
    let id = begin(&r, p).await;
    hold.reached.await.unwrap();
    r.engine.pause(id).unwrap();
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Paused);
    drop(hold.release);
    r.engine.resume(id).unwrap();
    let s = settled_or_asking(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r.engine.items(id));
    assert_eq!(s.items_done, s.items_total);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_during_the_final_rename_does_not_ask_about_its_own_file() {
    let temp = String::from_utf8(temp_name_for(b"f", 1, 0)).unwrap();
    pause_during_last_step("rename", &temp, copy_one("f")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_while_a_folder_is_made_does_not_ask_about_it() {
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
            item(LOCAL, "f", REMOTE, "d/f", Kind::File, 5),
        ],
    );
    pause_during_last_step("make_dir", "d", p).await;
}

#[tokio::test]
async fn a_folder_item_is_saved_as_started_before_its_folder_is_made() {
    let r = rig();
    r.local.add_dir("d");
    let saved = Arc::new(Mutex::new(None));
    let (db, seen) = (r.db.clone(), Arc::clone(&saved));
    r.remote.call_on_next("make_dir", "d", move || {
        let stored = Store::new(db).load_all().unwrap();
        *seen.lock().unwrap() = Some(stored[0].items[0].temp_name.is_some());
    });
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0)],
    );
    let id = begin(&r, p).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(*saved.lock().unwrap(), Some(true));
}

#[tokio::test]
async fn keep_both_on_a_running_folder_leaves_a_same_named_folder_where_it_was() {
    let r = rig();
    r.local.add_file("x/Camera/a", b"aaaaa", 1);
    r.local.add_file("y/Camera/b", b"bbbbb", 1);
    r.remote.add_dir("dst/Camera");
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "x/Camera", REMOTE, "dst/Camera", Kind::Dir, 0),
            item(LOCAL, "x/Camera/a", REMOTE, "dst/Camera/a", Kind::File, 5),
            item(LOCAL, "y/Camera", REMOTE, "dst/Camera", Kind::Dir, 0),
            item(LOCAL, "y/Camera/b", REMOTE, "dst/Camera/b", Kind::File, 5),
        ],
    );
    let id = begin(&r, p).await;
    let asks = |seq: u32| r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == seq);
    wait::eventually("a question about the first folder", || asks(0)).await;
    r.engine.answer(id, 0, ConflictChoice::KeepBoth, false).unwrap();
    wait::eventually("a question about the second folder", || asks(2)).await;
    let items = r.engine.items(id).unwrap();
    let dsts: Vec<String> = items[2..].iter().map(|i| i.plan.dst.path.display()).collect();
    assert_eq!(dsts, ["dst/Camera", "dst/Camera/b"]);
    r.engine.answer(id, 2, ConflictChoice::Merge, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("dst/Camera 2/a").unwrap(), b"aaaaa");
    assert_eq!(r.remote.read_file("dst/Camera/b").unwrap(), b"bbbbb");
    assert!(!r.remote.exists("dst/Camera 2/b"));
}

#[tokio::test]
async fn a_merged_folder_whose_files_were_all_skipped_counts_as_skipped() {
    let r = rig();
    r.local.add_file("d/a", b"new!!", 1);
    r.remote.add_file("d/a", b"old!!", 1);
    let p = plan(
        OperationKind::Move,
        REMOTE,
        vec![
            item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
            item(LOCAL, "d/a", REMOTE, "d/a", Kind::File, 5),
        ],
    );
    let id = begin(&r, p).await;
    let asks = |seq: u32| r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == seq);
    wait::eventually("a question about the folder", || asks(0)).await;
    r.engine.answer(id, 0, ConflictChoice::Merge, false).unwrap();
    wait::eventually("a question about its file", || asks(1)).await;
    r.engine.answer(id, 1, ConflictChoice::Skip, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_total, s.items_skipped),
        (TransferState::Completed, 2, 2)
    );
    assert!(r.local.exists("d/a"), "nothing moved");
    assert_eq!(r.remote.read_file("d/a").unwrap(), b"old!!");
}

#[tokio::test]
async fn a_failed_task_retried_after_the_update_keeps_its_earlier_skips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lautta.db");
    let r = rig_on(
        Db::open(&path).unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
    );
    r.local.add_file("bad", b"12345", 1);
    r.local.add_file("keep", b"new!!", 1);
    r.remote.add_file("keep", b"old!!", 1);
    for _ in 0..4 {
        r.local.fail_next("stat", "bad", Error::kind(ErrorKind::TimedOut));
    }
    let items = vec![
        item(LOCAL, "bad", REMOTE, "bad", Kind::File, 5),
        item(LOCAL, "keep", REMOTE, "keep", Kind::File, 5),
    ];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    let asks = || r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == 1);
    wait::eventually("a question about keep", asks).await;
    r.engine.answer(id, 1, ConflictChoice::Skip, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    r.engine.flush().await;
    r.db.lock()
        .execute_batch(
            "DROP TABLE archive_parts; \
             ALTER TABLE transfers DROP COLUMN items_skipped; \
             PRAGMA user_version = 12;",
        )
        .unwrap();

    let r2 = rig_on(Db::open(&path).unwrap(), r.local.clone(), r.remote.clone());
    r2.engine.load(false).await.unwrap();
    r2.engine.retry_failed(id).unwrap();
    let s = settled(&r2.engine, id).await;
    assert_eq!(
        (s.state, s.items_done, s.items_skipped),
        (TransferState::Completed, 2, 1)
    );
    assert_eq!(r2.remote.read_file("bad").unwrap(), b"12345");
    assert_eq!(r2.remote.read_file("keep").unwrap(), b"old!!");
}

#[tokio::test]
async fn a_folder_kept_both_while_running_is_saved_under_its_new_name_before_it_is_made() {
    let r = rig();
    r.local.add_dir("d");
    r.remote.add_dir("d");
    let saved = Arc::new(Mutex::new(None));
    let (db, seen) = (r.db.clone(), Arc::clone(&saved));
    r.remote.call_on_next("make_dir", "d 2", move || {
        let stored = Store::new(db).load_all().unwrap();
        let it = &stored[0].items[0];
        *seen.lock().unwrap() = Some((it.plan.dst.path.display(), it.temp_name.is_some()));
    });
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0)],
    );
    let id = begin(&r, p).await;
    let asking = settled_or_asking(&r.engine, id).await;
    assert_eq!(asking.state, TransferState::Waiting(WaitReason::Question));
    r.engine.answer(id, 0, ConflictChoice::KeepBoth, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(*saved.lock().unwrap(), Some(("d 2".to_owned(), true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_restarted_after_a_crash_does_not_ask_about_the_folder_it_made() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
            item(LOCAL, "f", REMOTE, "d/f", Kind::File, 5),
        ],
    );
    let hold = r.remote.hold_next("make_dir", "d");
    let id = begin(&r, p).await;
    hold.reached.await.unwrap();

    let r2 = rig_on(r.db.clone(), r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(true).await.unwrap(), 1);
    let s = settled_or_asking(&r2.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r2.engine.items(id));
    assert_eq!(r2.remote.read_file("d/f").unwrap(), b"hello");
    assert!(!r2.remote.exists("d 2"));
    drop(hold.release);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_while_an_item_goes_to_the_trash_trashes_it_once() {
    struct PausingTrash(std::sync::OnceLock<Engine>, Mutex<u32>);
    #[async_trait::async_trait]
    impl Trasher for PausingTrash {
        async fn trash(&self, _uri: &Uri, how: &TrashWatch<'_>) -> Result<bool> {
            assert!((how.commit)(true));
            *self.1.lock().unwrap() += 1;
            self.0.get().unwrap().pause(1).unwrap();
            Ok(true)
        }
    }
    let trash = Arc::new(PausingTrash(std::sync::OnceLock::new(), Mutex::default()));
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        config(),
        Some(Arc::<PausingTrash>::clone(&trash)),
    );
    trash.0.set(r.engine.clone()).ok();
    r.local.add_file("f", b"hello", 1);
    let opts = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let items = vec![item(LOCAL, "f", LOCAL, "f", Kind::File, 5)];
    let id = r
        .engine
        .add(plan(OperationKind::Delete, LOCAL, items), "", opts)
        .await
        .unwrap();
    in_state(&r.engine, id, TransferState::Paused).await;
    r.engine.resume(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(*trash.1.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_final_rename_that_fails_and_retries_can_be_paused_again() {
    let cfg = EngineConfig {
        backoff_base: Duration::from_millis(100),
        ..EngineConfig::default()
    };
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        cfg,
        None,
    );
    r.local.add_file("f", b"hello", 1);
    let temp = String::from_utf8(temp_name_for(b"f", 1, 0)).unwrap();
    r.remote
        .fail_next("rename", &temp, Error::kind(ErrorKind::TimedOut));
    let id = begin(&r, copy_one("f")).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while r.engine.items(id).unwrap()[0].attempts == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    r.engine.pause(id).unwrap();
    assert_eq!(
        r.engine.items(id).unwrap()[0].state,
        ItemState::Pending,
        "abortable again"
    );
    r.engine.resume(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
}

async fn pause_after_fallback(
    r: Rig,
    hold: lautta_core::provider::memory::Hold,
    p: Plan,
    opts: TransferOptions,
) {
    let id = r.engine.add(p, "", opts).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), hold.reached)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "held step not reached: {:?} {:?}",
                r.engine.items(id),
                r.local.calls()
            )
        })
        .unwrap();
    r.engine.pause(id).unwrap();
    assert_eq!(
        r.engine.items(id).unwrap()[0].state,
        ItemState::Pending,
        "abortable again"
    );
    drop(hold.release);
    r.engine.resume(id).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_that_falls_back_to_copying_can_be_paused() {
    let streams = MemoryProvider::new(Capabilities::with(&[cap::WRITE]));
    let r = rig_on(Db::open_in_memory().unwrap(), streams, MemoryProvider::default());
    r.local.add_file("f", b"hello", 1);
    r.local
        .fail_next("rename", "f", Error::kind(ErrorKind::CrossesDevice));
    let temp = String::from_utf8(temp_name_for(b"g", 1, 0)).unwrap();
    let hold = r.local.hold_next("stat", &temp);
    let p = plan(
        OperationKind::Move,
        LOCAL,
        vec![item(LOCAL, "f", LOCAL, "g", Kind::File, 5)],
    );
    let local = r.local.clone();
    pause_after_fallback(r, hold, p, TransferOptions::default()).await;
    assert!(local.exists("g") && !local.exists("f"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_the_trash_declines_can_be_paused() {
    struct Declines;
    #[async_trait::async_trait]
    impl Trasher for Declines {
        async fn trash(&self, _uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            Ok(false)
        }
    }
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        config(),
        Some(Arc::new(Declines)),
    );
    r.local.add_file("f", b"hello", 1);
    let hold = r.local.hold_next("remove_file", "f");
    let opts = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let p = plan(
        OperationKind::Delete,
        LOCAL,
        vec![item(LOCAL, "f", LOCAL, "f", Kind::File, 5)],
    );
    let local = r.local.clone();
    pause_after_fallback(r, hold, p, opts).await;
    assert!(!local.exists("f"));
}

#[tokio::test]
async fn trashing_an_item_already_gone_counts_as_done() {
    struct Gone(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl Trasher for Gone {
        async fn trash(&self, uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            self.0.lock().unwrap().push(uri.path.display());
            Err(Error::kind(ErrorKind::NotFound))
        }
    }
    let gone = Arc::new(Gone(Mutex::default()));
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        config(),
        Some(Arc::<Gone>::clone(&gone)),
    );
    let opts = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let items = vec![
        item(LOCAL, "d", LOCAL, "d", Kind::Dir, 0),
        item(LOCAL, "d/a", LOCAL, "d/a", Kind::File, 5),
        item(LOCAL, "f", LOCAL, "f", Kind::File, 5),
    ];
    let id = r
        .engine
        .add(plan(OperationKind::Delete, LOCAL, items), "", opts)
        .await
        .unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_done, s.items_failed),
        (TransferState::Completed, 3, 0),
        "{s:?}"
    );
    let mut asked = gone.0.lock().unwrap().clone();
    asked.sort();
    assert_eq!(asked, ["d", "f"], "the child of a gone folder is not asked for");
}

#[tokio::test]
async fn a_trash_that_loses_track_of_an_item_still_there_fails_it() {
    struct Gone;
    #[async_trait::async_trait]
    impl Trasher for Gone {
        async fn trash(&self, _uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            Err(Error::kind(ErrorKind::NotFound))
        }
    }
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        config(),
        Some(Arc::new(Gone)),
    );
    r.local.add_file("d/a", b"hello", 1);
    let opts = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let items = vec![
        item(LOCAL, "d", LOCAL, "d", Kind::Dir, 0),
        item(LOCAL, "d/a", LOCAL, "d/a", Kind::File, 5),
    ];
    let id = r
        .engine
        .add(plan(OperationKind::Delete, LOCAL, items), "", opts)
        .await
        .unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Failed, "{s:?}");
    assert_eq!(r.engine.items(id).unwrap()[0].state, ItemState::Failed);
    assert!(r.local.exists("d/a"));
}

#[tokio::test]
async fn a_trash_that_fails_for_another_reason_still_fails_the_item() {
    struct Refuses;
    #[async_trait::async_trait]
    impl Trasher for Refuses {
        async fn trash(&self, _uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            Err(Error::kind(ErrorKind::PermissionDenied))
        }
    }
    let r = rig_with(
        Db::open_in_memory().unwrap(),
        MemoryProvider::default(),
        MemoryProvider::default(),
        config(),
        Some(Arc::new(Refuses)),
    );
    r.local.add_file("f", b"hello", 1);
    let opts = TransferOptions {
        trash: true,
        ..TransferOptions::default()
    };
    let p = plan(
        OperationKind::Delete,
        LOCAL,
        vec![item(LOCAL, "f", LOCAL, "f", Kind::File, 5)],
    );
    let id = r.engine.add(p, "", opts).await.unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!((s.state, s.items_failed), (TransferState::Failed, 1), "{s:?}");
    assert!(r.local.exists("f"));
}

#[tokio::test]
async fn loading_stored_tasks_leaves_a_running_transfer_to_its_one_run() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("big"), vec![7u8; 9 << 20]).unwrap();
    std::fs::create_dir(d.path().join("out")).unwrap();
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let (removed_tx, _removed) = tokio::sync::mpsc::unbounded_channel();
    let folder = Parking {
        inner: LocalProvider::new(d.path().to_path_buf()),
        park: Mutex::new(Some((reached_tx, release_rx))),
        removed: removed_tx,
    };
    let resolver = StaticResolver::default().with(LOCAL, Arc::new(folder));
    let engine = Engine::new(
        EngineDeps::new(Db::open_in_memory().unwrap(), Arc::new(resolver)),
        config(),
    );
    let copy = plan(
        OperationKind::Copy,
        LOCAL,
        vec![item(LOCAL, "big", LOCAL, "out/big", Kind::File, 9 << 20)],
    );
    let id = engine.add(copy, "", TransferOptions::default()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        engine.load(true).await.unwrap(),
        0,
        "running transfer is not adopted again"
    );
    assert_eq!(engine.get(id).unwrap().state, TransferState::Running);
    release.send(()).unwrap();
    let s = settled(&engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{s:?}");
    assert_eq!(engine.list().len(), 1);
    assert_eq!(std::fs::read(d.path().join("out/big")).unwrap().len(), 9 << 20);
}

async fn stuck_in_backoff_with_a_partial(r: &Rig, name: &str) -> (TransferId, String) {
    r.local.add_file(name, b"hello", 1);
    let temp = String::from_utf8(temp_name_for(name.as_bytes(), 1, 0)).unwrap();
    r.remote.add_file(&temp, b"he", 1);
    r.local.fail_next("stat", name, Error::kind(ErrorKind::TimedOut));
    let id = begin(r, copy_one(name)).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while r.engine.items(id).unwrap()[0].attempts == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (id, temp)
}

fn rig_in_long_backoff(db: Db, local: MemoryProvider, remote: MemoryProvider) -> Rig {
    let cfg = EngineConfig {
        backoff_base: Duration::from_hours(1),
        ..EngineConfig::default()
    };
    rig_with(db, local, remote, cfg, None)
}

#[tokio::test]
async fn a_cancel_still_counting_down_when_the_app_stops_is_done_at_the_next_start() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_in_long_backoff(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    let (id, temp) = stuck_in_backoff_with_a_partial(&r, "f").await;
    assert!(!r.engine.cancel_pending(id).unwrap());
    r.engine.set_cancel_pending(id, true).unwrap();
    assert!(r.engine.cancel_pending(id).unwrap());
    assert_ne!(r.engine.get(id).unwrap().state, TransferState::Canceled);
    r.engine.flush().await;

    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(true).await.unwrap(), 0);
    let s = r2.engine.get(id).unwrap();
    assert_eq!(s.state, TransferState::Canceled);
    assert!(s.finished_ms.is_some());
    tokio::time::timeout(Duration::from_secs(10), async {
        while r2.remote.exists(&temp) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("partial file removed");
    assert!(!r2.remote.exists("f"));
    assert!(!r2.engine.is_busy());
    assert_eq!(r2.engine.pending_summary(), 0);
}

#[tokio::test]
async fn a_pending_cancel_is_done_at_start_even_without_auto_resume() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_in_long_backoff(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    let (id, _) = stuck_in_backoff_with_a_partial(&r, "f").await;
    r.engine.set_cancel_pending(id, true).unwrap();
    r.engine.flush().await;

    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(false).await.unwrap(), 0);
    assert_eq!(r2.engine.get(id).unwrap().state, TransferState::Canceled);
}

#[tokio::test]
async fn an_undone_cancel_lets_the_next_start_resume_the_transfer() {
    let db = Db::open_in_memory().unwrap();
    let r = rig_in_long_backoff(db.clone(), MemoryProvider::default(), MemoryProvider::default());
    let (id, _) = stuck_in_backoff_with_a_partial(&r, "f").await;
    r.engine.set_cancel_pending(id, true).unwrap();
    r.engine.set_cancel_pending(id, false).unwrap();
    assert!(!r.engine.cancel_pending(id).unwrap());
    r.engine.flush().await;

    let r2 = rig_on(db, r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(true).await.unwrap(), 1);
    assert_eq!(settled(&r2.engine, id).await.state, TransferState::Completed);
    assert_eq!(r2.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn a_pending_cancel_needs_an_unfinished_transfer() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let id = begin(&r, copy_one("f")).await;
    settled(&r.engine, id).await;
    assert_eq!(
        r.engine.set_cancel_pending(id, true).unwrap_err().kind,
        ErrorKind::InvalidArgument
    );
    r.engine.set_cancel_pending(id, false).unwrap();
    assert_eq!(
        r.engine.set_cancel_pending(987_654, true).unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn an_item_the_planner_already_failed_never_runs_and_retry_leaves_it_failed() {
    let r = rig();
    r.local.add_file("good", b"12345", 1);
    r.local.add_file("odd", b"12345", 1);
    let mut odd = item(LOCAL, "odd", REMOTE, "odd", Kind::File, 5);
    odd.failure = Some("InvalidName: FTP cannot carry this name".into());
    let items = vec![odd, item(LOCAL, "good", REMOTE, "good", Kind::File, 5)];
    let id = begin(&r, plan(OperationKind::Copy, REMOTE, items)).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Failed);
    assert_eq!((s.items_done, s.items_failed), (1, 1));
    assert!(r.remote.exists("good") && !r.remote.exists("odd"));
    assert!(!r.local.calls().iter().any(|c| c.ends_with(" odd")));
    let items = r.engine.items(id).unwrap();
    assert_eq!(items[0].state, ItemState::Failed);
    assert_eq!(
        items[0].error.as_deref(),
        Some("InvalidName: FTP cannot carry this name")
    );

    r.engine.retry_failed(id).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Failed);
    assert_eq!((s.items_done, s.items_failed), (1, 1));
    assert!(!r.remote.exists("odd"));
}

#[tokio::test]
async fn a_folder_moves_onto_another_mount_in_the_same_place_with_its_contents() {
    use lautta_core::ops::plan::{PlanOptions, Planner};
    let local = MemoryProvider::default().with_mount("card");
    local.add_file("trip/a.jpg", b"aaa", 1);
    local.add_file("trip/sub/b.jpg", b"bb", 1);
    local.add_dir("card");
    let r = rig_on(Db::open_in_memory().unwrap(), local, MemoryProvider::default());
    let resolver = StaticResolver::default().with(LOCAL, Arc::new(r.local.clone()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let p = Planner::plan(
        OperationKind::Move,
        vec![Uri::new(LOCAL, vp("trip"))],
        Uri::new(LOCAL, vp("card")),
        &resolver,
        &PlanOptions::default(),
        &cancel,
        &|_| {},
    )
    .await
    .unwrap();
    let id = begin(&r, p).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r.engine.items(id));
    assert_eq!(r.local.read_file("card/trip/a.jpg").as_deref(), Some(&b"aaa"[..]));
    assert_eq!(
        r.local.read_file("card/trip/sub/b.jpg").as_deref(),
        Some(&b"bb"[..])
    );
    assert!(!r.local.exists("trip"), "{:?}", r.local.paths());
}

#[tokio::test]
async fn a_halted_engine_drops_its_running_items_keeps_their_state_and_starts_nothing() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    r.local.add_file("g", b"hello", 1);
    let hold = r.remote.hold_next("stat", "f");
    let id = begin(&r, copy_one("f")).await;
    hold.reached.await.unwrap();
    let before = r.engine.items(id).unwrap()[0].state;
    r.engine.halt();
    let mut release = hold.release;
    tokio::time::timeout(Duration::from_secs(10), release.closed())
        .await
        .expect("running copy is dropped");
    assert_eq!(r.engine.get(id).unwrap().state, TransferState::Running);
    assert_eq!(r.engine.items(id).unwrap()[0].state, before);
    let later = begin(&r, copy_one("g")).await;
    assert_eq!(r.engine.get(later).unwrap().state, TransferState::Queued);
    assert!(!r.remote.exists("f") && !r.remote.exists("g"));
}

#[tokio::test]
async fn an_open_question_stays_the_reason_to_wait_when_the_bridge_goes() {
    let r = rig();
    r.local.add_file("f", b"new!!", 1);
    r.remote.add_file("f", b"old", 1);
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.bridge_available(false);
    assert_eq!(
        r.engine.get(id).unwrap().state,
        TransferState::Waiting(WaitReason::Question)
    );
}

#[tokio::test]
async fn skipping_the_last_question_while_the_bridge_is_down_finishes_once_it_is_back() {
    let r = rig();
    r.local.add_file("f", b"new!!", 1);
    r.remote.add_file("f", b"old", 1);
    let id = begin(&r, copy_one("f")).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    r.engine.bridge_available(false);
    r.engine.answer(id, 0, ConflictChoice::Skip, false).unwrap();
    r.engine.bridge_available(true);
    let s = r.engine.get(id).unwrap();
    assert_eq!(s.state, TransferState::Completed, "nothing is left to do: {s:?}");
    assert!(!r.engine.is_busy(), "nothing to keep the device awake for");
}

#[tokio::test(start_paused = true)]
async fn a_question_is_still_asked_after_another_file_waited_for_the_connection() {
    let cfg = EngineConfig {
        wait_retry: Duration::from_millis(100),
        ..config()
    };
    let r = rig_cfg(cfg);
    r.local.add_file("f", b"new!!", 1);
    r.local.add_file("g", b"hello", 1);
    r.remote.add_file("f", b"old", 1);
    let hold = r.remote.hold_next("stat", "g");
    for _ in 0..4 {
        r.local
            .fail_next("stat", "g", Error::kind(ErrorKind::ConnectionLost));
    }
    let p = plan(
        OperationKind::Copy,
        REMOTE,
        vec![
            item(LOCAL, "f", REMOTE, "f", Kind::File, 5),
            item(LOCAL, "g", REMOTE, "g", Kind::File, 5),
        ],
    );
    let id = begin(&r, p).await;
    hold.reached.await.unwrap();
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    drop(hold.release);
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Bridge)).await;
    in_state(&r.engine, id, TransferState::Waiting(WaitReason::Question)).await;
    assert_eq!(r.engine.questions(id).unwrap().len(), 1);
    assert!(!r.engine.is_busy(), "nothing to keep the device awake for");
    r.engine.answer(id, 0, ConflictChoice::Replace, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"new!!");
    assert_eq!(r.remote.read_file("g").unwrap(), b"hello");
}

fn move_one() -> Plan {
    plan(
        OperationKind::Move,
        REMOTE,
        vec![item(LOCAL, "f", REMOTE, "f", Kind::File, 5)],
    )
}

#[tokio::test]
async fn a_move_whose_source_removal_fails_once_still_removes_the_source() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    r.local
        .fail_next("remove_file", "f", Error::kind(ErrorKind::ConnectionLost));
    let id = begin(&r, move_one()).await;
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r.engine.items(id));
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
    assert!(
        !r.local.exists("f"),
        "a moved file does not stay where it came from"
    );
    let uploads = r
        .remote
        .calls()
        .iter()
        .filter(|c| c.starts_with("rename "))
        .count();
    assert_eq!(
        uploads,
        1,
        "the file is put in place once: {:?}",
        r.remote.calls()
    );
}

#[tokio::test]
async fn a_retried_move_keeps_a_source_saved_again_after_it_was_copied() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let src = r.local.clone();
    r.remote
        .call_on_next("sync", "f", move || src.add_file("f", b"newer", 2));
    r.remote
        .fail_next("sync", "f", Error::kind(ErrorKind::ConnectionLost));
    let id = begin(&r, move_one()).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Failed);
    assert_eq!(r.local.read_file("f").unwrap(), b"newer");
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
}

#[tokio::test]
async fn a_retried_move_finishes_when_the_file_was_saved_between_planning_and_copying() {
    let r = rig();
    r.local.add_file("f", b"hello", 7000);
    r.remote
        .fail_next("sync", "f", Error::kind(ErrorKind::ConnectionLost));
    let id = begin(&r, move_one()).await;
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert!(!r.local.exists("f"));
}

#[tokio::test]
async fn a_move_closed_just_before_its_source_is_removed_removes_it_after_the_restart() {
    let r = rig();
    r.local.add_file("f", b"hello", 1);
    let hold = r.remote.hold_next("sync", "f");
    let id = begin(&r, move_one()).await;
    tokio::time::timeout(Duration::from_secs(10), hold.reached)
        .await
        .expect("the move reaches the step after the file is in place")
        .unwrap();
    assert_eq!(r.remote.read_file("f").unwrap(), b"hello");
    assert!(r.local.exists("f"));
    r.engine.halt();
    r.engine.flush().await;

    let r2 = rig_on(r.db.clone(), r.local.clone(), r.remote.clone());
    assert_eq!(r2.engine.load(true).await.unwrap(), 1);
    let s = settled_or_asking(&r2.engine, id).await;
    assert_eq!(s.state, TransferState::Completed, "{:?}", r2.engine.items(id));
    assert_eq!(r2.remote.read_file("f").unwrap(), b"hello");
    assert!(
        !r2.local.exists("f"),
        "a moved file does not stay where it came from"
    );
    drop(hold.release);
}

#[tokio::test]
async fn keep_both_on_a_followed_link_folder_takes_its_files_to_the_new_name() {
    use lautta_core::ops::plan::{PlanOptions, Planner};
    let local = MemoryProvider::default().rooted_at("/home/u");
    local.add_symlink("Documents/links/photos", "../../Pictures");
    local.add_file("Pictures/me.jpg", b"private", 1);
    let r = rig_on(Db::open_in_memory().unwrap(), local, MemoryProvider::default());
    r.remote.add_dir("d/photos");
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(r.local.clone()))
        .with(REMOTE, Arc::new(r.remote.clone()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let p = Planner::plan(
        OperationKind::Copy,
        vec![Uri::new(LOCAL, vp("Documents/links/photos"))],
        Uri::new(REMOTE, vp("d")),
        &resolver,
        &PlanOptions::default(),
        &cancel,
        &|_| {},
    )
    .await
    .unwrap();
    let id = begin(&r, p).await;
    let asks = || r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == 0);
    wait::eventually("a question about the folder", asks).await;
    r.engine.answer(id, 0, ConflictChoice::KeepBoth, false).unwrap();
    assert_eq!(settled(&r.engine, id).await.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("d/photos 2/me.jpg").unwrap(), b"private");
    assert!(!r.remote.exists("d/photos/me.jpg"));
}

#[tokio::test]
async fn skip_on_a_followed_link_folder_sends_none_of_its_files() {
    use lautta_core::ops::plan::{PlanOptions, Planner};
    let local = MemoryProvider::default().rooted_at("/home/u");
    local.add_symlink("Documents/links/photos", "../../Pictures");
    local.add_file("Pictures/me.jpg", b"private", 1);
    let r = rig_on(Db::open_in_memory().unwrap(), local, MemoryProvider::default());
    r.remote.add_dir("d/photos");
    let resolver = StaticResolver::default()
        .with(LOCAL, Arc::new(r.local.clone()))
        .with(REMOTE, Arc::new(r.remote.clone()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let p = Planner::plan(
        OperationKind::Copy,
        vec![Uri::new(LOCAL, vp("Documents/links/photos"))],
        Uri::new(REMOTE, vp("d")),
        &resolver,
        &PlanOptions::default(),
        &cancel,
        &|_| {},
    )
    .await
    .unwrap();
    let id = begin(&r, p).await;
    let asks = || r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == 0);
    wait::eventually("a question about the folder", asks).await;
    r.engine.answer(id, 0, ConflictChoice::Skip, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_total, s.items_skipped),
        (TransferState::Completed, 2, 2)
    );
    assert!(!r.remote.exists("d/photos/me.jpg"));
}

#[tokio::test]
async fn a_merged_folder_whose_only_folder_was_skipped_counts_as_skipped() {
    let r = rig();
    r.local.add_dir("d/empty");
    r.remote.add_dir("d/empty");
    let p = plan(
        OperationKind::Move,
        REMOTE,
        vec![
            item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
            item(LOCAL, "d/empty", REMOTE, "d/empty", Kind::Dir, 0),
        ],
    );
    let id = begin(&r, p).await;
    let asks = |seq: u32| r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == seq);
    wait::eventually("a question about the folder", || asks(0)).await;
    r.engine.answer(id, 0, ConflictChoice::Merge, false).unwrap();
    wait::eventually("a question about the inner folder", || asks(1)).await;
    r.engine.answer(id, 1, ConflictChoice::Skip, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_total, s.items_skipped),
        (TransferState::Completed, 2, 2)
    );
    assert!(r.local.exists("d/empty"), "nothing moved");
}

#[tokio::test]
async fn a_merged_folder_that_gained_a_new_empty_folder_still_counts_as_moved() {
    let r = rig();
    r.local.add_dir("d/new");
    r.local.add_file("d/a", b"new!!", 1);
    r.remote.add_file("d/a", b"old!!", 1);
    let p = plan(
        OperationKind::Move,
        REMOTE,
        vec![
            item(LOCAL, "d", REMOTE, "d", Kind::Dir, 0),
            item(LOCAL, "d/a", REMOTE, "d/a", Kind::File, 5),
            item(LOCAL, "d/new", REMOTE, "d/new", Kind::Dir, 0),
        ],
    );
    let id = begin(&r, p).await;
    let asks = |seq: u32| r.engine.questions(id).unwrap().iter().any(|(s, _)| *s == seq);
    wait::eventually("a question about the folder", || asks(0)).await;
    r.engine.answer(id, 0, ConflictChoice::Merge, false).unwrap();
    wait::eventually("a question about its file", || asks(1)).await;
    r.engine.answer(id, 1, ConflictChoice::Skip, false).unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(
        (s.state, s.items_total, s.items_skipped),
        (TransferState::Completed, 3, 1)
    );
    assert!(r.remote.exists("d/new"));
}

#[tokio::test(start_paused = true)]
async fn replace_all_retried_after_a_transient_error_still_replaces() {
    let r = rig();
    r.local.add_file("f", b"new!!", 1);
    r.remote.add_file("f", b"old!!", 1);
    r.local.fail_next("stat", "f", Error::kind(ErrorKind::TimedOut));
    let options = TransferOptions {
        resolve_all: Some(ConflictChoice::Replace),
        ..TransferOptions::default()
    };
    let id = r.engine.add(copy_one("f"), "", options).await.unwrap();
    let s = settled(&r.engine, id).await;
    assert_eq!(s.state, TransferState::Completed);
    assert_eq!(r.remote.read_file("f").unwrap(), b"new!!");
}

#[derive(Default)]
struct Shelf {
    places: StaticResolver,
    archive: MemoryProvider,
    server: MemoryProvider,
    troubles: Mutex<Vec<ErrorKind>>,
    tries: Mutex<Vec<Uri>>,
    open: Mutex<bool>,
}

impl ProviderResolver for Shelf {
    #[allow(clippy::unwrap_in_result)]
    fn provider(&self, location: &str) -> Result<Arc<dyn Provider>> {
        if location == "arc-1" && *self.open.lock().unwrap() {
            return Ok(Arc::new(self.archive.clone()));
        }
        self.places.provider(location)
    }
}

#[async_trait::async_trait]
impl ArchiveOpener for Shelf {
    fn source(&self, _: &str) -> Option<ArchiveSource> {
        None
    }

    fn is_open(&self, _: &ArchiveSource) -> bool {
        *self.open.lock().unwrap()
    }

    async fn reopen(&self, _: &Engine, archive: &ArchiveSource) -> Result<ArchiveHold> {
        let archive = &archive.file;
        self.tries.lock().unwrap().push(archive.clone());
        tokio::task::yield_now().await;
        let trouble = self.troubles.lock().unwrap().pop();
        if let Some(kind) = trouble {
            return Err(Error::kind(kind).about(archive));
        }
        *self.open.lock().unwrap() = true;
        Ok(ArchiveHold::default())
    }
}

fn shelf(troubles: &[ErrorKind], cfg: EngineConfig) -> (Engine, Arc<Shelf>, MemoryProvider) {
    let local = MemoryProvider::default();
    let server = MemoryProvider::default();
    let shelf = Arc::new(Shelf {
        places: StaticResolver::default()
            .with(LOCAL, Arc::new(local.clone()))
            .with(REMOTE, Arc::new(server.clone())),
        server,
        troubles: Mutex::new(troubles.to_vec()),
        ..Shelf::default()
    });
    for name in ["a", "b", "c"] {
        shelf.archive.add_file(name, b"12345", 1_000);
    }
    let mut deps = EngineDeps::new(Db::open_in_memory().unwrap(), Arc::<Shelf>::clone(&shelf));
    deps.archives = Some(Arc::<Shelf>::clone(&shelf));
    (Engine::new(deps, cfg), shelf, local)
}

async fn extract_abc(e: &Engine) -> TransferId {
    let items = ["a", "b", "c"].map(|n| item("arc-1", n, LOCAL, n, Kind::File, 5));
    let options = TransferOptions {
        archive: Some(Box::new(ArchiveSource {
            location: "arc-1".into(),
            file: Uri::new(REMOTE, vp("photos.zip")),
            version: None,
            inside: None,
        })),
        ..TransferOptions::default()
    };
    let p = plan(OperationKind::Extract, LOCAL, items.to_vec());
    e.add(p, "", options).await.unwrap()
}

#[tokio::test]
async fn a_closed_archive_is_opened_again_once_for_all_its_files() {
    let (engine, shelf, local) = shelf(&[], config());
    let id = extract_abc(&engine).await;
    assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
    assert_eq!(local.paths(), ["a", "b", "c"]);
    assert_eq!(*shelf.tries.lock().unwrap(), [Uri::new(REMOTE, vp("photos.zip"))]);
}

#[tokio::test]
async fn an_archive_on_a_server_that_drops_is_tried_again_and_then_waited_for() {
    let lost = [ErrorKind::ConnectionLost; 3];
    let cfg = EngineConfig {
        max_retries: 2,
        wait_retry: Duration::from_hours(1),
        wait_retry_max: Duration::from_hours(1),
        ..config()
    };
    let (engine, shelf, local) = shelf(&lost, cfg);
    let id = extract_abc(&engine).await;
    in_state(&engine, id, TransferState::Waiting(WaitReason::Bridge)).await;
    assert_eq!(shelf.tries.lock().unwrap().len(), 3);
    engine.resume(id).unwrap();
    assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
    assert_eq!(local.paths(), ["a", "b", "c"]);
}

#[tokio::test]
async fn an_open_archive_is_looked_at_once_more_after_the_server_was_away() {
    let hours = Duration::from_hours(1);
    let cfg = EngineConfig {
        max_retries: 0,
        wait_retry: hours,
        wait_retry_max: hours,
        ..config()
    };
    for (now, state) in [
        (None, TransferState::Completed),
        (Some(ErrorKind::SourceChanged), TransferState::Failed),
    ] {
        let changed: Vec<ErrorKind> = now.into_iter().cycle().take(3).collect();
        let (engine, shelf, local) = shelf(&changed, cfg.clone());
        *shelf.open.lock().unwrap() = true;
        for _ in 0..2 {
            let lost = Error::kind(ErrorKind::ConnectionLost);
            shelf.archive.fail_next("stat", "a", lost);
        }
        let id = extract_abc(&engine).await;
        for tries in 0..2 {
            in_state(&engine, id, TransferState::Waiting(WaitReason::Bridge)).await;
            assert_eq!(shelf.tries.lock().unwrap().len(), tries, "{now:?}");
            engine.server_connected(REMOTE);
            if now.is_some() {
                break;
            }
        }
        assert_eq!(settled(&engine, id).await.state, state);
        let looked = shelf.tries.lock().unwrap().len();
        assert_eq!(looked, if now.is_some() { 3 } else { 2 }, "{now:?}");
        assert_eq!(local.paths().len(), if now.is_some() { 0 } else { 3 });
    }
}

#[tokio::test]
async fn an_archive_that_cannot_be_opened_again_is_named_and_leaves_no_part() {
    let (engine, _shelf, local) = shelf(&[ErrorKind::PasswordRequired; 3], config());
    let part = String::from_utf8(temp_name_for(b"a", 1, 0)).unwrap();
    local.add_file(&part, b"123", 1_000);
    let id = extract_abc(&engine).await;
    assert_eq!(settled(&engine, id).await.state, TransferState::Failed);
    for it in engine.items(id).unwrap() {
        assert_eq!(it.error.as_deref(), Some("PasswordRequired"));
        assert_eq!(it.unreadable, Some(Uri::new(REMOTE, vp("photos.zip"))));
    }
    assert!(local.paths().is_empty(), "{:?}", local.paths());
    engine.retry_failed(id).unwrap();
    assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
}

#[tokio::test]
async fn unpacking_waits_for_the_server_that_has_the_archive() {
    let (engine, shelf, _local) = shelf(&[], config());
    engine.bridge_available(false);
    let id = extract_abc(&engine).await;
    let state = engine.get(id).unwrap().state;
    assert_eq!(state, TransferState::Waiting(WaitReason::Bridge));
    assert!(shelf.tries.lock().unwrap().is_empty());
    engine.bridge_available(true);
    assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
}

#[tokio::test]
async fn unpacking_waits_for_a_server_that_stops_answering() {
    for opened in [false, true] {
        let troubles: &[ErrorKind] = if opened { &[] } else { &[ErrorKind::TimedOut] };
        let cfg = EngineConfig {
            max_retries: 0,
            wait_retry: Duration::from_hours(1),
            wait_retry_max: Duration::from_hours(1),
            ..config()
        };
        let (engine, shelf, local) = shelf(troubles, cfg);
        let late = || Error::kind(ErrorKind::TimedOut);
        shelf.server.fail_next("stat", "", late());
        if opened {
            shelf.archive.fail_next("stat", "a", late());
        }
        let id = extract_abc(&engine).await;
        in_state(&engine, id, TransferState::Waiting(WaitReason::Network)).await;
        engine.server_connected(REMOTE);
        assert_eq!(settled(&engine, id).await.state, TransferState::Completed);
        assert_eq!(local.paths(), ["a", "b", "c"]);
    }
}
