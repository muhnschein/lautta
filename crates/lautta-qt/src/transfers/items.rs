// SPDX-License-Identifier: LGPL-2.1-or-later

use super::events;
use crate::json::to_json;
use crate::runtime::core;
use lautta_core::app_transfers::{
    direction_of, shown_kind, split_error, state_name, wait_reason_name, ProgressBook,
};
use lautta_core::bridge::Level;
use lautta_core::ops::OperationKind;
use lautta_core::transfer::model::kind_name;
use lautta_core::transfer::{ItemState, TransferEvent, TransferItem, TransferState};
use lautta_core::vpath::display_name;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::collections::HashMap;

const ROLES: [&str; 12] = [
    "seq",
    "name",
    "src",
    "dst",
    "kind",
    "size",
    "committed",
    "state",
    "errorKind",
    "errorMessage",
    "progress",
    "retryable",
];
const FIRST_ROLE: i32 = 257;

#[derive(Debug, Clone, PartialEq, Default)]
struct ItemData {
    seq: i64,
    name: String,
    src: String,
    dst: String,
    kind: &'static str,
    size: i64,
    committed: i64,
    state: &'static str,
    error_kind: String,
    error_message: String,
    retryable: bool,
}

impl ItemData {
    fn of(i: &TransferItem, delete: bool) -> ItemData {
        let (error_kind, error_message) = i.error.as_deref().map(split_error).unwrap_or_default();
        let named = if delete { &i.plan.src } else { &i.plan.dst };
        ItemData {
            seq: i64::from(i.seq),
            name: named.name().map(display_name).unwrap_or_default(),
            src: i.plan.src.to_string(),
            dst: i.plan.dst.to_string(),
            kind: kind_name(i.plan.kind),
            size: i64::try_from(i.size()).unwrap_or(i64::MAX),
            committed: i64::try_from(i.committed).unwrap_or(i64::MAX),
            state: i.state.name(),
            error_kind,
            error_message,
            retryable: i.state == ItemState::Failed && i.plan.failure.is_none(),
        }
    }

    fn progress(&self) -> f64 {
        match self.state {
            "done" | "skipped" => 1.0,
            _ if self.size > 0 => (self.committed as f64 / self.size as f64).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }

    fn value(&self, role: &str) -> QVariant {
        let s = |v: &str| QVariant::from(QString::from(v));
        match role {
            "seq" => QVariant::from(self.seq),
            "name" => s(&self.name),
            "src" => s(&self.src),
            "dst" => s(&self.dst),
            "kind" => s(self.kind),
            "size" => QVariant::from(self.size),
            "committed" => QVariant::from(self.committed),
            "state" => s(self.state),
            "errorKind" => s(&self.error_kind),
            "errorMessage" => s(&self.error_message),
            "progress" => QVariant::from(self.progress()),
            "retryable" => QVariant::from(self.retryable),
            _ => QVariant::default(),
        }
    }
}

#[derive(QObject, Default)]
pub struct TransferItemsModel {
    base: qt_base_class!(trait QAbstractListModel),
    transferId: qt_property!(i32; NOTIFY transferIdChanged WRITE set_transfer_id),
    transferIdChanged: qt_signal!(),
    count: qt_property!(i32; NOTIFY countChanged),
    countChanged: qt_signal!(),
    summaryJson: qt_property!(QString; NOTIFY summaryChanged),
    summaryChanged: qt_signal!(),
    refresh: qt_method!(fn(&mut self)),

    rows: Vec<ItemData>,
    rev: u64,
    book: ProgressBook,
}

impl QAbstractListModel for TransferItemsModel {
    fn row_count(&self) -> i32 {
        self.rows.len() as i32
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let row = usize::try_from(index.row()).ok().and_then(|i| self.rows.get(i));
        let name = usize::try_from(role - FIRST_ROLE).ok().and_then(|i| ROLES.get(i));
        match (row, name) {
            (Some(r), Some(n)) => r.value(n),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        ROLES
            .iter()
            .enumerate()
            .map(|(i, n)| (FIRST_ROLE + i as i32, QByteArray::from(*n)))
            .collect()
    }
}

impl TransferItemsModel {
    fn set_transfer_id(&mut self, id: i32) {
        if self.transferId == id {
            return;
        }
        let first = self.transferId == 0;
        self.transferId = id;
        self.transferIdChanged();
        if first {
            events::ensure_forwarder();
            let me = QPointer::from(&*self);
            events::listen(move |ev| match me.as_pinned() {
                Some(p) => {
                    p.borrow_mut().on_event(ev);
                    true
                }
                None => false,
            });
        }
        self.book = ProgressBook::default();
        self.rev = 0;
        self.refresh();
    }

