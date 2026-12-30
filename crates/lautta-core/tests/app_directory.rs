// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lautta_core::app::Core;
use lautta_core::app_directory::{ListEvent, PathStep};
use lautta_core::entry::cap;
use lautta_core::foldercount::{FolderCount, COUNT_CAP};
use lautta_core::locations::LocationRegistry;
use lautta_core::paths::AppPaths;
use lautta_core::{ErrorKind, Uri};
use tokio::sync::mpsc::unbounded_channel;

struct Home {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    core: std::sync::Arc<Core>,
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

async fn events(core: &Core, dir: &Uri, use_cache: bool) -> Vec<ListEvent> {
    let (tx, mut rx) = unbounded_channel();
    core.list_stream(dir, use_cache, tx).await;
    let mut out = Vec::new();
    while let Some(e) = rx.recv().await {
        out.push(e);
    }
    out
}

fn names(entries: &[lautta_core::entry::Entry]) -> Vec<String> {
    let mut v: Vec<String> = entries
        .iter()
        .map(lautta_core::entry::Entry::display_name)
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn streams_batches_then_done_and_fills_the_cache() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/Uni")).unwrap();
    std::fs::write(h.root.join("Documents/a.txt"), b"a").unwrap();
    let dir = uri("lautta://user-documents/");
    let ev = events(&h.core, &dir, true).await;
    assert!(matches!(ev.last(), Some(ListEvent::Done(Ok(())))));
    assert!(
        !ev.iter().any(|e| matches!(e, ListEvent::Cached { .. })),
        "nothing cached yet"
    );
    let fresh: Vec<_> = ev
        .iter()
        .flat_map(|e| match e {
            ListEvent::Batch(b) => b.clone(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(names(&fresh), ["Uni", "a.txt"]);

    std::fs::write(h.root.join("Documents/b.txt"), b"b").unwrap();
    let ev = events(&h.core, &dir, true).await;
    match &ev[0] {
        ListEvent::Cached { entries, .. } => assert_eq!(names(entries), ["Uni", "a.txt"]),
        other => panic!("expected the cache first, got {other:?}"),
    }
    let ev = events(&h.core, &dir, false).await;
    assert!(
        !ev.iter().any(|e| matches!(e, ListEvent::Cached { .. })),
        "a refresh skips the cache"
    );
    let cached = h.core.dircache.get(&dir).unwrap().unwrap();
    assert_eq!(
        names(&cached.entries),
        ["Uni", "a.txt", "b.txt"],
        "refreshed by the listing"
    );
}

#[tokio::test]
async fn listing_errors_arrive_as_done() {
    let h = home().await;
    let ev = events(&h.core, &uri("lautta://user-documents/missing"), true).await;
    assert_eq!(ev.len(), 1);
    match &ev[0] {
        ListEvent::Done(Err(e)) => assert_eq!(e.kind, ErrorKind::NotFound),
        other => panic!("{other:?}"),
    }
    let ev = events(&h.core, &uri("lautta://no-such-location/"), true).await;
    assert!(matches!(&ev[0], ListEvent::Done(Err(_))));
}

#[tokio::test]
async fn path_steps_start_at_the_location() {
    let h = home().await;
    let steps = h.core.path_steps(&uri("lautta://user-documents/Uni/Thesis"));
    let shown: Vec<(&str, String)> = steps
        .iter()
        .map(|s| (s.name.as_str(), s.uri.to_string()))
        .collect();
    assert_eq!(
        shown,
        [
            ("Documents", "lautta://user-documents/".to_owned()),
            ("Uni", "lautta://user-documents/Uni".to_owned()),
            ("Thesis", "lautta://user-documents/Uni/Thesis".to_owned()),
        ]
    );
    let root: Vec<PathStep> = h.core.path_steps(&uri("lautta://user-documents/"));
    assert_eq!(root.len(), 1);
}

#[tokio::test]
async fn a_device_folder_counts_the_items_the_view_would_show() {
    let h = home().await;
    let uni = h.root.join("Documents/Uni");
    std::fs::create_dir_all(uni.join("Thesis")).unwrap();
    std::fs::write(uni.join("a.txt"), b"a").unwrap();
    std::fs::write(uni.join(".hidden"), b"h").unwrap();
    let dir = uri("lautta://user-documents/Uni");
    assert_eq!(
        h.core.count_folder(&dir, false).await,
        Some(FolderCount {
            shown: 2,
            capped: false
        })
    );
    assert_eq!(h.core.count_folder(&dir, true).await.map(|c| c.shown), Some(3));
}

#[tokio::test]
async fn a_folder_on_a_memory_card_is_counted() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("media/SD/DCIM")).unwrap();
    std::fs::write(h.root.join("media/SD/DCIM/a.jpg"), b"a").unwrap();
    h.core.locations.refresh();
    assert_eq!(
        h.core.count_folder(&uri("lautta://vol-SD/DCIM"), false).await,
        Some(FolderCount {
            shown: 1,
            capped: false
        })
    );
}

#[tokio::test]
async fn a_folder_that_cannot_be_read_has_no_count() {
    let h = home().await;
    std::fs::write(h.root.join("Documents/a.txt"), b"a").unwrap();
    assert_eq!(
        h.core
            .count_folder(&uri("lautta://user-documents/gone"), false)
            .await,
        None
    );
    assert_eq!(
        h.core
            .count_folder(&uri("lautta://user-documents/a.txt"), false)
            .await,
        None
    );
    assert_eq!(h.core.count_folder(&uri("lautta://nowhere/"), false).await, None);
}

#[tokio::test]
async fn a_server_folder_is_not_counted() {
    use lautta_core::provider::memory::MemoryProvider;
    use std::sync::Arc;
    let h = home().await;
    let loc = lautta_core::locations::Location::remote(
        "nv-nas",
        lautta_core::locations::LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        Some("sftp://nas.home".to_owned()),
    );
    h.core.locations.register(
        loc,
        Arc::new(MemoryProvider::new(lautta_core::entry::Capabilities::with(&[
            cap::WRITE,
        ]))),
    );
    assert_eq!(
        h.core.count_folder(&uri("lautta://nv-nas/srv"), false).await,
        None
    );
    assert_eq!(h.core.count_folder(&uri("lautta://nv-nas/"), true).await, None);
}

#[tokio::test]
async fn a_huge_folder_is_counted_up_to_the_cap() {
    let h = home().await;
    let big = h.root.join("Documents/big");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..=COUNT_CAP {
        std::fs::File::create(big.join(i.to_string())).unwrap();
    }
    assert_eq!(
        h.core
            .count_folder(&uri("lautta://user-documents/big"), false)
            .await,
        Some(FolderCount {
            shown: COUNT_CAP,
            capped: true
        })
    );
}

#[tokio::test]
async fn capabilities_and_picker_locations() {
    let h = home().await;
    assert!(h
        .core
        .capability_flags("user-documents")
        .contains(&cap::WRITE.to_owned()));
    assert!(h.core.capability_flags("nope").is_empty());
    let ids: Vec<String> = h.core.picker_locations().into_iter().map(|l| l.id).collect();
    assert!(ids.contains(&"user-documents".to_owned()));
    assert!(ids.contains(&"user-downloads".to_owned()));
}

#[test]
fn file_urls_escape_what_breaks_urls() {
    let u = lautta_core::app_directory::file_url(std::path::Path::new("/home/a b/c#d%e?.png"));
    assert_eq!(u, "file:///home/a%20b/c%23d%25e%3F.png");
}

fn batch(names: &[&str]) -> ListEvent {
    ListEvent::Batch(
        names
            .iter()
            .map(|n| lautta_core::entry::Entry::new(n.as_bytes(), lautta_core::entry::Kind::File))
            .collect(),
    )
}

fn shape(ev: &ListEvent) -> String {
    match ev {
        ListEvent::Cached { entries, .. } => format!("cached {}", entries.len()),
        ListEvent::Batch(b) => format!("batch {}", names(b).join(",")),
        ListEvent::Done(r) => format!("done {}", r.is_ok()),
    }
}

#[tokio::test(start_paused = true)]
async fn coalesced_batches_reach_the_view_at_most_once_per_window() {
    use lautta_core::app_directory::forward_coalesced;
    use std::time::Duration;
    let (tx, rx) = unbounded_channel();
    let (out_tx, mut out) = unbounded_channel();
    let every = Duration::from_millis(100);
    let forward = tokio::spawn(forward_coalesced(rx, every, move |ev| {
        out_tx.send((tokio::time::Instant::now(), shape(&ev))).ok();
    }));
    let start = tokio::time::Instant::now();
    tx.send(ListEvent::Cached {
        entries: Vec::new(),
        fetched_ms: 0,
    })
    .unwrap();
    tx.send(batch(&["a"])).unwrap();
    tx.send(batch(&["b"])).unwrap();
    tx.send(batch(&["c"])).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    tx.send(batch(&["x"])).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    tx.send(batch(&["d"])).unwrap();
    tx.send(batch(&["e"])).unwrap();
    tx.send(ListEvent::Done(Ok(()))).unwrap();
    drop(tx);
    forward.await.unwrap();
    let mut got = Vec::new();
    while let Some((at, s)) = out.recv().await {
        got.push(((at - start).as_millis(), s));
    }
    assert_eq!(
        got,
        [
            (0, "cached 0".to_owned()),
            (0, "batch a".to_owned()),
            (100, "batch b,c".to_owned()),
            (200, "batch x".to_owned()),
            (300, "batch d".to_owned()),
            (300, "batch e".to_owned()),
            (300, "done true".to_owned()),
        ],
        "first batch at once, then one per window; Done flushes what is held"
    );
}

#[tokio::test(start_paused = true)]
async fn the_window_widens_once_many_entries_have_reached_the_view() {
    use lautta_core::app_directory::{forward_coalesced, WINDOW_GROWS_EVERY};
    use std::time::Duration;
    let (tx, rx) = unbounded_channel();
    let (out_tx, mut out) = unbounded_channel();
    let every = Duration::from_millis(100);
    let forward = tokio::spawn(forward_coalesced(rx, every, move |ev| {
        out_tx.send((tokio::time::Instant::now(), shape(&ev).len())).ok();
    }));
    let start = tokio::time::Instant::now();
    let many: Vec<String> = (0..WINDOW_GROWS_EVERY).map(|i| i.to_string()).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    tx.send(batch(&many)).unwrap();
    tx.send(batch(&["a"])).unwrap();
    let (first, _) = out.recv().await.unwrap();
    let (second, _) = out.recv().await.unwrap();
    drop(tx);
    forward.await.unwrap();
    assert_eq!(
        ((first - start).as_millis(), (second - start).as_millis()),
        (0, 200),
        "after {WINDOW_GROWS_EVERY} entries the next batch waits two windows"
    );
}
