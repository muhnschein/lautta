// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod wait;

use lautta_core::app::Core;
use lautta_core::app_search::{ScopeEvent, SearchRequest, SearchScope};
use lautta_core::entry::Capabilities;
use lautta_core::index::store::RootState;
use lautta_core::locations::{Location, LocationKind, LocationRegistry};
use lautta_core::paths::AppPaths;
use lautta_core::provider::memory::MemoryProvider;
use lautta_core::search::MatchMode;
use lautta_core::settings::LocationPrefs;
use lautta_core::vpath::VPath;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use wait::eventually;

struct Home {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    core: Arc<Core>,
}

fn indexed(
    h: &Home,
    root: &lautta_core::index::store::RootInfo,
    text: &str,
) -> Vec<lautta_core::search::SearchHit> {
    let names = lautta_core::search::NameMatcher::new(text, MatchMode::Substring).unwrap();
    h.core
        .index_query(
            root,
            &VPath::root(),
            &names,
            false,
            &AtomicBool::new(false),
            &|_| true,
        )
        .0
}

async fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["Documents", "Downloads", "Pictures"] {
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

fn write(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

async fn index_everything(h: &Home) {
    let index = h.core.index.as_ref().unwrap();
    for t in h.core.index_targets() {
        let root = index.store.root(&t.location, &VPath::root()).unwrap();
        h.core
            .index_refresh_root(&root, &AtomicBool::new(false))
            .await
            .unwrap();
    }
}

#[derive(Default, Debug)]
struct Seen {
    batches: Vec<(usize, Vec<String>)>,
    gone: Vec<String>,
    hits: BTreeMap<usize, u64>,
    limited: BTreeMap<usize, bool>,
    errors: BTreeMap<usize, u64>,
    failed: BTreeMap<usize, lautta_core::ErrorKind>,
    sizes: BTreeMap<String, Option<u64>>,
}

async fn search(
    h: &Home,
    scope: SearchScope,
    folder: Option<&lautta_core::Uri>,
    text: &str,
    hidden: bool,
) -> Seen {
    let req = SearchRequest {
        text: text.into(),
        mode: MatchMode::for_text(text, false),
        include_hidden: hidden,
        ..Default::default()
    };
    search_with(h, scope, folder, req).await
}

async fn search_with(
    h: &Home,
    scope: SearchScope,
    folder: Option<&lautta_core::Uri>,
    req: SearchRequest,
) -> Seen {
    let seen = search_reporting_failures(h, scope, folder, req).await;
    assert!(seen.failed.is_empty(), "{:?}", seen.failed);
    seen
}

async fn search_reporting_failures(
    h: &Home,
    scope: SearchScope,
    folder: Option<&lautta_core::Uri>,
    req: SearchRequest,
) -> Seen {
    let groups = h.core.search_groups(&scope, folder);
    let (tx, mut rx) = mpsc::channel(8);
    let core = Arc::clone(&h.core);
    let task = tokio::spawn(async move {
        core.search_scope(&groups, &req, Arc::new(AtomicBool::new(false)), tx)
            .await;
    });
    let mut seen = Seen::default();
    while let Some(e) = rx.recv().await {
        match e {
            ScopeEvent::Hits { group, hits, .. } => {
                for x in &hits {
                    seen.sizes.insert(x.uri.to_string(), x.entry.size);
                }
                let mut names: Vec<String> = hits.iter().map(|x| x.uri.to_string()).collect();
                names.sort();
                seen.batches.push((group, names));
            }
            ScopeEvent::Gone { uris, .. } => seen.gone.extend(uris.iter().map(ToString::to_string)),
            ScopeEvent::Done { group, result } => match result {
                Ok(summary) => {
                    seen.hits.insert(group, summary.hits);
                    seen.limited.insert(group, summary.limited);
                    seen.errors.insert(group, summary.errors);
                }
                Err(e) => {
                    seen.failed.insert(group, e.kind);
                }
            },
            ScopeEvent::Progress { .. } => {}
        }
    }
    task.await.unwrap();
    seen
}

#[tokio::test]
async fn device_folders_and_cards_are_indexed_by_default_servers_only_when_asked() {
    let h = home().await;
    let nas = Location::remote(
        "nv-nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        None,
    );
    h.core
        .locations
        .register(nas, Arc::new(MemoryProvider::new(Capabilities::with(&[]))));
    let targets: Vec<(String, bool)> = h
        .core
        .index_targets()
        .into_iter()
        .map(|t| (t.location, t.local))
        .collect();
    assert!(
        targets.contains(&("user-documents".to_owned(), true)),
        "{targets:?}"
    );
    assert!(
        !targets.iter().any(|(l, _)| l == "nv-nas"),
        "servers wait for their opt-in"
    );
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-nas")
        })
        .unwrap();
    assert!(h
        .core
        .index_targets()
        .iter()
        .any(|t| t.location == "nv-nas" && !t.local));
}

#[tokio::test]
async fn a_search_answers_from_the_index_then_corrects_what_changed() {
    let h = home().await;
    write(&h.root.join("Documents/Finance/budget-2026.ods"));
    write(&h.root.join("Documents/old-budget.txt"));
    index_everything(&h).await;
    std::fs::remove_file(h.root.join("Documents/old-budget.txt")).unwrap();
    write(&h.root.join("Downloads/budget-new.pdf"));
    let seen = search(&h, SearchScope::Device, None, "budget", false).await;
    let first = &seen.batches[0].1;
    assert!(
        first.contains(&"lautta://user-documents/old-budget.txt".to_owned()),
        "the first answer comes from the index, made before the delete: {first:?}"
    );
    assert!(
        !first.iter().any(|u| u.contains("budget-new")),
        "the index knew nothing of the new file yet"
    );
    assert_eq!(
        seen.gone,
        vec!["lautta://user-documents/old-budget.txt"],
        "the check drops the deleted file"
    );
    assert!(
        seen.batches
            .iter()
            .skip(1)
            .any(|(_, b)| b.contains(&"lautta://user-downloads/budget-new.pdf".to_owned())),
        "and adds the new one: {:?}",
        seen.batches
    );
    assert_eq!(seen.hits[&0], 2);
}

#[tokio::test]
async fn filters_pick_from_every_indexed_name_before_the_answer_is_capped() {
    let h = home().await;
    let many = h.root.join("Documents/aaa");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..2100 {
        std::fs::write(many.join(format!("photo-{i}.jpg")), b"").unwrap();
    }
    for i in 0..3 {
        write(&h.root.join(format!("Documents/zzz/deeper/report-{i}.pdf")));
    }
    index_everything(&h).await;
    let req = SearchRequest {
        types: std::iter::once("document".to_owned()).collect(),
        ..Default::default()
    };
    let seen = search_with(&h, SearchScope::Device, None, req).await;
    let found: Vec<&String> = seen.batches.iter().flat_map(|(_, b)| b).collect();
    assert_eq!(
        found.iter().filter(|u| u.contains("/report-")).count(),
        3,
        "every document is found: {} names",
        found.len()
    );
}

