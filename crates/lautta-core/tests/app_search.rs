// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lautta_core::app::Core;
use lautta_core::app_search::SearchRequest;
use lautta_core::locations::LocationRegistry;
use lautta_core::num::Num as _;
use lautta_core::ops::OperationKind;
use lautta_core::paths::AppPaths;
use lautta_core::search::MatchMode;
use lautta_core::settings::LocationPrefs;
use lautta_core::{ErrorKind, Uri};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::mpsc;

struct Home {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    core: Arc<Core>,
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

fn uri(s: &str) -> Uri {
    Uri::parse(s).unwrap()
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

async fn search_all(h: &Home, root: &Uri, req: &SearchRequest) -> Vec<String> {
    let (tx, mut rx) = mpsc::channel(8);
    let core = Arc::clone(&h.core);
    let (root2, req2) = (root.clone(), req.clone());
    let task = tokio::spawn(async move {
        core.search_tree(root2, &req2, Arc::new(AtomicBool::new(false)), tx)
            .await
    });
    let mut names = Vec::new();
    while let Some(batch) = rx.recv().await {
        names.extend(batch.iter().map(|h| h.uri.to_string()));
    }
    task.await.unwrap().unwrap();
    names.sort();
    names
}

#[tokio::test]
async fn search_streams_hits_and_remembers_the_query() {
    let h = home().await;
    write(&h.root.join("Documents/Uni/thesis_draft.odt"), b"d");
    write(&h.root.join("Documents/Uni/Thesis/final.pdf"), b"f");
    write(&h.root.join("Documents/Uni/Thesis/Thesis_notes.md"), b"n");
    write(&h.root.join("Documents/other.txt"), b"o");
    let docs = uri("lautta://user-documents/");
    let req = SearchRequest {
        text: "thesis".to_owned(),
        ..SearchRequest::default()
    };
    let hits = search_all(&h, &docs, &req).await;
    assert_eq!(
        hits,
        [
            "lautta://user-documents/Uni/Thesis",
            "lautta://user-documents/Uni/Thesis/Thesis_notes.md",
            "lautta://user-documents/Uni/thesis_draft.odt"
        ]
    );
    assert_eq!(h.core.recent_searches_of(&docs), ["thesis"]);
    assert!(
        h.core
            .recent_searches_of(&uri("lautta://user-downloads/"))
            .is_empty(),
        "recents are per location"
    );

    let glob = SearchRequest {
        text: "*.pdf".to_owned(),
        mode: MatchMode::Glob,
        ..SearchRequest::default()
    };
    assert_eq!(
        search_all(&h, &docs, &glob).await,
        ["lautta://user-documents/Uni/Thesis/final.pdf"]
    );
    assert_eq!(h.core.recent_searches_of(&docs), ["*.pdf", "thesis"]);

    let docs_only = SearchRequest {
        types: std::iter::once("document".to_owned()).collect(),
        ..SearchRequest::default()
    };
    assert_eq!(
        search_all(&h, &docs, &docs_only).await,
        [
            "lautta://user-documents/Uni/Thesis/final.pdf",
            "lautta://user-documents/Uni/thesis_draft.odt"
        ]
    );
    assert_eq!(
        h.core.recent_searches_of(&docs).len(),
        2,
        "a search without text adds no recent entry"
    );
}

#[tokio::test]
async fn search_depth_is_unlimited_locally_and_fixed_on_servers() {
    let h = home().await;
    assert_eq!(h.core.search_depth(&uri("lautta://user-documents/")), None);
    assert_eq!(
        h.core.search_depth(&uri("lautta://nv-nas/srv")),
        Some(lautta_core::search::SERVER_SEARCH_DEPTH)
    );
}

#[tokio::test]
async fn clear_cache_empties_thumbnails_listings_and_archives_only() {
    let h = home().await;
    let paths = AppPaths::new(&h.root);
    write(&paths.thumbs_dir().join("k.thumb"), &[0u8; 100]);
    write(&paths.cache_dir().join("archives/x/file"), &[0u8; 50]);
    write(&paths.cache_dir().join("other/keep"), b"other");
    write(&h.root.join("Documents/keep.txt"), b"mine");
    let docs = uri("lautta://user-documents/");
    h.core.list(&docs, |_| {}).await.unwrap();
    let sizes = h.core.cache_sizes();
    assert_eq!((sizes.thumbnails, sizes.archives), (100, 50));
    assert!(sizes.listings > 0);
    assert_eq!(sizes.total(), 150 + sizes.listings);

    let freed = h.core.clear_cache().unwrap();
    assert_eq!(freed, sizes.total());
    assert_eq!(h.core.cache_sizes().total(), 0);
    assert!(paths.thumbs_dir().is_dir(), "the folder stays");
    assert!(
        paths.cache_dir().join("other/keep").is_file(),
        "other cache files stay"
    );
    assert!(h.root.join("Documents/keep.txt").is_file());
    assert!(h.core.dircache.get(&docs).unwrap().is_none());
}

#[tokio::test]
async fn clear_cache_reports_a_cache_folder_it_cannot_read() {
    let h = home().await;
    let paths = AppPaths::new(&h.root);
    write(&paths.thumbs_dir(), b"not a folder");
    h.core.clear_cache().unwrap_err();
}

#[tokio::test]
async fn clear_app_data_reports_server_data_it_cannot_remove() {
    let h = home().await;
    let paths = AppPaths::new(&h.root);
    write(&paths.data_dir().join("netvfs"), b"not a folder");
    assert!(h.core.clear_app_data().is_err());
}

#[tokio::test]
async fn clear_cache_resets_the_thumbnail_index() {
    let h = home().await;
    let previews = h.core.previews(&tokio::runtime::Handle::current()).unwrap();
    let key = "a".repeat(64);
    previews.cache().put(&key, &[7u8; 100]).unwrap();
    assert_eq!(previews.cache().total_bytes(), 100);
    h.core.clear_cache().unwrap();
    assert_eq!(previews.cache().total_bytes(), 0);
    assert!(!previews.cache().contains(&key));
}

#[tokio::test]
async fn clear_app_data_resets_the_thumbnail_index() {
    let h = home().await;
    let previews = h.core.previews(&tokio::runtime::Handle::current()).unwrap();
    let key = "b".repeat(64);
    previews.cache().put(&key, &[7u8; 100]).unwrap();
    h.core.clear_app_data().unwrap();
    assert_eq!(previews.cache().total_bytes(), 0);
    assert!(!previews.cache().contains(&key));
    previews.cache().put(&key, &[8u8; 50]).unwrap();
    assert_eq!(previews.cache().get(&key), Some(vec![8u8; 50]));
}

#[tokio::test]
async fn clear_app_data_removes_everything_the_app_keeps() {
    let h = home().await;
    let paths = AppPaths::new(&h.root);
    h.core
        .favourites
        .add(&uri("lautta://user-documents/"), "Docs", None, true)
        .unwrap();
    h.core.recent_searches.add("user-documents", "q").unwrap();
    write(&paths.data_dir().join("netvfs/bridge.sock"), b"s");
    write(&paths.thumbs_dir().join("k.thumb"), b"x");
    write(&h.root.join("Documents/mine.txt"), b"mine");
    h.core.clear_app_data().unwrap();
    assert!(h.core.favourites.list().unwrap().is_empty());
    assert!(h.core.recent_searches.list("user-documents").unwrap().is_empty());
    assert!(
        !paths.data_dir().join("netvfs").exists(),
        "netvfs data dir is cleared"
    );
    assert!(!paths.thumbs_dir().join("k.thumb").exists());
    assert!(h.root.join("Documents/mine.txt").is_file(), "user files stay");
    h.core
        .favourites
        .add(&uri("lautta://user-documents/"), "Again", None, true)
        .unwrap();
}

#[tokio::test]
async fn after_clear_app_data_the_search_index_is_built_again_in_a_file_that_stays() {
    use lautta_core::index::store::IndexStore;
    use lautta_core::vpath::VPath;
    let h = home().await;
    let paths = AppPaths::new(&h.root);
    write(&h.root.join("Documents/before-clear.txt"), b"x");
    let index = h.core.index.as_ref().unwrap();
    let root = index.store.root("user-documents", &VPath::root()).unwrap();
    h.core
        .index_refresh_root(&root, &AtomicBool::new(false))
        .await
        .unwrap();
    assert!(h.core.index_ready_root("user-documents").is_some());
    h.core.clear_app_data().unwrap();
    assert!(
        h.core.index_ready_root("user-documents").is_none(),
        "the old names are gone"
    );
    let root = index.store.root("user-documents", &VPath::root()).unwrap();
    h.core
        .index_refresh_root(&root, &AtomicBool::new(false))
        .await
        .unwrap();
    let reopened = IndexStore::open(&paths.index_database()).unwrap();
    let ready = reopened.ready_root("user-documents", &VPath::root());
    assert!(
        ready.is_some_and(|r| r.names == 1),
        "the new index lives in the file on disk"
    );
}

#[tokio::test]
async fn clear_app_data_refuses_while_transfers_are_unfinished() {
    let h = home().await;
    let big = h.root.join("Downloads/big");
    std::fs::File::create(&big).unwrap().set_len(4 << 30).unwrap();
    let plan = h
        .core
        .plan(
            OperationKind::Copy,
            vec![uri("lautta://user-downloads/big")],
            uri("lautta://user-documents/"),
        )
        .await
        .unwrap();
    let id = h.core.start_plan(plan).await.unwrap();
    let err = h.core.clear_app_data().unwrap_err();
    assert_eq!(err.kind, ErrorKind::Locked);
    h.core.engine.cancel(id).unwrap();
    h.core
        .engine
        .wait_for(id, |s| s.state.is_finished())
        .await
        .unwrap();
    h.core.clear_app_data().unwrap();
}

#[tokio::test]
async fn location_prefs_apply_the_listing_opt_out() {
    let h = home().await;
    let docs = uri("lautta://user-documents/");
    write(&h.root.join("Documents/a"), b"a");
    let mut prefs = LocationPrefs::new("user-documents");
    prefs.no_listing_cache = true;
    prefs.display_name = Some("Papers".to_owned());
    h.core.set_location_prefs(&prefs).unwrap();
    assert!(h.core.dircache.is_disabled("user-documents"));
    assert_eq!(
        h.core
            .location_prefs
            .get("user-documents")
            .unwrap()
            .display_name
            .as_deref(),
        Some("Papers")
    );
    h.core.list(&docs, |_| {}).await.unwrap();
    assert!(h.core.dircache.get(&docs).unwrap().is_none(), "opted out");

    h.core
        .set_location_prefs(&LocationPrefs::new("user-documents"))
        .unwrap();
    assert!(!h.core.dircache.is_disabled("user-documents"));
    assert!(
        h.core.location_prefs.list().unwrap().is_empty(),
        "all-default preferences leave no row"
    );
}

mod scope {
    use super::*;
    use lautta_core::app_search::{GroupKind, ScopeEvent, SearchScope, PROGRESS_EVERY_FOLDERS};
    use lautta_core::entry::Capabilities;
    use lautta_core::locations::{Location, LocationKind};
    use lautta_core::provider::memory::MemoryProvider;
    use lautta_core::search::SearchSummary;
    use lautta_core::Error;
    use std::collections::BTreeMap;

    fn card(h: &Home) -> MemoryProvider {
        let m = MemoryProvider::new(Capabilities::with(&[]));
        let loc = Location::remote("vol-sd", LocationKind::Volume, "SD card", None);
        h.core.locations.register(loc, Arc::new(m.clone()));
        m
    }

    fn nas(h: &Home, id: &str, name: &str) -> MemoryProvider {
        let m = MemoryProvider::new(Capabilities::with(&[]));
        let loc = Location::remote(
            id,
            LocationKind::Server {
                provider: "sftp".into(),
            },
            name,
            Some(format!("sftp://{id}")),
        );
        h.core.locations.register(loc, Arc::new(m.clone()));
        m
    }

    #[derive(Default, Debug)]
    struct Seen {
        hits: BTreeMap<usize, Vec<(usize, String)>>,
        progress: BTreeMap<usize, Vec<u64>>,
        done: BTreeMap<usize, Result<SearchSummary, ErrorKind>>,
        after_done: bool,
        gone: BTreeMap<usize, Vec<String>>,
    }

    async fn run(
        h: &Home,
        scope: SearchScope,
        folder: Option<&Uri>,
        text: &str,
    ) -> (Vec<lautta_core::app_search::SearchGroup>, Seen) {
        run_as(h, scope, folder, text, MatchMode::for_text(text, false)).await
    }

    async fn run_as(
        h: &Home,
        scope: SearchScope,
        folder: Option<&Uri>,
        text: &str,
        mode: MatchMode,
    ) -> (Vec<lautta_core::app_search::SearchGroup>, Seen) {
        let groups = h.core.search_groups(&scope, folder);
        let req = SearchRequest {
            text: text.into(),
            mode,
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(4);
        let core = Arc::clone(&h.core);
        let g2 = groups.clone();
        let task = tokio::spawn(async move {
            core.search_scope(&g2, &req, Arc::new(AtomicBool::new(false)), tx)
                .await;
        });
        let mut seen = Seen::default();
        while let Some(event) = rx.recv().await {
            match event {
                ScopeEvent::Hits { group, root, hits } => {
                    seen.after_done |= seen.done.contains_key(&group);
                    seen.hits
                        .entry(group)
                        .or_default()
                        .extend(hits.iter().map(|x| (root, x.uri.to_string())));
                }
                ScopeEvent::Progress { group, folders } => {
                    seen.after_done |= seen.done.contains_key(&group);
                    seen.progress.entry(group).or_default().push(folders);
                }
                ScopeEvent::Gone { group, uris } => {
                    seen.gone
                        .entry(group)
                        .or_default()
                        .extend(uris.iter().map(ToString::to_string));
                }
                ScopeEvent::Done { group, result } => {
                    assert!(
                        seen.done.insert(group, result.map_err(|e| e.kind)).is_none(),
                        "one Done per group"
                    );
                }
            }
        }
        task.await.unwrap();
        for v in seen.hits.values_mut() {
            v.sort();
        }
        (groups, seen)
    }

    #[tokio::test]
    async fn device_scope_searches_every_user_folder_as_one_group() {
        let h = home().await;
        write(&h.root.join("Documents/Finance/budget_2026.ods"), b"x");
        write(&h.root.join("Downloads/Household budget.pdf"), b"x");
        write(&h.root.join("Pictures/holiday.jpg"), b"x");
        nas(&h, "nv-nas", "NAS").add_file("budget.txt", b"x", 0);
        card(&h).add_file("budget card.txt", b"x", 0);
        let (groups, seen) = run(&h, SearchScope::Device, None, "budget").await;
        let kinds: Vec<GroupKind> = groups.iter().map(|g| g.kind).collect();
        assert_eq!(
            kinds,
            vec![GroupKind::Device],
            "servers and memory cards stay out of This device"
        );
        let roots: Vec<String> = groups[0].roots.iter().map(|r| r.uri.to_string()).collect();
        assert!(
            roots.contains(&"lautta://user-documents/".to_owned()),
            "{roots:?}"
        );
        assert!(
            roots.contains(&"lautta://user-downloads/".to_owned()),
            "{roots:?}"
        );
        let found: Vec<&str> = seen.hits[&0].iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(
            found,
            vec![
                "lautta://user-documents/Finance/budget_2026.ods",
                "lautta://user-downloads/Household%20budget.pdf"
            ]
        );
        for (root, uri) in &seen.hits[&0] {
            assert!(
                uri.starts_with(&groups[0].roots[*root].uri.to_string()),
                "hit {uri} names its root"
            );
        }
        let done = seen.done[&0].as_ref().unwrap();
        assert_eq!(done.hits, 2);
        assert!(done.folders >= 4, "every folder of every root walked: {done:?}");
        assert!(!seen.after_done, "nothing comes after a group's Done");
        assert!(
            h.core.recent_searches.list("@device").unwrap().is_empty(),
            "a search alone is not remembered"
        );
    }

    #[tokio::test]
    async fn a_memory_card_is_searched_everywhere_and_on_its_own() {
        let h = home().await;
        write(&h.root.join("Documents/budget.ods"), b"x");
        card(&h).add_file("Work/budget card.txt", b"x", 0);
        let (groups, seen) = run(&h, SearchScope::Everywhere, None, "budget").await;
        let names: Vec<(GroupKind, &str)> = groups.iter().map(|g| (g.kind, g.name.as_str())).collect();
        assert_eq!(
            names,
            vec![(GroupKind::Device, ""), (GroupKind::Volume, "SD card")]
        );
        assert_eq!(
            seen.hits[&1],
            vec![(0, "lautta://vol-sd/Work/budget%20card.txt".to_owned())]
        );
        let (groups, _) = run(&h, SearchScope::Location("vol-sd".into()), None, "budget").await;
        let names: Vec<(GroupKind, &str)> = groups.iter().map(|g| (g.kind, g.name.as_str())).collect();
        assert_eq!(names, vec![(GroupKind::Volume, "SD card")]);
    }

    fn cloud(h: &Home, id: &str, name: &str) -> MemoryProvider {
        let m = MemoryProvider::new(Capabilities::with(&[lautta_core::entry::cap::SEARCH]));
        let loc = Location::remote(
            id,
            LocationKind::Server {
                provider: "webdav".into(),
            },
            name,
            Some(format!("webdav://{id}")),
        );
        h.core.locations.register(loc, Arc::new(m.clone()));
        m
    }

    #[tokio::test]
    async fn a_server_that_can_search_is_asked_and_not_walked() {
        let h = home().await;
        let nc = cloud(&h, "nv-cloud", "Cloud");
        nc.add_file("Docs/Budget 2027.odt", b"x", 0);
        nc.add_file("Docs/deep/a/b/c/d/budget-old.txt", b"x", 0);
        nc.add_file("Docs/.hidden/budget-secret.txt", b"x", 0);
        nc.add_file("Docs/.budget-dotfile", b"x", 0);
        nc.add_file("Pics/budget.jpg", b"x", 0);
        nc.add_file("other.txt", b"x", 0);
        let (groups, seen) = run(&h, SearchScope::Location("nv-cloud".into()), None, "BUDGET").await;
        assert_eq!(groups.len(), 1);
        let mut found: Vec<&str> = seen.hits[&0].iter().map(|(_, u)| u.as_str()).collect();
        found.sort_unstable();
        assert_eq!(
            found,
            vec![
                "lautta://nv-cloud/Docs/Budget%202027.odt",
                "lautta://nv-cloud/Docs/deep/a/b/c/d/budget-old.txt",
                "lautta://nv-cloud/Pics/budget.jpg"
            ],
            "hidden files and folders stay out"
        );
        assert_eq!(seen.done[&0].as_ref().unwrap().hits, 3);
        let calls = nc.calls();
        assert!(calls.iter().any(|c| c == "search "), "{calls:?}");
        assert!(
            !calls.iter().any(|c| c.starts_with("list")),
            "no folder is listed: {calls:?}"
        );

        let folder = uri("lautta://nv-cloud/Docs");
        let (_, seen) = run(&h, SearchScope::Folder, Some(&folder), "budget").await;
        assert_eq!(seen.hits[&0].len(), 2, "only below the folder searched");
        assert!(nc.calls().iter().any(|c| c == "search Docs"));

        let (_, seen) = run(&h, SearchScope::Location("nv-cloud".into()), None, "*budget*.txt").await;
        let found: Vec<&str> = seen.hits[&0].iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(
            found,
            vec!["lautta://nv-cloud/Docs/deep/a/b/c/d/budget-old.txt"],
            "the pattern still decides"
        );
    }

    #[tokio::test]
    async fn a_fuzzy_search_asks_the_server_for_its_longest_word_and_matches_the_rest_itself() {
        let h = home().await;
        let nc = cloud(&h, "nv-cloud", "Cloud");
        nc.add_file("Docs/Annual - Report 2025.pdf", b"x", 0);
        nc.add_file("Docs/report annual.txt", b"x", 0);
        nc.add_file("Docs/annual r-e-p.txt", b"x", 0);
        nc.add_file("Docs/annual notes.txt", b"x", 0);
        nc.add_file("Docs/a-n-n-u-a-l report.txt", b"x", 0);
        nc.add_file("Docs/annual draft report.txt", b"x", 0);
        let scope = SearchScope::Location("nv-cloud".into());
        let found = |seen: &Seen| -> Vec<String> {
            seen.hits
                .get(&0)
                .map(|hits| {
                    hits.iter()
                        .map(|(_, u)| u.rsplit('/').next().unwrap().to_owned())
                        .collect()
                })
                .unwrap_or_default()
        };
        let (_, seen) = run_as(&h, scope.clone(), None, "rep annual !draft", MatchMode::Fuzzy).await;
        assert_eq!(
            found(&seen),
            [
                "Annual%20-%20Report%202025.pdf",
                "annual%20r-e-p.txt",
                "report%20annual.txt"
            ],
            "the longest word in one piece, the other words loosely, the left-out word left out"
        );
        let calls = nc.calls();
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("search")).count(),
            1,
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("list")),
            "no folder is listed: {calls:?}"
        );

        let (_, seen) = run_as(&h, scope.clone(), None, "anrep", MatchMode::Fuzzy).await;
        assert!(
            found(&seen).is_empty(),
            "letters with gaps are not asked of the server"
        );
        assert!(!nc.calls().iter().any(|c| c.starts_with("list")));

        let (_, seen) = run_as(&h, scope, None, "!annual", MatchMode::Fuzzy).await;
        assert_eq!(found(&seen), ["Docs", "a-n-n-u-a-l%20report.txt"]);
        assert!(
            nc.calls().iter().any(|c| c.starts_with("list")),
            "with no word to ask for the folders are walked"
        );
    }