    fn on_event(&mut self, ev: &TransferEvent) {
        match ev {
            TransferEvent::Progress {
                id,
                bytes_done,
                rate,
                eta_secs,
            } if *id == i64::from(self.transferId) => {
                self.book.update(*id, *bytes_done, *rate, *eta_secs);
                self.publish_summary();
            }
            TransferEvent::Changed(id) | TransferEvent::Added(id) | TransferEvent::Finished(id)
                if *id == i64::from(self.transferId) || events::is_reload(ev) =>
            {
                self.refresh();
            }
            TransferEvent::NeedsAnswer { id, .. } if *id == i64::from(self.transferId) => self.refresh(),
            _ => {}
        }
    }

    fn refresh(&mut self) {
        let Some(core) = core() else { return };
        let id = i64::from(self.transferId);
        let delete = core
            .engine
            .get(id)
            .is_some_and(|s| s.kind == OperationKind::Delete);
        let changes = core.engine.items_since(id, self.rev);
        let (rev, all, new) = match changes {
            Ok(c) => (
                c.rev,
                c.all,
                c.items.iter().map(|i| ItemData::of(i, delete)).collect(),
            ),
            Err(_) => (0, true, Vec::new()),
        };
        self.rev = rev;
        match (all, patch(&mut self.rows, &new, all)) {
            (_, Some(runs)) => self.rows_changed(&runs),
            (true, None) => self.reset(new),
            (false, None) => {
                self.rev = 0;
                if let Ok(c) = core.engine.items_since(id, 0) {
                    self.rev = c.rev;
                    self.reset(c.items.iter().map(|i| ItemData::of(i, delete)).collect());
                }
            }
        }
        self.publish_summary();
    }

    fn rows_changed(&mut self, runs: &[(usize, usize)]) {
        for (first, last) in runs {
            let (a, b) = (self.row_index(*first as i32), self.row_index(*last as i32));
            self.data_changed(a, b);
        }
    }

    fn reset(&mut self, new: Vec<ItemData>) {
        self.begin_reset_model();
        self.rows = new;
        self.end_reset_model();
        self.count = self.rows.len() as i32;
        self.countChanged();
    }

