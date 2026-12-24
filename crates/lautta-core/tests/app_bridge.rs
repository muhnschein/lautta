// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod bridge_support;
#[path = "fixtures/photos.rs"]
mod photos;

use bridge_support::{config, eventually};
use lautta_core::app::{Core, Started};
use lautta_core::app_directory::ListEvent;
use lautta_core::bridge::{Level, Network};
use lautta_core::compress::ArchiveKind;
use lautta_core::error::ErrorKind;
use lautta_core::locations::{ConnectionState, LocationRegistry, LocationStatus, PathToCopy};
use lautta_core::ops::OperationKind;
use lautta_core::org::{RecentKind, RecentsFilter};
use lautta_core::paths::AppPaths;
use lautta_core::provider::no_progress;
use lautta_core::transfer::{TransferState, WaitReason};
use lautta_core::Uri;
use netvfs_bridge_proto::fake::{FakeBridge, InfoValue};
use photos::{jpeg, photo_with_preview, width_of};
use std::sync::Arc;

const SERVER: &str = "nv-account:1";

async fn core_with(
    fake: &FakeBridge,
    listen: bool,
) -> (
    tempfile::TempDir,
    Arc<Core>,
    Option<netvfs_bridge_proto::fake::Listener>,
) {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("Documents")).unwrap();
    let paths = AppPaths::new(home.path());
    let listener = listen.then(|| fake.listen(&paths.bridge_socket()).unwrap());
    let registry = LocationRegistry::with_media_root(paths.clone(), home.path().join("media"));
    let core = Core::open_full(paths.clone(), registry, Some(config(&paths)))
        .await
        .unwrap();
    (home, core, listener)
}

