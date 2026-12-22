// SPDX-License-Identifier: LGPL-2.1-or-later
use super::*;
use crate::ops::{PlanItem, PlanTotals};
use std::sync::Arc;

fn uri(s: &str) -> Uri {
    Uri::parse(s).unwrap()
}

fn item(src: &str, dst: &str, kind: Kind, proposed: Option<&str>) -> PlanItem {
    PlanItem {
        src: uri(src),
        dst: uri(dst),
        kind,
        size: Some(1),
        mtime_ms: None,
        mode: None,
        link_target: None,
        conflict: None,
        proposed_name: proposed.map(|p| p.as_bytes().to_vec()),
        resolution: None,
        keep_source: false,
        failure: None,
    }
}

fn plan(items: Vec<PlanItem>) -> Plan {
    Plan {
        kind: OperationKind::Copy,
        destination: uri("lautta://b/"),
        totals: PlanTotals {
            renamed: items.iter().filter(|i| i.proposed_name.is_some()).count() as u64,
            ..PlanTotals::default()
        },
        items,
        needs_summary: false,
        hold: Default::default(),
    }
}

#[test]
fn pending_plans_are_kept_by_id() {
    let pending = PendingPlans::new();
    assert!(pending.is_empty());
    let a = pending.insert(plan(vec![]));
    let b = pending.insert(plan(vec![item("lautta://a/x", "lautta://b/x", Kind::File, None)]));
    assert_eq!((a, b), (1, 2));
    assert!(!pending.is_empty());
    assert_eq!(pending.len(), 2);
    assert_eq!(pending.with(b, |p| p.items.len()), Some(1));
    let lent = pending.lend(b).unwrap();
    assert!(pending.with(b, |_| ()).is_none(), "lent plans are out");
    assert!(pending.lend(b).is_none(), "a plan is lent once");
    assert!(pending.take(b).is_none(), "a lent plan cannot be started");
    assert_eq!(pending.len(), 2, "a lent plan is still known");
    pending.put_back(b, lent);
    assert_eq!(pending.with(b, |p| p.items.len()), Some(1));
    assert_eq!(pending.take(b).map(|p| p.items.len()), Some(1));
    assert!(pending.take(b).is_none(), "taken plans are gone");
    assert!(pending.discard(a));
    assert!(!pending.discard(a), "discarding twice finds nothing");
    assert!(pending.take(99).is_none());
    assert!(pending.lend(99).is_none());
    assert!(pending.is_empty());
}

#[test]
fn a_plan_discarded_while_lent_is_dropped_when_it_comes_back() {
    let pending = PendingPlans::new();
    let id = pending.insert(plan(vec![]));
    let lent = pending.lend(id).unwrap();
    assert!(pending.discard(id));
    pending.put_back(id, lent);
    assert!(pending.is_empty());
    assert!(pending.take(id).is_none());
}

#[tokio::test]
async fn starting_a_lent_plan_waits_for_it() {
    let pending = Arc::new(PendingPlans::new());
    let id = pending.insert(plan(vec![item("lautta://a/x", "lautta://b/x", Kind::File, None)]));
    let lent = pending.lend(id).unwrap();
    let waiter = tokio::spawn({
        let pending = pending.clone();
        async move { pending.take_when_returned(id).await }
    });
    tokio::task::yield_now().await;
    assert!(!waiter.is_finished(), "waits while the plan is out");
    pending.put_back(id, lent);
    let started = waiter.await.unwrap();
    assert_eq!(started.map(|p| p.items.len()), Some(1));
    assert!(pending.is_empty(), "the started plan is taken out");
}

#[tokio::test]
async fn starting_waits_end_when_the_plan_is_discarded_or_missing() {
    let pending = Arc::new(PendingPlans::new());
    assert!(pending.take_when_returned(7).await.is_none());
    let id = pending.insert(plan(vec![]));
    assert!(
        pending.take_when_returned(id).await.is_some(),
        "a ready plan starts at once"
    );
    let id = pending.insert(plan(vec![]));
    let _lent = pending.lend(id).unwrap();
    let waiter = tokio::spawn({
        let pending = pending.clone();
        async move { pending.take_when_returned(id).await }
    });
    tokio::task::yield_now().await;
    assert!(pending.discard(id));
    assert!(waiter.await.unwrap().is_none());
}