    #[tokio::test]
    async fn a_server_search_that_fills_its_limit_says_the_list_is_cut() {
        use lautta_core::provider::SEARCH_LIMIT;
        let h = home().await;
        let nc = cloud(&h, "nv-cloud", "Cloud");
        for i in 0..SEARCH_LIMIT - 1 {
            nc.add_file(&format!("Docs/note-{i}.txt"), b"x", 0);
        }
        let scope = SearchScope::Location("nv-cloud".into());
        let (_, seen) = run(&h, scope.clone(), None, "note").await;
        let below = seen.done[&0].as_ref().unwrap();
        assert_eq!(below.hits, u64::from(SEARCH_LIMIT - 1));
        assert!(!below.limited, "one under the limit is the whole list");
        nc.add_file("Docs/note-last.txt", b"x", 0);
        nc.add_file("Docs/note-more.txt", b"x", 0);
        let (_, seen) = run(&h, scope, None, "note").await;
        let full = seen.done[&0].as_ref().unwrap();
        assert_eq!(full.hits, u64::from(SEARCH_LIMIT));
        assert!(full.limited, "the server stopped at the limit");
    }

    #[tokio::test]
    async fn filters_apply_to_what_the_server_found_and_trouble_is_reported() {
        let h = home().await;
        let nc = cloud(&h, "nv-cloud", "Cloud");
        nc.add_file("Docs/budget.odt", b"x", 0);
        nc.add_file("Docs/budget.jpg", b"x", 0);
        let groups = h
            .core
            .search_groups(&SearchScope::Location("nv-cloud".into()), None);
        let req = SearchRequest {
            text: "budget".into(),
            types: std::iter::once("image".to_owned()).collect(),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(4);
        let core = Arc::clone(&h.core);
        let g2 = groups.clone();
        let task = tokio::spawn(async move {
            core.search_scope(&g2, &req, Arc::new(AtomicBool::new(false)), tx)
                .await;
        });
        let mut found = Vec::new();
        while let Some(event) = rx.recv().await {
            if let ScopeEvent::Hits { hits, .. } = event {
                found.extend(hits.iter().map(|x| x.uri.to_string()));
            }
        }
        task.await.unwrap();
        assert_eq!(found, vec!["lautta://nv-cloud/Docs/budget.jpg"]);

        nc.fail_next("search", "", Error::kind(ErrorKind::ConnectionLost));
        let (_, seen) = run(&h, SearchScope::Location("nv-cloud".into()), None, "budget").await;
        assert_eq!(seen.done[&0].as_ref().unwrap_err(), &ErrorKind::ConnectionLost);

        nc.fail_next("search", "", Error::kind(ErrorKind::Unsupported));
        nc.clear_calls();
        let (_, seen) = run(&h, SearchScope::Location("nv-cloud".into()), None, "budget").await;
        assert_eq!(
            seen.hits[&0].len(),
            2,
            "a server that refuses to search is walked"
        );
        assert!(nc.calls().iter().any(|c| c.starts_with("list")));

        nc.clear_calls();
        let groups = h
            .core
            .search_groups(&SearchScope::Location("nv-cloud".into()), None);
        let only_type = SearchRequest {
            types: std::iter::once("image".to_owned()).collect(),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(4);
        let core = Arc::clone(&h.core);
        let task = tokio::spawn(async move {
            core.search_scope(&groups, &only_type, Arc::new(AtomicBool::new(false)), tx)
                .await;
        });
        while rx.recv().await.is_some() {}
        task.await.unwrap();
        assert!(
            !nc.calls().iter().any(|c| c.starts_with("search")),
            "without a text there is nothing to ask for"
        );
    }

    #[tokio::test]
    async fn everywhere_adds_servers_and_one_failing_server_spoils_nothing_else() {
        let h = home().await;
        write(&h.root.join("Documents/budget.ods"), b"x");
        let good = nas(&h, "nv-nas", "NAS");
        good.add_file("shared/Plans/Budget 2027 draft.odt", b"x", 0);
        good.add_file("shared/other.txt", b"x", 0);
        let bad = nas(&h, "nv-office", "Office");
        bad.fail_next("list", "", Error::kind(ErrorKind::ConnectionLost));
        let (groups, seen) = run(&h, SearchScope::Everywhere, None, "budget").await;
        let names: Vec<(GroupKind, &str)> = groups.iter().map(|g| (g.kind, g.name.as_str())).collect();
        assert_eq!(
            names,
            vec![
                (GroupKind::Device, ""),
                (GroupKind::Server, "NAS"),
                (GroupKind::Server, "Office")
            ]
        );
        assert_eq!(
            seen.hits[&1],
            vec![(
                0,
                "lautta://nv-nas/shared/Plans/Budget%202027%20draft.odt".to_owned()
            )]
        );
        assert_eq!(seen.done[&1].as_ref().unwrap().hits, 1);
        assert_eq!(seen.done[&2].as_ref().unwrap_err(), &ErrorKind::ConnectionLost);
        assert_eq!(seen.done[&0].as_ref().unwrap().hits, 1);
        assert!(!seen.hits.contains_key(&2));
    }

    #[tokio::test]
    async fn a_failing_device_folder_leaves_the_rest_of_the_device_searched() {
        let h = home().await;
        write(&h.root.join("Documents/budget.ods"), b"x");
        let broken = MemoryProvider::new(Capabilities::with(&[]));
        broken.fail_next("list", "", Error::kind(ErrorKind::PermissionDenied));
        h.core.locations.register(
            Location::remote("user-broken", LocationKind::UserFolder, "Broken", None),
            Arc::new(broken),
        );
        let (groups, seen) = run(&h, SearchScope::Device, None, "budget").await;
        assert!(groups[0].roots.iter().any(|r| r.name == "Broken"), "{groups:?}");
        let done = seen.done[&0].as_ref().expect("one readable root is enough");
        assert_eq!((done.hits, done.errors), (1, 1));
    }

    #[tokio::test]
    async fn a_location_scope_searches_that_server_alone() {
        let h = home().await;
        write(&h.root.join("Documents/budget.ods"), b"x");
        nas(&h, "nv-nas", "NAS").add_file("shared/budget.txt", b"x", 0);
        nas(&h, "nv-office", "Office").add_file("budget.txt", b"x", 0);
        let (groups, seen) = run(&h, SearchScope::Location("nv-nas".into()), None, "budget").await;
        let kinds: Vec<(GroupKind, &str)> = groups.iter().map(|g| (g.kind, g.name.as_str())).collect();
        assert_eq!(kinds, vec![(GroupKind::Server, "NAS")]);
        assert_eq!(
            seen.hits[&0],
            vec![(0, "lautta://nv-nas/shared/budget.txt".to_owned())]
        );
        let ids: Vec<(String, GroupKind, &str)> = h
            .core
            .scope_locations()
            .into_iter()
            .map(|l| (l.id, l.kind, l.icon))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("nv-nas".to_owned(), GroupKind::Server, "server"),
                ("nv-office".to_owned(), GroupKind::Server, "server")
            ]
        );
    }