    fn publish_summary(&mut self) {
        let text = core()
            .and_then(|c| summary_json(&c, i64::from(self.transferId), &self.book))
            .unwrap_or_default();
        if self.summaryJson.to_string() != text {
            self.summaryJson = QString::from(text.as_str());
            self.summaryChanged();
        }
    }
}

fn patch(rows: &mut [ItemData], new: &[ItemData], all: bool) -> Option<Vec<(usize, usize)>> {
    if all && new.len() != rows.len() {
        return None;
    }
    let mut at = Vec::with_capacity(new.len());
    for row in new {
        let i = usize::try_from(row.seq).ok().filter(|i| *i < rows.len())?;
        at.push(i);
    }
    let mut touched: Vec<usize> = Vec::new();
    for (i, row) in at.into_iter().zip(new) {
        if rows[i] != *row {
            rows[i] = row.clone();
            touched.push(i);
        }
    }
    touched.sort_unstable();
    touched.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for i in touched {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == i => *last = i,
            _ => runs.push((i, i)),
        }
    }
    Some(runs)
}

pub(super) fn summary_json(core: &lautta_core::app::Core, id: i64, book: &ProgressBook) -> Option<String> {
    let s = core.engine.get(id)?;
    let first = core.engine.first_item(id);
    let (done, rate, eta) = book.of(&s);
    let source_dir = first.as_ref().and_then(|i| i.src.parent());
    let direction = first.as_ref().map_or("local", |i| {
        direction_of(&core.locations, s.kind, &i.src, &i.dst).name()
    });
    let loc_name = |u: &lautta_core::Uri| core.locations.name(&u.location).unwrap_or_default();
    let (refused_level, refused_name) = if s.state == TransferState::Failed {
        refused(core, id)
    } else {
        ("", String::new())
    };
    Some(to_json(&serde_json::json!({
        "id": s.id,
        "kind": shown_kind(&s),
        "title": s.title,
        "state": state_name(s.state),
        "waitReason": wait_reason_name(s.state),
        "bytesDone": done,
        "bytesTotal": s.bytes_total,
        "rate": rate,
        "eta": eta.map_or(-1, |e| i64::try_from(e).unwrap_or(i64::MAX)),
        "itemsDone": s.items_done,
        "itemsTotal": s.items_total,
        "itemsFailed": s.items_failed,
        "itemsSkipped": s.items_skipped,
        "createdMs": s.created_ms,
        "finishedMs": s.finished_ms,
        "direction": direction,
        "destination": core.locations.display_address(&s.dest),
        "destName": core.display_title(&s.dest),
        "sourceAddress": source_dir.as_ref().map(|u| core.locations.display_address(u)),
        "sourceName": source_dir.as_ref().map(loc_name),
        "verifyChecksums": s.options.verify_checksums,
        "preserveMtime": s.options.preserve_mtime,
        "refusedLevel": refused_level,
        "refusedName": refused_name,
    })))
}

fn refused(core: &lautta_core::app::Core, id: i64) -> (&'static str, String) {
    let Some(item) = core.engine.first_refused(id) else {
        return ("", String::new());
    };
    let bridge = core.bridge.as_ref();
    let found = [&item.dst, &item.src].into_iter().find_map(|u| {
        let level = bridge?.access(&u.location)?;
        let name = core.location(&u.location).map(|l| l.name).unwrap_or_default();
        (level != Level::Full).then(|| (level.as_str(), name))
    });
    found.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lautta_core::entry::Kind;
    use lautta_core::ops::PlanItem;
    use lautta_core::{Uri, VPath};

    fn item(state: ItemState, error: Option<&str>, size: u64, committed: u64) -> TransferItem {
        let uri = |p: &str| Uri::new("a", VPath::parse(p.as_bytes()).unwrap());
        TransferItem {
            seq: 3,
            plan: PlanItem {
                src: uri("x/in.txt"),
                dst: uri("y/out.txt"),
                kind: Kind::File,
                size: Some(size),
                mtime_ms: None,
                mode: None,
                link_target: None,
                conflict: None,
                proposed_name: None,
                resolution: None,
                keep_source: false,
                failure: None,
            },
            state,
            committed,
            temp_name: None,
            attempts: 0,
            error: error.map(str::to_owned),
            placed: false,
        }
    }

    #[test]
    fn item_rows_carry_names_errors_and_progress() {
        let d = ItemData::of(&item(ItemState::Failed, Some("NoSpace: full"), 100, 25), false);
        assert_eq!(
            (d.seq, d.name.as_str(), d.kind, d.state),
            (3, "out.txt", "file", "failed")
        );
        assert_eq!(
            (d.error_kind.as_str(), d.error_message.as_str()),
            ("NoSpace", "full")
        );
        assert_eq!(d.progress(), 0.25);
        let del = ItemData::of(&item(ItemState::Done, None, 100, 100), true);
        assert_eq!(del.name, "in.txt", "deletes name the source");
        assert_eq!(del.progress(), 1.0);
        assert_eq!(del.error_kind, "");
        assert_eq!(
            ItemData::of(&item(ItemState::Pending, None, 0, 0), false).progress(),
            0.0
        );
    }

    #[test]
    fn only_items_that_failed_while_running_can_be_retried() {
        let mut planned = item(ItemState::Failed, Some("LinkLoop: loop"), 0, 0);
        planned.plan.failure = Some("LinkLoop: loop".into());
        let cases = [
            (item(ItemState::Failed, Some("Io: x"), 1, 0), true),
            (planned, false),
            (item(ItemState::Done, None, 1, 1), false),
            (item(ItemState::Pending, None, 1, 0), false),
        ];
        for (i, want) in cases {
            let d = ItemData::of(&i, false);
            assert_eq!(d.retryable, want, "{}", d.state);
            assert_eq!(d.value("retryable").to_bool(), want);
        }
    }

    fn rows(n: i64) -> Vec<ItemData> {
        (0..n)
            .map(|seq| ItemData {
                seq,
                state: "pending",
                ..ItemData::default()
            })
            .collect()
    }

    fn done(seq: i64) -> ItemData {
        ItemData {
            seq,
            state: "done",
            ..ItemData::default()
        }
    }

    #[test]
    fn a_patch_touches_only_the_rows_that_changed_and_joins_neighbours() {
        let mut shown = rows(10);
        let new = [done(7), done(2), done(3), done(4), rows(10)[9].clone()];
        assert_eq!(patch(&mut shown, &new, false), Some(vec![(2, 4), (7, 7)]));
        let states: Vec<&str> = shown.iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            [
                "pending", "pending", "done", "done", "done", "pending", "pending", "done", "pending",
                "pending"
            ]
        );
        assert_eq!(
            patch(&mut shown, &[done(7)], false),
            Some(vec![]),
            "unchanged rows are not signalled"
        );
    }