#[tokio::test]
async fn index_answers_respect_hidden_folders_the_folder_scope_and_accents() {
    let h = home().await;
    write(&h.root.join("Documents/.private/secret-notes.txt"));
    write(&h.root.join("Documents/Uni/Café notes.md"));
    write(&h.root.join("Documents/notes.txt"));
    index_everything(&h).await;
    let all = search(&h, SearchScope::Device, None, "notes", false).await;
    let names: Vec<&String> = all.batches.iter().flat_map(|(_, b)| b).collect();
    assert!(
        !names.iter().any(|u| u.contains("secret")),
        "hidden folders stay out: {names:?}"
    );
    let hidden = search(&h, SearchScope::Device, None, "notes", true).await;
    assert!(hidden
        .batches
        .iter()
        .flat_map(|(_, b)| b)
        .any(|u| u.contains("secret")));
    let uni = lautta_core::Uri::parse("lautta://user-documents/Uni").unwrap();
    let folder = search(&h, SearchScope::Folder, Some(&uni), "notes", false).await;
    let names: Vec<&String> = folder.batches.iter().flat_map(|(_, b)| b).collect();
    assert_eq!(
        names,
        vec!["lautta://user-documents/Uni/Caf%C3%A9%20notes.md"],
        "only below the folder"
    );
    let accent = search(&h, SearchScope::Folder, Some(&uni), "cafe", false).await;
    assert_eq!(accent.hits[&0], 1, "accents don't matter");
}

#[tokio::test]
async fn an_unindexed_location_is_walked_as_before() {
    let h = home().await;
    write(&h.root.join("Documents/budget.ods"));
    let seen = search(&h, SearchScope::Device, None, "budget", false).await;
    assert_eq!(seen.hits[&0], 1);
    assert!(seen.gone.is_empty());
    let status = h.core.index_status();
    assert!(
        status.iter().all(|s| s.state == RootState::Pending),
        "searching builds no index by itself"
    );
}