    #[tokio::test]
    async fn server_search_stops_sixteen_folders_down() {
        let h = home().await;
        let m = nas(&h, "nv-nas", "NAS");
        let deep: String = (1..=16).map(|i| format!("d{i}/")).collect::<Vec<_>>().concat();
        m.add_file(&format!("{deep}budget-16.txt"), b"x", 0);
        m.add_file(&format!("{deep}d17/budget-17.txt"), b"x", 0);
        let (_, seen) = run(&h, SearchScope::Everywhere, None, "budget").await;
        let found: Vec<&str> = seen.hits[&1].iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("/d16/budget-16.txt"), "{found:?}");
    }

    #[tokio::test]
    async fn folder_scope_is_one_group_named_after_the_folder() {
        let h = home().await;
        write(&h.root.join("Documents/Uni/Thesis/thesis.pdf"), b"x");
        write(&h.root.join("Downloads/thesis.pdf"), b"x");
        let folder = uri("lautta://user-documents/Uni");
        let (groups, seen) = run(&h, SearchScope::Folder, Some(&folder), "thesis").await;
        assert_eq!(groups.len(), 1);
        assert_eq!(
            (groups[0].kind, groups[0].name.as_str()),
            (GroupKind::Folder, "Uni")
        );
        assert_eq!(
            seen.hits[&0],
            vec![
                (0, "lautta://user-documents/Uni/Thesis".to_owned()),
                (0, "lautta://user-documents/Uni/Thesis/thesis.pdf".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn progress_counts_folders_in_steps_across_roots() {
        let h = home().await;
        let per_root = PROGRESS_EVERY_FOLDERS.to_usize() + 5;
        for top in ["Documents", "Downloads"] {
            for i in 0..per_root {
                std::fs::create_dir_all(h.root.join(top).join(format!("d{i}"))).unwrap();
            }
        }
        let (_, seen) = run(&h, SearchScope::Device, None, "nothing-matches").await;
        let steps = &seen.progress[&0];
        let total = seen.done[&0].as_ref().unwrap().folders;
        assert!(total >= 2 * (per_root as u64 + 1), "folders walked: {total}");
        assert!(
            steps.len() >= 2,
            "a step per {PROGRESS_EVERY_FOLDERS} folders in each root: {steps:?}"
        );
        assert!(
            steps.windows(2).all(|w| w[0] < w[1]),
            "counts only grow: {steps:?}"
        );
        assert!(*steps.last().unwrap() <= total);
        assert!(
            steps.iter().any(|s| *s > per_root as u64),
            "the second root counts on from the first: {steps:?}"
        );
    }

    async fn bare_home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let paths = AppPaths::new(&root);
        let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        Home {
            _dir: dir,
            root,
            core,
        }
    }

    fn searching_user_folder(h: &Home, id: &str) -> MemoryProvider {
        let m = MemoryProvider::new(Capabilities::with(&[lautta_core::entry::cap::SEARCH]));
        let loc = Location::remote(id, LocationKind::UserFolder, id, None);
        h.core.locations.register(loc, Arc::new(m.clone()));
        m
    }

    #[tokio::test]
    async fn a_device_folder_a_server_searched_counts_beside_one_that_failed() {
        let h = bare_home().await;
        searching_user_folder(&h, "user-cloud").add_file("Docs/budget.txt", b"x", 0);
        let office = searching_user_folder(&h, "user-office");
        office.add_file("budget.txt", b"x", 0);
        office.fail_next("search", "", Error::kind(ErrorKind::ConnectionLost));
        let (groups, seen) = run(&h, SearchScope::Device, None, "budget").await;
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].roots.len(), 2);
        let done = seen.done[&0].as_ref().expect("one folder answered");
        assert_eq!((done.hits, done.errors), (1, 1));
    }

    #[tokio::test]
    async fn two_device_folders_whose_servers_fill_their_limit_say_the_list_is_cut() {
        use lautta_core::provider::SEARCH_LIMIT;
        let h = bare_home().await;
        for id in ["user-cloud", "user-office"] {
            let m = searching_user_folder(&h, id);
            for i in 0..SEARCH_LIMIT {
                m.add_file(&format!("Docs/note-{i}.txt"), b"x", 0);
            }
        }
        let (_, seen) = run(&h, SearchScope::Device, None, "note").await;
        let done = seen.done[&0].as_ref().unwrap();
        assert_eq!(done.hits, 2 * u64::from(SEARCH_LIMIT));
        assert!(done.limited);
    }

    #[tokio::test]
    async fn a_walked_server_counts_each_folder_it_could_not_read() {
        let h = home().await;
        let m = nas(&h, "nv-nas", "NAS");
        m.add_file("shared/budget.txt", b"x", 0);
        m.add_file("locked/budget.txt", b"x", 0);
        m.fail_next("list", "locked", Error::kind(ErrorKind::PermissionDenied));
        let (_, seen) = run(&h, SearchScope::Location("nv-nas".into()), None, "budget").await;
        let done = seen.done[&0].as_ref().unwrap();
        assert_eq!((done.hits, done.errors), (1, 1));
    }

    #[tokio::test]
    async fn a_walk_stopped_halfway_says_it_was_canceled() {
        let h = home().await;
        let m = nas(&h, "nv-nas", "NAS");
        m.add_file("shared/budget.txt", b"x", 0);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        m.call_on_next("list", "shared", move || {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let groups = h
            .core
            .search_groups(&SearchScope::Location("nv-nas".into()), None);
        let req = SearchRequest {
            text: "budget".into(),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(4);
        let core = Arc::clone(&h.core);
        let task = tokio::spawn(async move { core.search_scope(&groups, &req, cancel, tx).await });
        let mut done = None;
        while let Some(event) = rx.recv().await {
            if let ScopeEvent::Done { result, .. } = event {
                done = Some(result.unwrap());
            }
        }
        task.await.unwrap();
        assert!(done.expect("the group finished").canceled);
    }

    #[tokio::test]
    async fn a_memory_card_in_the_scope_list_shows_a_drive_not_a_server() {
        let h = home().await;
        card(&h);
        let icons: Vec<(String, GroupKind, &str)> = h
            .core
            .scope_locations()
            .into_iter()
            .map(|l| (l.id, l.kind, l.icon))
            .collect();
        assert_eq!(
            icons,
            vec![("vol-sd".to_owned(), GroupKind::Volume, "image://theme/icon-m-usb")]
        );
    }

    #[tokio::test]
    async fn a_pattern_in_the_text_matches_as_a_pattern() {
        let h = home().await;
        write(&h.root.join("Documents/a.pdf"), b"x");
        write(&h.root.join("Documents/a.pdf.txt"), b"x");
        let (_, seen) = run(&h, SearchScope::Device, None, "*.pdf").await;
        let found: Vec<&str> = seen.hits[&0].iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(found, vec!["lautta://user-documents/a.pdf"]);
    }
}