async fn fake_with_files() -> FakeBridge {
    let fake = FakeBridge::new();
    fake.add_account(1, "sftp", "NAS", "nas.home").await;
    fake.put_file("account:1", b"photos/a.jpg", b"jpeg bytes");
    fake
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn servers_are_locations() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let server = core.location(SERVER).unwrap();
    assert_eq!(server.name, "NAS");
    assert_eq!(server.status, LocationStatus::Ready);
    let listing = core
        .list(&Uri::parse("lautta://nv-account:1/photos").unwrap(), |_| {})
        .await
        .unwrap();
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].name, b"a.jpg");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absolute_start_folder_is_reached_from_the_server_root() {
    let fake = FakeBridge::new();
    fake.add_location(
        "account:1",
        "sftp",
        "NAS",
        vec![
            ("kind".to_owned(), InfoValue::Str("account".into())),
            ("host".to_owned(), InfoValue::Str("nas.home".into())),
            ("path".to_owned(), InfoValue::Bytes(b"/srv/media".to_vec())),
            ("accountId".to_owned(), InfoValue::Int(1)),
        ],
    )
    .await;
    fake.put_file("account:1", b"/srv/media/a.jpg", b"jpeg bytes");
    fake.put_file("account:1", b"srv/media/in-home.jpg", b"wrong place");
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let start = Uri::parse("lautta://nv-account:1/srv/media").unwrap();
    let listing = core.list(&start, |_| {}).await.unwrap();
    let names: Vec<&[u8]> = listing.iter().map(|e| e.name.as_slice()).collect();
    assert_eq!(names, [&b"a.jpg"[..]]);
    let reader = core.open_reader(&start.join(b"a.jpg").unwrap()).await.unwrap();
    assert_eq!(reader.read_at(0, 64).await.unwrap(), b"jpeg bytes");
    assert_eq!(
        fake.calls_of("OpenRead")[0].lane,
        "stream",
        "music and video leave the browsing connection free"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_path_to_copy_is_its_address_from_the_server_root() {
    let fake = FakeBridge::new();
    fake.add_location(
        "account:1",
        "sftp",
        "NAS",
        vec![
            ("kind".to_owned(), InfoValue::Str("account".into())),
            ("host".to_owned(), InfoValue::Str("nas.home".into())),
            ("path".to_owned(), InfoValue::Bytes(b"/srv/media".to_vec())),
            (
                "url".to_owned(),
                InfoValue::Str("sftp://me:secret@nas.home/srv/media".into()),
            ),
            ("accountId".to_owned(), InfoValue::Int(1)),
        ],
    )
    .await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let photo = Uri::parse("lautta://nv-account:1/srv/media/a%20b.jpg").unwrap();
    assert_eq!(
        core.locations.path_to_copy(&photo),
        Some(PathToCopy::Server(
            "sftp://me@nas.home/srv/media/a%20b.jpg".into()
        ))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn download_from_a_server() {
    let fake = fake_with_files().await;
    let (home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let started = core
        .copy_or_move(
            OperationKind::Copy,
            vec![Uri::parse("lautta://nv-account:1/photos/a.jpg").unwrap()],
            Uri::parse("lautta://user-documents/").unwrap(),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copy starts at once")
    };
    let done = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        std::fs::read(home.path().join("Documents/a.jpg")).unwrap(),
        b"jpeg bytes"
    );
}

async fn compressed(
    core: &Core,
    sources: &[Uri],
    dest: &Uri,
    name: &str,
) -> std::result::Result<Uri, Option<String>> {
    let id = core
        .compress(sources, dest, name, ArchiveKind::Zip, None)
        .await
        .unwrap();
    let s = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    let item = core.engine.items(id).unwrap().remove(0);
    match s.state {
        TransferState::Completed => Ok(item.plan.dst),
        _ => Err(item.error),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compress_on_a_server_uploads_on_a_lane_its_own_reads_never_wait_on() {
    let fake = fake_with_files().await;
    fake.put_file("account:1", b"photos/trip/b.jpg", b"more jpeg bytes");
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    fake.clear_calls();
    let target = compressed(
        &core,
        &[Uri::parse("lautta://nv-account:1/photos").unwrap()],
        &Uri::parse("lautta://nv-account:1/").unwrap(),
        "photos",
    )
    .await
    .unwrap();
    assert_eq!(target, Uri::parse("lautta://nv-account:1/photos.zip").unwrap());
    assert!(fake
        .file("account:1", b"photos.zip")
        .is_some_and(|z| z.starts_with(b"PK")));
    let calls = fake.calls();
    let lanes_of = |method: &str| -> Vec<String> {
        calls
            .iter()
            .filter(|c| c.method == method)
            .map(|c| c.lane.clone())
            .collect()
    };
    assert_eq!(lanes_of("Upload"), ["stream"]);
    let walk: Vec<String> = ["List", "Stat", "OpenRead"]
        .into_iter()
        .flat_map(lanes_of)
        .collect();
    assert!(
        lanes_of("List").len() >= 2,
        "the walk lists both folders: {calls:?}"
    );
    assert_eq!(
        lanes_of("OpenRead").len(),
        2,
        "the walk reads both files: {calls:?}"
    );
    assert!(walk.iter().all(|lane| lane != "stream"), "{calls:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_follow_the_server_name_rules() {
    let fake = fake_with_files().await;
    fake.set_capabilities("account:1", &["WindowsNames"], &[], 255);
    let (home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    std::fs::write(home.path().join("Documents/a:b.txt"), b"text").unwrap();
    let started = core
        .copy_or_move(
            OperationKind::Copy,
            vec![Uri::parse("lautta://user-documents/a:b.txt").unwrap()],
            Uri::parse("lautta://nv-account:1/photos").unwrap(),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copy starts at once")
    };
    let done = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        fake.file("account:1", b"photos/a_b.txt").as_deref(),
        Some(&b"text"[..])
    );
    assert!(!fake.exists("account:1", b"photos/a:b.txt"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_name_the_place_does_not_take_is_refused_as_a_name() {
    let fake = fake_with_files().await;
    fake.set_capabilities("account:1", &["WindowsNames"], &[], 255);
    let (home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let photos = Uri::parse("lautta://nv-account:1/photos").unwrap();
    let photo = photos.join(b"a.jpg").unwrap();
    let scan = home.path().join("scan.pdf");
    std::fs::write(&scan, b"%PDF").unwrap();
    let refused = |r: Result<(), lautta_core::Error>| r.unwrap_err().kind == ErrorKind::InvalidName;

    let made = core.make_folder(&photos, b"Trip 10:30").await;
    assert!(refused(made.map(|_| ())));
    assert!(refused(core.rename(&photo, b"Really?.jpg").await.map(|_| ())));
    let packed = core
        .compress(
            std::slice::from_ref(&photo),
            &photos,
            "10:30",
            ArchiveKind::Zip,
            None,
        )
        .await;
    assert!(refused(packed.map(|_| ())));
    let saved = core.save_scan(&scan, &photos, "10:30", no_progress()).await;
    assert!(refused(saved.map(|_| ())));

    for method in ["MakeDir", "Rename", "Upload", "Walk"] {
        assert!(fake.calls_of(method).is_empty(), "{method} for a refused name");
    }
    assert!(core.engine.list().is_empty());
    core.make_folder(&photos, b"Trip 10.30").await.unwrap();
}

async fn core_at(
    fake: &FakeBridge,
    level: Level,
) -> (
    tempfile::TempDir,
    Arc<Core>,
    Option<netvfs_bridge_proto::fake::Listener>,
) {
    fake.set_access("account:1", Some(level)).await;
    let (home, core, l) = core_with(fake, true).await;
    let client = core.bridge.clone().unwrap();
    eventually("the level", || client.access(SERVER) == Some(level)).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    std::fs::write(home.path().join("Documents/a.jpg"), b"new").unwrap();
    (home, core, l)
}

fn upload_a() -> (OperationKind, Vec<Uri>, Uri) {
    (
        OperationKind::Copy,
        vec![Uri::parse("lautta://user-documents/a.jpg").unwrap()],
        Uri::parse("lautta://nv-account:1/photos").unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_the_level_hides_is_kept_beside_the_copy() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_at(&fake, Level::Add).await;
    let (kind, items, to) = upload_a();
    let started = core.copy_or_move(kind, items, to).await;
    let Started::Transfer(id) = started.map_err(|e| format!("{e:?}")).unwrap() else {
        panic!("no conflict the user could see")
    };
    let done = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        core.engine.wait_for(id, |s| s.state.is_finished()),
    )
    .await
    .expect("the upload finishes")
    .unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        fake.file("account:1", b"photos/a.jpg").as_deref(),
        Some(&b"jpeg bytes"[..])
    );
    assert_eq!(
        fake.file("account:1", b"photos/a 2.jpg").as_deref(),
        Some(&b"new"[..])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_where_items_stay_offers_no_replace() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_at(&fake, Level::ReadAdd).await;
    let (kind, items, to) = upload_a();
    let Started::Transfer(id) = core.copy_or_move(kind, items, to).await.unwrap() else {
        panic!("small copy starts at once")
    };
    let asking = TransferState::Waiting(WaitReason::Question);
    core.engine.wait_for(id, |s| s.state == asking).await.unwrap();
    let questions = core.question_list(id).unwrap();
    assert_eq!(questions[0]["add_only"], true);
    assert_eq!(questions[0]["choices"], serde_json::json!(["KeepBoth", "Skip"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_a_folder_waits_only_once_for_a_server_that_does_not_answer() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let photos = Uri::parse("lautta://nv-account:1/photos").unwrap();
    fake.fail_next("Capabilities", "TimedOut", "no answer");
    let open = || async {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        core.list_stream(&photos, false, tx).await;
        loop {
            match rx.recv().await.expect("a listing always ends") {
                ListEvent::Done(result) => return result,
                ListEvent::Batch(_) | ListEvent::Cached { .. } => {}
            }
        }
    };
    assert_eq!(open().await.unwrap_err().kind, ErrorKind::TimedOut);
    open().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copying_from_a_server_that_went_away_says_so() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    fake.remove_location("account:1").await;
    eventually("server gone", || core.location(SERVER).is_none()).await;
    let photo = Uri::parse("lautta://nv-account:1/photos/a.jpg").unwrap();
    let e = core
        .copy_or_move(
            OperationKind::Copy,
            vec![photo.clone()],
            Uri::parse("lautta://user-documents/").unwrap(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(e.kind, ErrorKind::LocationGone, "{e}");
    assert_eq!(e.subject, Some(photo));
    assert_eq!(core.locations.name(SERVER).as_deref(), Some("NAS"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attention_reaches_the_location() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    fake.set_attention("account:1", Some("auth-failed")).await;
    eventually("attention", || {
        core.location(SERVER)
            .is_some_and(|l| l.status == LocationStatus::NeedsAttention)
    })
    .await;
    assert_eq!(
        core.location(SERVER).unwrap().attention.as_deref(),
        Some("auth-failed")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_signs_in_after_all_needs_no_attention_while_it_is_connected() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    let shows = |status| core.location(SERVER).is_some_and(|l| l.status == status);
    fake.set_attention("account:1", Some("auth-failed")).await;
    eventually("attention", || shows(LocationStatus::NeedsAttention)).await;
    fake.set_state("account:1", "connected", None).await;
    eventually("the connected server", || shows(LocationStatus::Ready)).await;
    assert_eq!(core.location(SERVER).unwrap().attention, None);
    fake.set_state("account:1", "disconnected", None).await;
    eventually("attention again", || shows(LocationStatus::NeedsAttention)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_server_identity_needs_attention() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    fake.set_attention("account:1", Some("server-identity-changed"))
        .await;
    eventually("attention", || {
        core.location(SERVER)
            .is_some_and(|l| l.status == LocationStatus::NeedsAttention)
    })
    .await;
    assert_eq!(
        core.location(SERVER).unwrap().attention.as_deref(),
        Some("server-identity-changed")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_that_stopped_answering_leaves_its_servers_offline_and_disconnected() {
    let fake = fake_with_files().await;
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(home.path());
    let _listener = fake.listen(&paths.bridge_socket()).unwrap();
    let registry = LocationRegistry::with_media_root(paths.clone(), home.path().join("media"));
    let no_retry = lautta_core::bridge::BridgeConfig {
        backoff: Vec::new(),
        ..config(&paths)
    };
    let core = Core::open_full(paths, registry, Some(no_retry)).await.unwrap();
    eventually("server location", || core.location(SERVER).is_some()).await;
    core.list(&Uri::parse("lautta://nv-account:1/photos").unwrap(), |_| {})
        .await
        .unwrap();
    eventually("connected", || {
        core.location(SERVER)
            .is_some_and(|l| l.connection == ConnectionState::Connected)
    })
    .await;
    fake.set_accepting(false);
    fake.disconnect_clients().await;
    eventually("offline", || {
        core.location(SERVER)
            .is_some_and(|l| l.status == LocationStatus::Offline)
    })
    .await;
    assert_eq!(
        core.location(SERVER).unwrap().connection,
        ConnectionState::Disconnected
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_search_index_hears_which_network_the_phone_is_on() {
    use lautta_core::bridge::Network;
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    let network = || core.index.as_ref().unwrap().conditions().network;
    eventually("wifi", || network() == Network::Wifi).await;
    fake.set_network("mobile").await;
    eventually("mobile data", || network() == Network::Mobile).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transfer_waiting_for_the_network_goes_on_once_the_phone_has_one_again() {
    use lautta_core::bridge::Network;
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let network = || core.index.as_ref().unwrap().conditions().network;
    eventually("wifi", || network() == Network::Wifi).await;
    core.engine.network_available(false);
    let started = core
        .copy_or_move(
            OperationKind::Copy,
            vec![Uri::parse("lautta://nv-account:1/photos/a.jpg").unwrap()],
            Uri::parse("lautta://user-documents/").unwrap(),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small copy starts at once")
    };
    let state = || core.engine.get(id).unwrap().state;
    assert_eq!(state(), TransferState::Waiting(WaitReason::Network));
    fake.set_network("none").await;
    eventually("no network", || network() == Network::Offline).await;
    assert_eq!(state(), TransferState::Waiting(WaitReason::Network));
    fake.set_network("wifi").await;
    let done = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(done.state, TransferState::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_connection_state_reaches_the_location() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let connection = || core.location(SERVER).map(|l| l.connection);
    assert_eq!(connection(), Some(ConnectionState::Disconnected));
    assert_eq!(core.location(SERVER).unwrap().status, LocationStatus::Ready);
    core.list(&Uri::parse("lautta://nv-account:1/photos").unwrap(), |_| {})
        .await
        .unwrap();
    eventually("connected", || connection() == Some(ConnectionState::Connected)).await;
    fake.set_state("account:1", "failed", Some("Timeout")).await;
    eventually("failed", || {
        connection() == Some(ConnectionState::Failed("Timeout".into()))
    })
    .await;
    assert_eq!(core.location(SERVER).unwrap().status, LocationStatus::Ready);
    fake.set_state("account:1", "connecting", None).await;
    eventually("connecting", || connection() == Some(ConnectionState::Connecting)).await;
    fake.set_state("account:1", "disconnected", None).await;
    eventually("disconnected", || {
        connection() == Some(ConnectionState::Disconnected)
    })
    .await;
    assert_eq!(core.location(SERVER).unwrap().status, LocationStatus::Ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn items_move_into_a_folder_made_on_a_server() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let photos = Uri::parse("lautta://nv-account:1/photos").unwrap();
    let pair = core.make_folder(&photos, b"Pair").await.unwrap();
    let started = core
        .copy_or_move(
            OperationKind::Move,
            vec![Uri::parse("lautta://nv-account:1/photos/a.jpg").unwrap()],
            pair,
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("a small move starts at once")
    };
    let done = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(
        fake.file("account:1", b"photos/Pair/a.jpg").as_deref(),
        Some(&b"jpeg bytes"[..])
    );
    assert!(!fake.exists("account:1", b"photos/a.jpg"));
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn recent_names(core: &Core) -> Vec<String> {
    core.recent_rows(&RecentsFilter::default())
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect()
}

fn photo(name: &str) -> Uri {
    Uri::parse(&format!("lautta://nv-account:1/photos/{name}")).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_recents_hide_once_lautta_deletes_them() {
    let fake = fake_with_files().await;
    fake.put_file("account:1", b"photos/b.jpg", b"more bytes");
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    core.recents
        .record_at(&photo("a.jpg"), "a.jpg", RecentKind::Opened, 2)
        .unwrap();
    core.recents
        .record_at(&photo("b.jpg"), "b.jpg", RecentKind::Opened, 1)
        .unwrap();
    let id = core
        .delete(&[photo("a.jpg")])
        .await
        .unwrap()
        .transfer
        .expect("a delete transfer");
    let done = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(recent_names(&core), ["b.jpg"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_recents_follow_a_file_lautta_moves_off_the_server() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    core.recents
        .record(&photo("a.jpg"), "a.jpg", RecentKind::Opened)
        .unwrap();
    let started = core
        .copy_or_move(
            OperationKind::Move,
            vec![photo("a.jpg")],
            Uri::parse("lautta://user-documents/").unwrap(),
        )
        .await
        .unwrap();
    let Started::Transfer(id) = started else {
        panic!("small plans start at once")
    };
    let done = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
    assert_eq!(done.state, TransferState::Completed);
    let rows = core.recent_rows(&RecentsFilter::default()).unwrap();
    let uris: Vec<&str> = rows.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(uris, ["lautta://user-documents/a.jpg"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_recents_hide_when_lautta_last_listed_their_folder_without_them() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let now = now_ms();
    for (name, at_ms) in [
        ("later.jpg", now + 60_000),
        ("a.jpg", now),
        ("gone.jpg", now - 60_000),
    ] {
        core.recents
            .record_at(&photo(name), name, RecentKind::Opened, at_ms)
            .unwrap();
    }
    assert_eq!(
        recent_names(&core),
        ["later.jpg", "a.jpg", "gone.jpg"],
        "nothing listed yet"
    );
    core.list(&Uri::parse("lautta://nv-account:1/photos").unwrap(), |_| {})
        .await
        .unwrap();
    assert_eq!(
        recent_names(&core),
        ["later.jpg", "a.jpg"],
        "opened after that listing: kept"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compress_to_a_server_that_ignores_case_asks_it_before_naming_the_archive() {
    let fake = fake_with_files().await;
    fake.set_capabilities("account:1", &["CaseInsensitive"], &[], 255);
    fake.put_file("account:1", b"photos/photos.zip", b"keep");
    let (home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    std::fs::create_dir_all(home.path().join("Documents/Photos")).unwrap();
    std::fs::write(home.path().join("Documents/Photos/b.jpg"), b"jpeg").unwrap();
    let made = compressed(
        &core,
        &[Uri::parse("lautta://user-documents/Photos").unwrap()],
        &Uri::parse("lautta://nv-account:1/photos").unwrap(),
        "Photos",
    )
    .await
    .unwrap();
    assert_eq!(
        made,
        Uri::parse("lautta://nv-account:1/photos/Photos 2.zip").unwrap()
    );
    assert_eq!(
        fake.file("account:1", b"photos/photos.zip").as_deref(),
        Some(&b"keep"[..])
    );
    assert!(fake
        .file("account:1", b"photos/Photos 2.zip")
        .unwrap()
        .starts_with(b"PK"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compress_works_where_lautta_may_only_read_and_add() {
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_at(&fake, Level::ReadAdd).await;
    let sources = [Uri::parse("lautta://nv-account:1/photos/a.jpg").unwrap()];
    let folder = Uri::parse("lautta://nv-account:1/photos").unwrap();
    let first = compressed(&core, &sources, &folder, "a").await;
    assert_eq!(first, Ok(folder.join(b"a.zip").unwrap()));
    let second = compressed(&core, &sources, &folder, "a").await;
    assert_eq!(second, Ok(folder.join(b"a 2.zip").unwrap()));
    assert!(fake
        .file("account:1", b"photos/a.zip")
        .unwrap()
        .starts_with(b"PK"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_is_saved_at_every_level_that_allows_adding() {
    for level in [Level::Add, Level::ReadAdd, Level::Full] {
        let fake = fake_with_files().await;
        let (home, core, _l) = core_at(&fake, level).await;
        let pdf = home.path().join("Documents/a.jpg");
        let folder = Uri::parse("lautta://nv-account:1/photos").unwrap();
        let mut saved = Vec::new();
        for _ in 0..2 {
            let scan = core
                .save_scan(&pdf, &folder, "Scan", lautta_core::provider::no_progress())
                .await;
            saved.push(scan.unwrap().name().unwrap().to_vec());
        }
        assert_eq!(saved, [b"Scan.pdf".to_vec(), b"Scan 2.pdf".to_vec()], "{level:?}");
        for name in ["photos/Scan.pdf", "photos/Scan 2.pdf"] {
            let written = fake.file("account:1", name.as_bytes());
            assert_eq!(written.as_deref(), Some(&b"new"[..]), "{level:?} {name}");
        }
    }
}

async fn on_network(fake: &FakeBridge, core: &Core, kind: &str, network: Network) {
    fake.set_network(kind).await;
    eventually(kind, || core.bridge.as_ref().unwrap().network() == network).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_mobile_data_a_photo_tile_is_its_small_preview_and_gets_sharp_on_wifi() {
    let fake = FakeBridge::new();
    fake.add_account(1, "sftp", "NAS", "nas.home").await;
    let photo = photo_with_preview(1000, 750, &jpeg(160, 120));
    fake.put_file("account:1", b"camera.jpg", &photo);
    fake.put_file("account:1", b"plain.jpg", &jpeg(1000, 750));
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    let previews = core.previews(&tokio::runtime::Handle::current()).unwrap();
    let tile = |name: &str| {
        let uri = Uri::parse(&format!("lautta://nv-account:1/{name}")).unwrap();
        let asked = previews.request(core.clone(), uri, 512);
        async move { asked.rx.await.unwrap().map(|bytes| width_of(&bytes)) }
    };
    on_network(&fake, &core, "mobile", Network::Mobile).await;
    assert_eq!(tile("camera.jpg").await.unwrap(), 160);
    assert_eq!(
        tile("plain.jpg").await.unwrap_err().kind,
        ErrorKind::Unsupported,
        "no preview in the photo: icon, as with battery saving"
    );
    on_network(&fake, &core, "wifi", Network::Wifi).await;
    assert_eq!(tile("camera.jpg").await.unwrap(), 512);
    assert_eq!(tile("plain.jpg").await.unwrap(), 512);
    on_network(&fake, &core, "mobile", Network::Mobile).await;
    assert_eq!(tile("camera.jpg").await.unwrap(), 512, "a sharp one stays sharp");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_photo_out_of_reach_loads_once_its_server_connects_or_the_network_is_back() {
    use netvfs_bridge_proto::fake::Failure;
    let fake = fake_with_files().await;
    let (_home, core, _l) = core_with(&fake, true).await;
    eventually("server location", || core.location(SERVER).is_some()).await;
    on_network(&fake, &core, "wifi", Network::Wifi).await;
    let photo = Uri::parse("lautta://nv-account:1/photos/a.jpg").unwrap();
    for by_network in [false, true] {
        fake.set_state("account:1", "disconnected", None).await;
        eventually("disconnected", || {
            core.location(SERVER)
                .is_some_and(|l| l.connection == ConnectionState::Disconnected)
        })
        .await;
        fake.fail(Failure::new("*", "NetworkUnreachable", "no route"));
        let shown = tokio::spawn({
            let (core, photo) = (core.clone(), photo.clone());
            async move { core.shown_image(&photo).await }
        });
        eventually("the photo waits", || core.out_of_reach(&photo).is_some()).await;
        fake.clear_failures();
        if by_network {
            fake.set_network("mobile").await;
        } else {
            fake.set_state("account:1", "connected", None).await;
        }
        let image = tokio::time::timeout(std::time::Duration::from_secs(30), shown)
            .await
            .expect("the photo loads")
            .unwrap()
            .unwrap();
        assert_eq!(*image.bytes, b"jpeg bytes");
        core.forget_shown_images();
    }
}