#[tokio::test]
async fn the_worker_builds_the_device_index_while_the_app_is_open_and_pauses_behind() {
    let h = home().await;
    write(&h.root.join("Documents/a/b/c/deep-note.txt"));
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    h.core.index_set_conditions(|c| c.app_active = true);
    let ready = async {
        loop {
            let local: Vec<_> = h.core.index_status().into_iter().filter(|s| s.local).collect();
            if !local.is_empty() && local.iter().all(|s| s.state == RootState::Ready) {
                break;
            }
            changes.changed().await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(20), ready)
        .await
        .expect("device index built");
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    assert_eq!(indexed(&h, &docs, "deep-note").len(), 1);
    h.core.index_set_conditions(|c| c.app_active = false);
    assert_eq!(index.running(), None, "no worker in the background");
    write(&h.root.join("Documents/charger-note.txt"));
    index.store.set_state(docs.id, RootState::Pending, None).unwrap();
    h.core.index_set_conditions(|c| {
        c.index_on_charger = true;
        c.charging = true;
        c.battery = Some(80);
    });
    let crawled = async {
        while indexed(&h, &docs, "charger-note").is_empty() {
            changes.changed().await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(20), crawled)
        .await
        .expect("on the charger it works in the background");
}

#[tokio::test]
async fn servers_are_crawled_only_while_the_app_is_in_the_foreground() {
    let h = home().await;
    let nas = Arc::new(MemoryProvider::new(Capabilities::with(&[])));
    nas.add_file("/Films/holiday.mkv", b"x", 1_000);
    nas.add_file("/Music/song.flac", b"x", 1_000);
    let location = Location::remote(
        "nv-nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        None,
    );
    h.core
        .locations
        .register(location, Arc::<MemoryProvider>::clone(&nas));
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-nas")
        })
        .unwrap();
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    let nas_state = |h: &Home| {
        h.core
            .index_status()
            .into_iter()
            .find(|s| s.location == "nv-nas")
            .map(|s| s.state)
    };

    h.core.index_set_conditions(|c| {
        c.index_on_charger = true;
        c.charging = true;
        c.battery = Some(80);
    });
    assert!(!index.servers_running(), "no server crawl in the background");
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let local: Vec<_> = h.core.index_status().into_iter().filter(|s| s.local).collect();
            if !local.is_empty() && local.iter().all(|s| s.state == RootState::Ready) {
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("device index built on the charger");
    assert_eq!(nas_state(&h), Some(RootState::Pending));

    let hold = nas.hold_next("stat", "/");
    h.core.index_set_conditions(|c| c.app_active = true);
    assert!(
        index.servers_running(),
        "the app in front crawls servers, search closed or not"
    );
    hold.reached.await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while index.running().is_some() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the device crawl in front finds nothing new");
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    write(&h.root.join("Documents/charger-note.txt"));
    index.store.set_state(docs.id, RootState::Pending, None).unwrap();
    h.core.index_set_conditions(|c| c.app_active = false);
    assert!(
        !index.servers_running(),
        "leaving the foreground stops the server crawl"
    );
    tokio::time::timeout(Duration::from_secs(20), async {
        while indexed(&h, &docs, "charger-note").is_empty() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the charger keeps the device crawl going");
    hold.release.send(()).ok();
    let listed = |c: &String| c.starts_with("list ");
    eventually("the held folder to finish", || nas.calls().iter().any(listed)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let calls = nas.calls();
    assert!(
        !calls.iter().any(|c| c.contains("Films") || c.contains("Music")),
        "the stopped crawl leaves the subfolders for later: {calls:?}"
    );
    assert_ne!(nas_state(&h), Some(RootState::Ready));

    h.core.index_set_conditions(|c| c.app_active = true);
    tokio::time::timeout(Duration::from_secs(20), async {
        while nas_state(&h) != Some(RootState::Ready) {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the server index finishes in the foreground");
    let root = index.store.root("nv-nas", &VPath::root()).unwrap();
    assert_eq!(indexed(&h, &root, "holiday").len(), 1);
}

#[tokio::test]
async fn on_the_charger_servers_are_indexed_on_wifi_and_on_mobile_data_only_when_allowed() {
    use lautta_core::bridge::Network;
    let h = home().await;
    let nas = Arc::new(MemoryProvider::new(Capabilities::with(&[])));
    nas.add_file("/Films/holiday.mkv", b"x", 1_000);
    let location = Location::remote(
        "nv-nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        None,
    );
    h.core
        .locations
        .register(location, Arc::<MemoryProvider>::clone(&nas));
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-nas")
        })
        .unwrap();
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    h.core.index_set_conditions(|c| {
        c.index_on_charger = true;
        c.charging = true;
        c.battery = Some(80);
        c.network = Network::Mobile;
    });
    assert!(!index.servers_running(), "mobile data is off limits by default");
    let waits = |core: &Core| -> Vec<(bool, bool)> {
        core.index_status()
            .into_iter()
            .map(|s| (s.local, s.waits_for_wifi))
            .collect()
    };
    assert!(
        waits(&h.core).iter().all(|(local, waiting)| local != waiting),
        "the server waits for Wi-Fi, the device does not: {:?}",
        waits(&h.core)
    );
    changes.borrow_and_update();
    h.core.index_set_conditions(|c| c.index_on_mobile = true);
    assert!(changes.has_changed().unwrap(), "the settings page hears of it");
    assert!(
        waits(&h.core).iter().all(|(_, waiting)| !waiting),
        "nothing waits once mobile data is allowed"
    );
    h.core.index_set_conditions(|c| c.index_on_mobile = false);
    h.core.index_set_conditions(|c| c.network = Network::Offline);
    assert!(!index.servers_running(), "no network, no server");
    h.core.index_set_conditions(|c| c.app_active = true);
    assert!(!index.servers_running(), "also with Lautta in front");
    h.core.index_set_conditions(|c| {
        c.app_active = false;
        c.network = Network::Wifi;
    });
    assert!(
        index.servers_running(),
        "Wi-Fi and the charger are enough in the background"
    );
    let ready = async {
        loop {
            let nas_ready = h
                .core
                .index_status()
                .into_iter()
                .any(|s| s.location == "nv-nas" && s.state == RootState::Ready);
            if nas_ready {
                break;
            }
            changes.changed().await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(20), ready)
        .await
        .expect("the server index is built in the background");
    let root = index.store.root("nv-nas", &VPath::root()).unwrap();
    assert_eq!(indexed(&h, &root, "holiday").len(), 1);

    let hold = nas.hold_next("stat", "/");
    h.core.index_restart();
    h.core.index_set_conditions(|c| c.network = Network::Mobile);
    assert!(
        !index.servers_running(),
        "switching to mobile data stops the crawl"
    );
    drop(hold);
    let mut settings = h.core.settings();
    settings.index_on_charger = true;
    settings.index_on_mobile = true;
    h.core.apply_settings(settings);
    h.core.index_kick();
    assert!(index.servers_running(), "the setting allows mobile data");
}

#[tokio::test]
async fn an_indexed_search_past_its_limit_shows_the_limit_and_says_the_list_is_cut() {
    use lautta_core::index::store::QUERY_LIMIT;
    let h = home().await;
    for i in 0..QUERY_LIMIT {
        write(&h.root.join(format!("Documents/note-{i}.txt")));
    }
    index_everything(&h).await;
    let seen = search(&h, SearchScope::Device, None, "note", false).await;
    assert_eq!(seen.hits[&0], QUERY_LIMIT as u64);
    assert!(!seen.limited[&0], "exactly the limit is the whole list");
    write(&h.root.join("Documents/note-more.txt"));
    index_everything(&h).await;
    let seen = search(&h, SearchScope::Device, None, "note", false).await;
    assert_eq!(seen.hits[&0], QUERY_LIMIT as u64);
    assert!(seen.limited[&0], "one past the limit is cut");
    let shown: usize = seen.batches.iter().map(|(_, b)| b.len()).sum();
    assert_eq!(shown, QUERY_LIMIT);
}

#[tokio::test]
async fn an_indexed_device_counts_as_searched_beside_a_folder_that_fails() {
    let h = home().await;
    write(&h.root.join("Documents/budget.txt"));
    index_everything(&h).await;
    let broken = MemoryProvider::new(Capabilities::with(&[]));
    broken.fail_next(
        "list",
        "",
        lautta_core::Error::kind(lautta_core::ErrorKind::PermissionDenied),
    );
    h.core.locations.register(
        Location::remote("user-broken", LocationKind::UserFolder, "Broken", None),
        Arc::new(broken),
    );
    let seen = search(&h, SearchScope::Device, None, "budget", false).await;
    assert_eq!((seen.hits[&0], seen.errors[&0]), (1, 1));
}

#[tokio::test]
async fn two_indexed_folders_past_their_limit_say_the_list_is_cut() {
    use lautta_core::index::store::QUERY_LIMIT;
    let h = home().await;
    for folder in ["Documents", "Downloads"] {
        for i in 0..=QUERY_LIMIT {
            write(&h.root.join(format!("{folder}/note-{i}.txt")));
        }
    }
    index_everything(&h).await;
    let seen = search(&h, SearchScope::Device, None, "note", false).await;
    assert!(seen.limited[&0]);
}

#[tokio::test]
async fn a_broken_pattern_on_an_indexed_device_fails_the_search() {
    let h = home().await;
    write(&h.root.join("Documents/budget.txt"));
    index_everything(&h).await;
    let req = SearchRequest {
        text: "[budget".into(),
        mode: MatchMode::for_text("[budget", false),
        ..Default::default()
    };
    let seen = search_reporting_failures(&h, SearchScope::Device, None, req).await;
    assert_eq!(
        seen.failed.get(&0),
        Some(&lautta_core::ErrorKind::InvalidArgument)
    );
}

#[tokio::test]
async fn folders_found_through_the_index_show_no_size() {
    let h = home().await;
    std::fs::create_dir_all(h.root.join("Documents/Holiday")).unwrap();
    index_everything(&h).await;
    let seen = search(&h, SearchScope::Device, None, "Holiday", false).await;
    assert_eq!(seen.sizes.get("lautta://user-documents/Holiday"), Some(&None));
}

#[tokio::test]
async fn forgetting_a_removed_account_drops_its_names_and_recent_searches() {
    let h = home().await;
    let index = h.core.index.as_ref().unwrap();
    index.store.root("nv-account:3", &VPath::root()).unwrap();
    index.store.root("nv-account:4", &VPath::root()).unwrap();
    h.core.recent_searches.add("nv-account:3", "holiday").unwrap();
    h.core.recent_searches.add("nv-account:4", "taxes").unwrap();
    h.core.purge_location_data("nv-account:3").unwrap();
    h.core.index_forget_unwanted();
    let roots: Vec<String> = index
        .store
        .roots()
        .unwrap()
        .into_iter()
        .map(|r| r.location)
        .filter(|l| l.starts_with("nv-account:"))
        .collect();
    assert_eq!(roots, ["nv-account:4"], "only the removed account's names go");
    assert!(h.core.recent_searches.list("nv-account:3").unwrap().is_empty());
    assert_eq!(h.core.recent_searches.list("nv-account:4").unwrap(), ["taxes"]);
}

#[tokio::test]
async fn a_search_inside_a_hidden_folder_finds_its_files_once_indexed() {
    let h = home().await;
    write(&h.root.join("Documents/.notes/todo.txt"));
    write(&h.root.join("Documents/.notes/.deeper/todo.txt"));
    let notes = lautta_core::Uri::parse("lautta://user-documents/.notes").unwrap();
    let walked = search(&h, SearchScope::Folder, Some(&notes), "todo", false).await;
    index_everything(&h).await;
    let indexed = search(&h, SearchScope::Folder, Some(&notes), "todo", false).await;
    let hits = |s: &Seen| s.hits.get(&0).copied();
    assert_eq!(
        hits(&walked),
        Some(1),
        "the walk finds it, not the one in a hidden folder below"
    );
    assert_eq!(hits(&indexed), Some(1), "the index finds the same");
}

#[tokio::test]
async fn a_glob_with_character_classes_finds_the_same_once_indexed() {
    let h = home().await;
    write(&h.root.join("Documents/photo.jpg"));
    write(&h.root.join("Documents/scan.png"));
    write(&h.root.join("Documents/notes.txt"));
    let documents = lautta_core::Uri::parse("lautta://user-documents/").unwrap();
    let walked = search(&h, SearchScope::Folder, Some(&documents), "*.[jp][pn]g", false).await;
    index_everything(&h).await;
    let indexed = search(&h, SearchScope::Folder, Some(&documents), "*.[jp][pn]g", false).await;
    let hits = |s: &Seen| s.hits.get(&0).copied();
    assert_eq!(hits(&walked), Some(2), "the walk finds both pictures");
    assert_eq!(hits(&indexed), Some(2), "the index finds both pictures too");
}

fn set_modified(path: &Path, ago: Duration) {
    std::fs::File::open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - ago)
        .unwrap();
}

const HOUR: Duration = Duration::from_hours(1);

async fn indexed_then_rewritten_in_place(h: &Home, name: &str, data: &[u8]) {
    let file = h.root.join("Documents").join(name);
    write(&file);
    set_modified(&file, 30 * 24 * HOUR);
    set_modified(&h.root.join("Documents"), HOUR);
    index_everything(h).await;
    std::fs::write(&file, data).unwrap();
}

#[tokio::test]
async fn a_file_grown_in_place_matches_a_size_filter_once_indexed() {
    let h = home().await;
    indexed_then_rewritten_in_place(&h, "log.txt", &vec![b'x'; 2 << 20]).await;
    let req = SearchRequest {
        text: "log".into(),
        mode: MatchMode::for_text("log", false),
        size_preset: "gt1m".into(),
        ..Default::default()
    };
    let seen = search_with(&h, SearchScope::Device, None, req).await;
    assert_eq!(seen.hits.get(&0), Some(&1), "{seen:?}");
    assert_eq!(
        seen.sizes.get("lautta://user-documents/log.txt"),
        Some(&Some(2 << 20)),
        "the hit shows the size it has now"
    );
}

#[tokio::test]
async fn a_file_saved_in_place_today_matches_today_once_indexed() {
    let h = home().await;
    indexed_then_rewritten_in_place(&h, "notes.txt", b"saved again").await;
    let req = SearchRequest {
        text: "notes".into(),
        mode: MatchMode::for_text("notes", false),
        date_preset: "today".into(),
        ..Default::default()
    };
    let seen = search_with(&h, SearchScope::Device, None, req).await;
    assert_eq!(seen.hits.get(&0), Some(&1), "{seen:?}");
}

#[tokio::test]
async fn a_file_shrunk_in_place_no_longer_matches_a_size_filter_once_indexed() {
    let h = home().await;
    let file = h.root.join("Documents/big.bin");
    write(&file);
    std::fs::write(&file, vec![b'x'; 2 << 20]).unwrap();
    set_modified(&h.root.join("Documents"), HOUR);
    index_everything(&h).await;
    std::fs::write(&file, b"small").unwrap();
    let req = SearchRequest {
        text: "big".into(),
        mode: MatchMode::for_text("big", false),
        size_preset: "gt1m".into(),
        ..Default::default()
    };
    let seen = search_with(&h, SearchScope::Device, None, req).await;
    assert_eq!(seen.hits.get(&0), Some(&0), "{seen:?}");
}

fn best_first(h: &Home, below: &str, text: &str, hidden: bool) -> (Vec<String>, bool) {
    let index = h.core.index.as_ref().unwrap();
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    let names = lautta_core::search::NameMatcher::new(text, MatchMode::Fuzzy).unwrap();
    let below = VPath::parse(below.as_bytes()).unwrap();
    let (hits, limited) = h
        .core
        .index_query(&docs, &below, &names, hidden, &AtomicBool::new(false), &|_| true);
    (hits.iter().map(|hit| hit.uri.path.display()).collect(), limited)
}

async fn walked(h: &Home, folder: &lautta_core::Uri, text: &str, hidden: bool) -> Vec<String> {
    let req = SearchRequest {
        text: text.into(),
        mode: MatchMode::Fuzzy,
        include_hidden: hidden,
        ..Default::default()
    };
    let seen = search_with(h, SearchScope::Folder, Some(folder), req).await;
    let mut found: Vec<String> = seen
        .batches
        .iter()
        .flat_map(|(_, batch)| batch)
        .map(|uri| lautta_core::Uri::parse(uri).unwrap().path.display())
        .collect();
    found.sort();
    found
}

#[tokio::test]
async fn a_fuzzy_search_finds_the_same_names_walked_and_from_the_index() {
    let h = home().await;
    for name in [
        "Uni/Annual - Report 2025.pdf",
        "Uni/report annual.txt",
        "Uni/draft report.txt",
        "Uni/Deep/reannualport.md",
        "Uni/Deep/R\u{e9}sum\u{e9} annual.txt",
        "Uni/.hidden/annual report.txt",
        "Uni/.annual report.txt",
        "Uni-old/annual report.txt",
        "Uni/notes.txt",
    ] {
        write(&h.root.join("Documents").join(name));
    }
    let uni = lautta_core::Uri::parse("lautta://user-documents/Uni").unwrap();
    let queries = [
        ("annual report", 3),
        ("report annual", 3),
        ("anrep", 1),
        ("'port' | ^an", 1),
        ("report !draft", 3),
        ("'Report", 1),
        ("^report txt$", 1),
        ("'annual 'report", 2),
        ("resume", 1),
        ("zzz", 0),
        ("", 7),
    ];
    let mut by_walk = Vec::new();
    for (text, count) in queries {
        let found = walked(&h, &uni, text, false).await;
        assert_eq!(found.len(), count, "{text:?} walked: {found:?}");
        by_walk.push(found);
    }
    let hidden_walk = walked(&h, &uni, "annual report", true).await;
    assert_eq!(hidden_walk.len(), 5, "{hidden_walk:?}");
    index_everything(&h).await;
    for ((text, _), found) in queries.iter().zip(by_walk) {
        let (mut indexed, limited) = best_first(&h, "/Uni", text, false);
        indexed.sort();
        assert_eq!(indexed, found, "{text:?}");
        assert!(!limited);
    }
    let (mut hidden, _) = best_first(&h, "/Uni", "annual report", true);
    hidden.sort();
    assert_eq!(hidden, hidden_walk);
    assert_eq!(
        walked(&h, &uni, "anrep", false).await.len(),
        1,
        "the search itself asks the index alike"
    );
}

#[tokio::test]
async fn index_answers_come_best_match_first() {
    let h = home().await;
    for name in [
        "a/myreport.pdf",
        "b/annualReport.pdf",
        "c/annual report.pdf",
        "d/report.pdf",
        "e/report",
        "f/r e p o r t.pdf",
    ] {
        write(&h.root.join("Documents").join(name));
    }
    index_everything(&h).await;
    assert_eq!(
        best_first(&h, "/", "report", false).0,
        [
            "e/report",
            "d/report.pdf",
            "c/annual report.pdf",
            "f/r e p o r t.pdf",
            "b/annualReport.pdf",
            "a/myreport.pdf",
        ]
    );
}

#[tokio::test]
async fn a_stopped_index_query_reads_no_further_and_answers_nothing() {
    let h = home().await;
    for i in 0..600 {
        write(&h.root.join(format!("Documents/report-{i}.txt")));
    }
    index_everything(&h).await;
    let index = h.core.index.as_ref().unwrap();
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    let names = lautta_core::search::NameMatcher::new("report", MatchMode::Fuzzy).unwrap();
    let stopped = AtomicBool::new(true);
    let asked = std::cell::Cell::new(0);
    let (hits, limited) = h
        .core
        .index_query(&docs, &VPath::root(), &names, false, &stopped, &|_| {
            asked.set(asked.get() + 1);
            true
        });
    assert!(hits.is_empty() && !limited);
    assert_eq!(asked.get(), 0, "no row is read once stopped");
    let midway = AtomicBool::new(false);
    let (hits, limited) = h
        .core
        .index_query(&docs, &VPath::root(), &names, false, &midway, &|_| {
            asked.set(asked.get() + 1);
            if asked.get() == 300 {
                midway.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            true
        });
    assert!(
        hits.is_empty() && !limited,
        "a stopped query gives no partial list"
    );
    assert_eq!(
        asked.get(),
        512,
        "rows are read up to the end of the chunk it stopped in"
    );
    assert_eq!(best_first(&h, "/", "report", false).0.len(), 600);
}

#[tokio::test]
async fn past_its_limit_the_index_keeps_the_best_matches_and_says_the_list_is_cut() {
    use lautta_core::index::store::QUERY_LIMIT;
    let h = home().await;
    let weak = h.root.join("Documents/aaa");
    std::fs::create_dir_all(&weak).unwrap();
    for i in 0..QUERY_LIMIT - 2 {
        std::fs::write(weak.join(format!("xrexpoxrtx-{i}.txt")), b"").unwrap();
    }
    write(&h.root.join("Documents/zzz/report.txt"));
    write(&h.root.join("Documents/zzz/deeper/annual report.txt"));
    index_everything(&h).await;
    let (found, limited) = best_first(&h, "/", "report", false);
    assert_eq!(found.len(), QUERY_LIMIT);
    assert!(!limited, "exactly the limit is the whole list");
    assert_eq!(found[..2], ["zzz/report.txt", "zzz/deeper/annual report.txt"]);
    for i in 0..3 {
        std::fs::write(weak.join(format!("xrexpoxrtx-more-{i}.txt")), b"").unwrap();
    }
    index_everything(&h).await;
    let (found, limited) = best_first(&h, "/", "report", false);
    assert_eq!(found.len(), QUERY_LIMIT);
    assert!(limited, "one past the limit is cut");
    assert_eq!(found[..2], ["zzz/report.txt", "zzz/deeper/annual report.txt"]);
    assert!(
        !found.iter().any(|name| name.contains("-more-")),
        "among equal scores the longer names are the ones cut"
    );
    let index = h.core.index.as_ref().unwrap();
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    let names = lautta_core::search::NameMatcher::new("report", MatchMode::Fuzzy).unwrap();
    let running = AtomicBool::new(false);
    let (kept, limited) = h
        .core
        .index_query(&docs, &VPath::root(), &names, false, &running, &|hit| {
            !hit.uri.path.display().contains("xrexpoxrtx-1")
        });
    assert!(!limited, "names the filter drops do not count toward the limit");
    let dropped = (0..QUERY_LIMIT - 2)
        .filter(|i| i.to_string().starts_with('1'))
        .count();
    assert!(dropped > 3);
    assert_eq!(kept.len(), QUERY_LIMIT + 3 - dropped);
}

#[tokio::test]
async fn a_list_cut_at_its_limit_keeps_the_newest_of_equal_matches() {
    use lautta_core::index::store::QUERY_LIMIT;
    let h = home().await;
    for i in 0..QUERY_LIMIT + 50 {
        let photo = h.root.join(format!("Pictures/{i:05}.jpg"));
        write(&photo);
        let age = if i % 2 == 0 { 1 } else { 30 };
        set_modified(&photo, Duration::from_secs(age * 86_400));
    }
    index_everything(&h).await;
    for (text, types) in [("", vec!["image".to_owned()]), ("jpg", Vec::new())] {
        let req = SearchRequest {
            text: text.into(),
            types: types.into_iter().collect(),
            ..Default::default()
        };
        let seen = search_with(&h, SearchScope::Device, None, req).await;
        assert!(seen.limited[&0]);
        let recent = (0..QUERY_LIMIT + 50).step_by(2);
        let missing: Vec<usize> = recent
            .filter(|i| {
                !seen
                    .sizes
                    .contains_key(&format!("lautta://user-pictures/{i:05}.jpg"))
            })
            .collect();
        assert_eq!(missing, [0usize; 0], "searching {text:?}");
    }
}

#[tokio::test]
async fn files_put_on_a_fat_card_elsewhere_are_found_once_it_is_back() {
    let h = home().await;
    let dir = h.root.join("card");
    std::fs::create_dir_all(&dir).unwrap();
    let card = MemoryProvider::new(Capabilities::with(&[lautta_core::entry::cap::CASE_INSENSITIVE]));
    let put_in = || {
        let location = Location::local("vol-CARD", LocationKind::Volume, "CARD", dir.clone());
        h.core.locations.register(location, Arc::new(card.clone()));
    };
    let folders = ["", "DCIM", "DCIM/100CANON"];
    let keep_dates = || folders.iter().for_each(|f| card.set_mtime(f, 0));
    let lists = || card.calls().iter().filter(|c| c.starts_with("list ")).count();
    card.add_file("DCIM/100CANON/IMG_0001.JPG", b"x", 0);
    keep_dates();
    put_in();
    index_everything(&h).await;
    let root = h
        .core
        .index
        .as_ref()
        .unwrap()
        .store
        .root("vol-CARD", &VPath::root())
        .unwrap();
    let read = lists();
    index_everything(&h).await;
    assert_eq!(lists(), read, "a card that stayed in is not read again");
    card.add_file("DCIM/100CANON/IMG_0002.JPG", b"x", 0);
    keep_dates();
    index_everything(&h).await;
    assert_eq!(indexed(&h, &root, "IMG").len(), 1);
    put_in();
    index_everything(&h).await;
    assert_eq!(indexed(&h, &root, "IMG").len(), 2);
    assert_eq!(lists(), read * 2, "every folder once");
}

fn charger(c: &mut lautta_core::index::sched::Conditions) {
    c.index_on_charger = true;
    c.charging = true;
    c.battery = Some(80);
}

async fn until_idle(h: &Home) {
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    tokio::time::timeout(Duration::from_secs(20), async {
        while index.running().is_some() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the worker ends");
}

async fn until_indexed(h: &Home, location: &str, text: &str) {
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    let root = index.store.root(location, &VPath::root()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while indexed(h, &root, text).is_empty() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{text} indexed in {location}"));
}

async fn device_index_built_in_front(h: &Home) {
    h.core.index_set_conditions(|c| c.app_active = true);
    until_idle(h).await;
    assert!(h
        .core
        .index_status()
        .iter()
        .filter(|s| s.local)
        .all(|s| s.state == RootState::Ready));
}

#[tokio::test]
async fn plugging_in_behind_rechecks_the_device_folders() {
    let h = home().await;
    device_index_built_in_front(&h).await;
    h.core.index_set_conditions(|c| c.app_active = false);
    write(&h.root.join("Documents/late/plugged-note.txt"));
    h.core.index_set_conditions(charger);
    until_indexed(&h, "user-documents", "plugged-note").await;
}

#[tokio::test]
async fn going_behind_while_charging_rechecks_the_device_folders() {
    let h = home().await;
    h.core.index_set_conditions(charger);
    device_index_built_in_front(&h).await;
    write(&h.root.join("Pictures/late/behind-photo.jpg"));
    h.core.index_set_conditions(|c| c.app_active = false);
    until_indexed(&h, "user-pictures", "behind-photo").await;
}

#[tokio::test]
async fn turning_the_setting_on_while_charging_behind_rechecks_the_device_folders() {
    let h = home().await;
    device_index_built_in_front(&h).await;
    h.core.index_set_conditions(|c| {
        c.app_active = false;
        c.charging = true;
        c.battery = Some(80);
    });
    write(&h.root.join("Downloads/late/setting-note.txt"));
    let mut settings = h.core.settings();
    settings.index_on_charger = true;
    h.core.apply_settings(settings);
    h.core.index_kick();
    until_indexed(&h, "user-downloads", "setting-note").await;
}

#[tokio::test]
async fn battery_ticks_while_charging_behind_recheck_nothing() {
    let h = home().await;
    device_index_built_in_front(&h).await;
    h.core.index_set_conditions(|c| {
        c.app_active = false;
        charger(c);
    });
    until_idle(&h).await;
    write(&h.root.join("Documents/late/tick-note.txt"));
    h.core.index_set_conditions(|c| c.battery = Some(81));
    h.core.index_set_conditions(|c| c.charging = true);
    until_idle(&h).await;
    let index = h.core.index.as_ref().unwrap();
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    assert!(indexed(&h, &docs, "tick-note").is_empty());
}

#[tokio::test]
async fn a_crawl_running_when_charging_starts_behind_is_checked_once_more() {
    let h = home().await;
    let mem = Arc::new(MemoryProvider::new(Capabilities::with(&[])));
    mem.add_file("/docs/inner/early.txt", b"x", 1_000);
    mem.set_mtime("/docs", 1_000);
    mem.set_mtime("/docs/inner", 1_000);
    let location = Location::local("mem-docs", LocationKind::UserFolder, "Mem", h.root.join("mem"));
    h.core
        .locations
        .register(location, Arc::<MemoryProvider>::clone(&mem));
    let hold = mem.hold_next("stat", "/docs/inner");
    h.core.index_set_conditions(|c| c.app_active = true);
    hold.reached.await.unwrap();
    mem.add_file("/docs/late-note.txt", b"x", 2_000);
    mem.set_mtime("/docs", 2_000);
    h.core.index_set_conditions(|c| {
        c.app_active = false;
        charger(c);
    });
    hold.release.send(()).ok();
    until_indexed(&h, "mem-docs", "late-note").await;
    until_idle(&h).await;
}

#[tokio::test]
async fn opening_search_in_front_rechecks_nothing() {
    let h = home().await;
    device_index_built_in_front(&h).await;
    write(&h.root.join("Documents/late/front-note.txt"));
    h.core.index_set_conditions(|c| c.search_open = true);
    assert!(
        h.core.index.as_ref().unwrap().running().is_none(),
        "with nothing due no worker starts"
    );
    write(&h.root.join("card/card-note.txt"));
    h.core.locations.register(
        Location::local("mem-card", LocationKind::Volume, "Card", h.root.join("card")),
        Arc::new(lautta_core::provider::local::LocalProvider::new(
            h.root.join("card"),
        )),
    );
    h.core.index_kick();
    until_indexed(&h, "mem-card", "card-note").await;
    until_idle(&h).await;
    let index = h.core.index.as_ref().unwrap();
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    assert!(indexed(&h, &docs, "front-note").is_empty());
}

#[tokio::test]
async fn a_search_refresh_cut_short_is_finished_by_the_worker() {
    let h = home().await;
    device_index_built_in_front(&h).await;
    let index = h.core.index.as_ref().unwrap();
    let docs = index.store.root("user-documents", &VPath::root()).unwrap();
    write(&h.root.join("Documents/late/cut-note.txt"));
    let cut = h
        .core
        .index_refresh_root(&docs, &AtomicBool::new(true))
        .await
        .unwrap();
    assert_eq!(cut, lautta_core::index::crawl::CrawlOutcome::Stopped);
    assert_eq!(
        index.store.root("user-documents", &VPath::root()).unwrap().state,
        RootState::Crawling
    );
    h.core.index_kick();
    until_idle(&h).await;
    assert_eq!(
        index.store.root("user-documents", &VPath::root()).unwrap().state,
        RootState::Ready
    );
    assert!(!indexed(&h, &docs, "cut-note").is_empty());
}

async fn indexed_server(h: &Home, files: &[&str]) -> Arc<MemoryProvider> {
    let nas = Arc::new(MemoryProvider::new(Capabilities::with(&[
        lautta_core::entry::cap::WRITE,
    ])));
    for f in files {
        nas.add_file(f, b"x", 1_000);
    }
    let location = Location::remote(
        "nv-nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        None,
    );
    h.core
        .locations
        .register(location, Arc::<MemoryProvider>::clone(&nas));
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-nas")
        })
        .unwrap();
    h.core.index_set_conditions(|c| c.app_active = true);
    until_indexed(h, "nv-nas", files[0].rsplit('/').next().unwrap()).await;
    until_idle(h).await;
    nas
}

async fn until_servers_idle(h: &Home) {
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    tokio::time::timeout(Duration::from_secs(20), async {
        while index.servers_running() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the server crawl ends");
}

fn nas_uri(path: &str) -> lautta_core::Uri {
    lautta_core::Uri::new("nv-nas", VPath::parse(path.as_bytes()).unwrap())
}

async fn until_not_indexed(h: &Home, location: &str, text: &str) {
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    let root = index.store.root(location, &VPath::root()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !indexed(h, &root, text).is_empty() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{text} still indexed in {location}"));
}

#[tokio::test]
async fn a_rename_on_an_indexed_server_shows_in_search_at_once() {
    let h = home().await;
    indexed_server(&h, &["/share/report.txt", "/share/keep.txt"]).await;
    h.core
        .rename(&nas_uri("share/report.txt"), b"final.txt")
        .await
        .unwrap();
    until_indexed(&h, "nv-nas", "final").await;
    until_not_indexed(&h, "nv-nas", "report").await;
    let seen = search(&h, SearchScope::Location("nv-nas".into()), None, "final", false).await;
    assert_eq!(
        seen.batches,
        vec![(0, vec!["lautta://nv-nas/share/final.txt".to_owned()])]
    );
}

#[tokio::test]
async fn a_search_answered_from_a_server_index_does_not_walk_the_server() {
    let h = home().await;
    let nas = indexed_server(&h, &["/share/report.txt"]).await;
    nas.clear_calls();
    let seen = search(&h, SearchScope::Location("nv-nas".into()), None, "report", false).await;
    assert_eq!(seen.hits[&0], 1);
    assert_eq!(nas.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_delete_on_an_indexed_server_drops_the_name_from_search() {
    let h = home().await;
    indexed_server(&h, &["/share/gone.txt", "/share/keep.txt"]).await;
    h.core.delete(&[nas_uri("share/gone.txt")]).await.unwrap();
    until_not_indexed(&h, "nv-nas", "gone").await;
    let index = h.core.index.as_ref().unwrap();
    let root = index.store.root("nv-nas", &VPath::root()).unwrap();
    assert_eq!(indexed(&h, &root, "keep").len(), 1);
}

#[tokio::test]
async fn files_copied_to_an_indexed_server_show_in_search() {
    let h = home().await;
    indexed_server(&h, &["/share/keep.txt"]).await;
    write(&h.root.join("Documents/copied-note.txt"));
    let started = h
        .core
        .copy_or_move(
            lautta_core::ops::OperationKind::Copy,
            vec![lautta_core::Uri::new(
                "user-documents",
                VPath::parse(b"copied-note.txt").unwrap(),
            )],
            nas_uri("share"),
        )
        .await
        .unwrap();
    assert!(matches!(started, lautta_core::app::Started::Transfer(_)));
    until_indexed(&h, "nv-nas", "copied-note").await;
}

#[tokio::test]
async fn an_indexed_search_leaves_out_folders_hidden_by_attribute() {
    use lautta_core::entry::{Entry, EntryFlags, Kind};
    let h = home().await;
    let index = h.core.index.as_ref().unwrap();
    let root = index.store.root("user-documents", &VPath::root()).unwrap();
    let mut bin = Entry::new(b"Bin", Kind::Dir);
    bin.flags = EntryFlags::HIDDEN;
    index
        .store
        .replace_folder(root.id, &VPath::root(), &[bin, Entry::new(b"Open", Kind::Dir)])
        .unwrap();
    for folder in ["Bin", "Bin/Inner", "Open"] {
        let name = format!("{}-report.txt", folder.replace('/', "-"));
        let mut entries = vec![Entry::new(name.as_bytes(), Kind::File)];
        if folder == "Bin" {
            entries.push(Entry::new(b"Inner", Kind::Dir));
        }
        index
            .store
            .replace_folder(root.id, &VPath::parse(folder.as_bytes()).unwrap(), &entries)
            .unwrap();
    }
    index.store.finish_pass(root.id, root.pass, 1).unwrap();
    let root = index.store.ready_root("user-documents", &VPath::root()).unwrap();
    let found = |below: &str, hidden: bool| -> Vec<String> {
        let names = lautta_core::search::NameMatcher::new("report", MatchMode::Substring).unwrap();
        let mut out: Vec<String> = h
            .core
            .index_query(
                &root,
                &VPath::parse(below.as_bytes()).unwrap(),
                &names,
                hidden,
                &AtomicBool::new(false),
                &|_| true,
            )
            .0
            .into_iter()
            .map(|hit| hit.uri.path.display())
            .collect();
        out.sort();
        out
    };
    assert_eq!(found("", false), vec!["Open/Open-report.txt"]);
    assert_eq!(found("", true).len(), 3);
    assert_eq!(
        found("Bin", false),
        vec!["Bin/Bin-report.txt", "Bin/Inner/Bin-Inner-report.txt"],
        "a search inside the hidden folder finds its files"
    );
    assert_eq!(found("Bin/Inner", false), vec!["Bin/Inner/Bin-Inner-report.txt"]);
}

#[tokio::test]
async fn a_failed_server_waits_out_battery_ticks_and_is_tried_again_on_a_new_network() {
    use lautta_core::bridge::Network;
    use lautta_core::error::{Error, ErrorKind};
    let h = home().await;
    let nas = Arc::new(MemoryProvider::new(Capabilities::with(&[])));
    nas.add_file("/Films/holiday.mkv", b"x", 1_000);
    nas.fail_next("stat", "/", Error::kind(ErrorKind::ConnectionLost));
    let location = Location::remote(
        "nv-nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        None,
    );
    h.core
        .locations
        .register(location, Arc::<MemoryProvider>::clone(&nas));
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-nas")
        })
        .unwrap();
    let index = h.core.index.as_ref().unwrap();
    let mut changes = index.subscribe();
    let nas_state = |h: &Home| {
        h.core
            .index_status()
            .into_iter()
            .find(|s| s.location == "nv-nas")
            .map(|s| s.state)
    };
    h.core.index_set_conditions(|c| {
        c.app_active = true;
        c.network = Network::Wifi;
        c.battery = Some(60);
    });
    tokio::time::timeout(Duration::from_secs(20), async {
        while nas_state(&h) != Some(RootState::Failed) || index.servers_running() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the server index fails");
    until_idle(&h).await;
    let ticks = |h: &Home, levels: [u8; 3]| {
        for level in levels {
            h.core.index_set_conditions(|c| c.battery = Some(level));
            assert!(
                h.core.index.as_ref().unwrap().running().is_none(),
                "nothing is due on the device at {level} %"
            );
        }
    };
    let tried = |nas: &MemoryProvider| nas.calls().iter().any(|c| c.starts_with("stat"));
    nas.clear_calls();
    ticks(&h, [59, 58, 57]);
    until_servers_idle(&h).await;
    assert!(!tried(&nas), "battery ticks wait: {:?}", nas.calls());

    nas.fail_next("stat", "/", Error::kind(ErrorKind::ConnectionLost));
    h.core.index_set_conditions(|c| c.network = Network::Ethernet);
    until_servers_idle(&h).await;
    assert!(tried(&nas), "a new network is worth a try");
    assert_eq!(nas_state(&h), Some(RootState::Failed));

    nas.clear_calls();
    ticks(&h, [56, 55, 54]);
    until_servers_idle(&h).await;
    assert!(!tried(&nas), "and then it waits again: {:?}", nas.calls());

    nas.fail_next("stat", "/", Error::kind(ErrorKind::ConnectionLost));
    let mut settings = h.core.settings();
    settings.index_on_mobile = !settings.index_on_mobile;
    h.core.apply_settings(settings);
    h.core.index_kick();
    until_servers_idle(&h).await;
    assert!(tried(&nas), "changed settings are worth a try");
    assert_eq!(nas_state(&h), Some(RootState::Failed));

    nas.clear_calls();
    ticks(&h, [53, 52, 51]);
    until_servers_idle(&h).await;
    assert!(!tried(&nas));
    h.core.index_restart();
    tokio::time::timeout(Duration::from_secs(20), async {
        while nas_state(&h) != Some(RootState::Ready) {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("a restart is worth a try, and the server answers");
}

#[tokio::test]
async fn a_failed_server_skipped_by_a_running_crawl_is_tried_again_on_a_new_network() {
    use lautta_core::bridge::Network;
    use lautta_core::error::{Error, ErrorKind};
    let h = home().await;
    let nas = indexed_server(&h, &["/share/report.txt"]).await;
    nas.fail_next("stat", "/", Error::kind(ErrorKind::ConnectionLost));
    let index = h.core.index.as_ref().unwrap();
    let root = index.store.root("nv-nas", &VPath::root()).unwrap();
    index.store.set_state(root.id, RootState::Pending, None).unwrap();
    let slow = Arc::new(MemoryProvider::new(Capabilities::with(&[])));
    slow.add_file("/later/slow.txt", b"x", 1_000);
    let hold = slow.hold_next("stat", "/");
    h.core.locations.register(
        Location::remote(
            "nv-slow",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "Slow",
            None,
        ),
        Arc::<MemoryProvider>::clone(&slow),
    );
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-slow")
        })
        .unwrap();
    h.core.index_restart();
    hold.reached.await.unwrap();
    let nas_state = || {
        h.core
            .index_status()
            .into_iter()
            .find(|s| s.location == "nv-nas")
            .map(|s| s.state)
    };
    assert_eq!(nas_state(), Some(RootState::Failed));
    h.core.index_set_conditions(|c| c.network = Network::Wifi);
    hold.release.send(()).ok();
    until_indexed(&h, "nv-slow", "slow").await;
    let mut changes = index.subscribe();
    tokio::time::timeout(Duration::from_secs(20), async {
        while nas_state() != Some(RootState::Ready) {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the failed server is tried in the same run");
}

#[tokio::test]
async fn a_change_on_a_failed_server_is_crawled_without_waiting() {
    use lautta_core::error::{Error, ErrorKind};
    let h = home().await;
    let nas = indexed_server(&h, &["/share/report.txt"]).await;
    let index = h.core.index.as_ref().unwrap();
    let root = index.store.root("nv-nas", &VPath::root()).unwrap();
    nas.fail_next("stat", "/", Error::kind(ErrorKind::ConnectionLost));
    index.store.set_state(root.id, RootState::Pending, None).unwrap();
    h.core.index_kick();
    until_servers_idle(&h).await;
    assert!(h
        .core
        .index_status()
        .iter()
        .any(|s| s.location == "nv-nas" && s.state == RootState::Failed));
    h.core
        .rename(&nas_uri("share/report.txt"), b"final.txt")
        .await
        .unwrap();
    until_indexed(&h, "nv-nas", "final").await;
}

#[tokio::test]
async fn a_move_on_an_indexed_server_shows_the_new_place_and_drops_the_old() {
    let h = home().await;
    let nas = indexed_server(&h, &["/share/in/moved-note.txt", "/share/out/keep.txt"]).await;
    let started = h
        .core
        .copy_or_move(
            lautta_core::ops::OperationKind::Move,
            vec![nas_uri("share/in/moved-note.txt")],
            nas_uri("share/out"),
        )
        .await
        .unwrap();
    assert!(matches!(started, lautta_core::app::Started::Transfer(_)));
    let index = h.core.index.as_ref().unwrap();
    let root = index.store.root("nv-nas", &VPath::root()).unwrap();
    let mut changes = index.subscribe();
    let places = || -> Vec<String> {
        indexed(&h, &root, "moved-note")
            .into_iter()
            .map(|hit| hit.uri.to_string())
            .collect()
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        while places() != ["lautta://nv-nas/share/out/moved-note.txt"] {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("indexed at {:?}", places()));
    assert!(nas.exists("/share/out/moved-note.txt"));
}

#[tokio::test]
async fn a_change_made_while_the_servers_are_crawled_is_picked_up_before_they_stop() {
    let h = home().await;
    indexed_server(&h, &["/share/report.txt"]).await;
    let b = Arc::new(MemoryProvider::new(Capabilities::with(&[])));
    b.add_file("/later/slow.txt", b"x", 1_000);
    let hold = b.hold_next("stat", "/");
    h.core.locations.register(
        Location::remote(
            "nv-slow",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "Slow",
            None,
        ),
        Arc::<MemoryProvider>::clone(&b),
    );
    h.core
        .location_prefs
        .set(&LocationPrefs {
            index_names: true,
            ..LocationPrefs::new("nv-slow")
        })
        .unwrap();
    h.core.index_restart();
    hold.reached.await.unwrap();
    h.core
        .rename(&nas_uri("share/report.txt"), b"final.txt")
        .await
        .unwrap();
    hold.release.send(()).ok();
    until_indexed(&h, "nv-slow", "slow").await;
    until_indexed(&h, "nv-nas", "final").await;
}

#[tokio::test]
async fn a_change_on_the_device_leaves_the_search_checking_every_folder() {
    let h = home().await;
    write(&h.root.join("Documents/renamed-a.txt"));
    write(&h.root.join("Documents/sub/old.txt"));
    index_everything(&h).await;
    h.core
        .rename(
            &lautta_core::Uri::new("user-documents", VPath::parse(b"renamed-a.txt").unwrap()),
            b"renamed-b.txt",
        )
        .await
        .unwrap();
    write(&h.root.join("Documents/sub/elsewhere-note.txt"));
    let docs = lautta_core::Uri::new("user-documents", VPath::root());
    let seen = search(&h, SearchScope::Folder, Some(&docs), "elsewhere-note", false).await;
    assert_eq!(seen.hits[&0], 1, "{seen:?}");
}