#[test]
fn start_options_merge_from_json() {
    let base = StartOptions {
        verify_checksums: false,
        preserve_mtime: true,
        preserve_mode: false,
        suggested_names: true,
    };
    let merged =
        base.merged_with_json(r#"{"verifyChecksums":true,"preserveMtime":false,"suggestedNames":false}"#);
    assert!(merged.verify_checksums && !merged.preserve_mtime && !merged.suggested_names);
    assert!(!merged.preserve_mode, "missing keys keep the old value");
    assert_eq!(base.merged_with_json("nonsense"), base);
    assert_eq!(base.merged_with_json("[1]"), base);
    let s = Settings {
        verify_checksums: true,
        ..Settings::default()
    };
    assert!(StartOptions::from_settings(&s).verify_checksums);
}

#[test]
fn reverting_names_moves_the_whole_subtree() {
    let mut p = plan(vec![
        item("lautta://a/aux", "lautta://b/aux_", Kind::Dir, Some("aux_")),
        item("lautta://a/aux/f.txt", "lautta://b/aux_/f.txt", Kind::File, None),
        item("lautta://a/ok.txt", "lautta://b/ok.txt", Kind::File, None),
        item(
            "lautta://a/n: x.md",
            "lautta://b/n- x.md",
            Kind::File,
            Some("n- x.md"),
        ),
    ]);
    revert_suggested_names(&mut p);
    let dsts: Vec<String> = p.items.iter().map(|i| i.dst.to_string()).collect();
    assert_eq!(
        dsts,
        [
            "lautta://b/aux",
            "lautta://b/aux/f.txt",
            "lautta://b/ok.txt",
            "lautta://b/n:%20x.md"
        ]
    );
    assert!(p.items.iter().all(|i| i.proposed_name.is_none()));
    assert_eq!(p.totals.renamed, 0);
}

#[test]
fn rebase_moves_only_what_lies_under_the_old_folder_in_its_place() {
    let old = uri("lautta://b/x");
    let new = uri("lautta://b/y");
    assert_eq!(rebase(&uri("lautta://b/x/f"), &old, &new), uri("lautta://b/y/f"));
    assert_eq!(rebase(&uri("lautta://a/x/f"), &old, &new), uri("lautta://a/x/f"));
    assert_eq!(rebase(&uri("lautta://b/z/f"), &old, &new), uri("lautta://b/z/f"));
}

#[test]
fn days_left_rounds_up_and_stops_at_zero() {
    let day = SECS_PER_DAY;
    assert_eq!(days_left(0, 0, 30), 30);
    assert_eq!(days_left(0, day, 30), 29);
    assert_eq!(days_left(0, day + 1, 30), 29, "a started day still counts");
    assert_eq!(days_left(0, 30 * day, 30), 0);
    assert_eq!(days_left(0, 99 * day, 30), 0);
}

#[test]
fn archive_names() {
    assert_eq!(archive_file_name("Thesis", ArchiveKind::Zip), "Thesis.zip");
    assert_eq!(archive_file_name("Thesis.ZIP", ArchiveKind::Zip), "Thesis.ZIP");
    assert_eq!(archive_file_name("a", ArchiveKind::TarGz), "a.tar.gz");
    assert_eq!(archive_folder_name("dataset.tar.gz"), "dataset");
    assert_eq!(archive_folder_name("photos.zip"), "photos");
    assert_eq!(archive_folder_name("noext"), "noext");
    assert_eq!(archive_folder_name(".zip"), ".zip");
    assert_eq!(ArchiveKind::parse("zip"), Some(ArchiveKind::Zip));
    assert_eq!(ArchiveKind::parse("7z"), Some(ArchiveKind::SevenZ));
    assert_eq!(ArchiveKind::parse("tar.xz"), Some(ArchiveKind::TarXz));
    assert_eq!(ArchiveKind::parse("tar.gz"), Some(ArchiveKind::TarGz));
    assert_eq!(ArchiveKind::parse("rar"), None);
    assert_eq!(archive_file_name("a", ArchiveKind::TarXz), "a.tar.xz");
    assert_eq!(archive_folder_name("logs.tar.xz"), "logs");
    assert_eq!(archive_folder_name("photos.7z"), "photos");
}

#[test]
fn conflict_choice_names() {
    for c in [
        ConflictChoice::Replace,
        ConflictChoice::Skip,
        ConflictChoice::KeepBoth,
        ConflictChoice::Merge,
        ConflictChoice::ReplaceIfNewer,
        ConflictChoice::Resume,
    ] {
        assert_eq!(parse_choice(&format!("{c:?}")), Some(c));
    }
    assert_eq!(parse_choice("keepboth"), None);
}

#[test]
fn names_of_kinds() {
    assert_eq!(kind_name(OperationKind::Copy), "copy");
    assert_eq!(kind_name(OperationKind::Move), "move");
}

#[test]
fn entries_left_out_of_an_archive_become_failed_items_named_where_they_would_have_gone() {
    let root = Uri::parse("lautta://archive-1/").unwrap();
    let dest = Uri::parse("lautta://user-downloads/bs").unwrap();
    let names: Vec<Vec<u8>> = vec![
        b"..\\..\\up.txt".to_vec(),
        b"d/../../x".to_vec(),
        b"/abs/y".to_vec(),
        b"n\0ul".to_vec(),
        b"..".to_vec(),
    ];
    let items = left_out_items(&root, &dest, &names);
    let shown: Vec<(String, String)> = items
        .iter()
        .map(|i| (i.src.path.display(), i.dst.to_string()))
        .collect();
    let at = |p: &str| dest.join(p.as_bytes()).unwrap().to_string();
    let joined = dest.join(b"d").unwrap().join(b"x").unwrap().to_string();
    let abs = dest.join(b"abs").unwrap().join(b"y").unwrap().to_string();
    assert_eq!(
        shown,
        [
            ("..\\..\\up.txt".to_owned(), at("..\\..\\up.txt")),
            ("d/x".to_owned(), joined),
            ("abs/y".to_owned(), abs),
            ("n_ul".to_owned(), at("n_ul")),
            ("".to_owned(), dest.to_string()),
        ]
    );
    assert!(items
        .iter()
        .all(|i| i.kind == Kind::File && i.failure.as_deref() == Some("InvalidName")));
}

#[test]
fn a_local_archive_is_staged_under_a_short_name_of_its_own_beside_it() {
    let long = format!("{}.zip", "ü".repeat(120));
    let path = Path::new("/x").join(&long);
    let part = local::staging_sibling(&path);
    assert_ne!(
        part,
        local::staging_sibling(&path),
        "every attempt gets a fresh name"
    );
    assert_eq!(part.parent(), Some(Path::new("/x")));
    let name = part.file_name().unwrap().as_bytes();
    assert!(name.starts_with(b"."), "{part:?}");
    assert!(name.len() < 64, "{part:?}");
    assert_eq!(being_written(&path, &part), [long.as_bytes(), name]);
}

#[test]
fn an_archive_for_a_server_is_staged_under_a_fresh_bounded_name_servers_were_tested_with() {
    let long = format!("{}.zip", "x".repeat(251));
    let (a, b) = (
        server_part_name(long.as_bytes()),
        server_part_name(long.as_bytes()),
    );
    assert_ne!(a, b, "every compress gets a part file of its own");
    assert!(a.len() <= 255, "{}", a.len());
    let shape = |n: &[u8]| {
        let n = String::from_utf8(n.to_vec()).unwrap();
        let token = n
            .strip_prefix(&format!(".{}.lautta-", &long[..200]))?
            .strip_suffix(".partial")?
            .to_owned();
        Some(token.len() == 8 && token.bytes().all(|c| c.is_ascii_hexdigit()))
    };
    assert_eq!(shape(&a), Some(true), "{}", String::from_utf8_lossy(&a));
    assert!(String::from_utf8(server_part_name(b"a.zip"))
        .unwrap()
        .starts_with(".a.zip.lautta-"));
}