    #[test]
    fn a_patch_gives_up_on_rows_it_does_not_have() {
        let mut shown = rows(3);
        assert_eq!(patch(&mut shown, &[done(3)], false), None);
        assert_eq!(patch(&mut shown, &[done(-1)], false), None);
        assert_eq!(
            patch(&mut shown, &rows(4), true),
            None,
            "a full list of another length resets"
        );
        let mut full = rows(3);
        full[1] = done(1);
        assert_eq!(patch(&mut shown, &full, true), Some(vec![(1, 1)]));
    }

    #[test]
    fn every_role_has_a_value() {
        let d = ItemData::default();
        for r in ROLES {
            assert!(d.value(r).is_valid(), "{r}");
        }
        assert_eq!(ROLES.len(), 12);
    }

    #[test]
    fn summary_describes_a_finished_copy() {
        use lautta_core::app::{Core, Started};
        use lautta_core::locations::LocationRegistry;
        use lautta_core::paths::AppPaths;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in ["Documents", "Downloads"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("Documents/a.txt"), b"hello").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let paths = AppPaths::new(root);
        let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
        let text = rt.block_on(async {
            let core = Core::open_with(paths, registry).await.unwrap();
            let started = core
                .copy_or_move(
                    OperationKind::Copy,
                    vec![Uri::parse("lautta://user-documents/a.txt").unwrap()],
                    Uri::parse("lautta://user-downloads/").unwrap(),
                )
                .await
                .unwrap();
            let Started::Transfer(id) = started else {
                panic!("starts at once")
            };
            core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
            summary_json(&core, id, &ProgressBook::default())
        });
        let v: serde_json::Value = serde_json::from_str(&text.unwrap()).unwrap();
        assert_eq!(v["kind"], "copy");
        assert_eq!(v["title"], "a.txt");
        assert_eq!(v["state"], "completed");
        assert_eq!(v["direction"], "local");
        assert_eq!(v["bytesDone"], 5);
        assert_eq!(v["itemsDone"], 1);
        assert_eq!(v["eta"], -1);
        assert_eq!(v["destination"], "Downloads");
        assert_eq!(v["sourceAddress"], "Documents");
        assert_eq!(v["verifyChecksums"], false);
    }
    #[test]
    fn summary_names_the_archive_a_finished_extract_read_from() {
        use lautta_core::app::{Core, Started};
        use lautta_core::compress::{ArchiveKind, CompressOptions};
        use lautta_core::locations::LocationRegistry;
        use lautta_core::paths::AppPaths;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in ["Documents/src", "Downloads"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("Documents/src/a.txt"), b"hello").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let paths = AppPaths::new(root);
        let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
        let text = rt.block_on(async {
            let core = Core::open_with(paths, registry).await.unwrap();
            let zip = core
                .compress_to(
                    &[Uri::parse("lautta://user-documents/src").unwrap()],
                    &Uri::parse("lautta://user-downloads/").unwrap(),
                    "packed",
                    CompressOptions::new(ArchiveKind::Zip),
                )
                .await
                .unwrap();
            let mut changed = core.locations.subscribe();
            let Started::Transfer(id) = core.extract(&zip, None).await.unwrap() else {
                panic!("starts at once")
            };
            let s = core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
            assert_eq!(s.state, TransferState::Completed);
            let archive = core.engine.first_item(id).unwrap().src.location;
            let closed = async {
                while core.location(&archive).is_some() {
                    changed.changed().await.unwrap();
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(10), closed)
                .await
                .expect("the archive closes once its extract finished");
            summary_json(&core, id, &ProgressBook::default())
        });
        let v: serde_json::Value = serde_json::from_str(&text.unwrap()).unwrap();
        assert_eq!(v["sourceName"], "packed.zip");
        assert!(
            !v["sourceAddress"].as_str().unwrap().starts_with("lautta://arc-"),
            "{}",
            v["sourceAddress"]
        );
    }
}
