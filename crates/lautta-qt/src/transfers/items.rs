// SPDX-License-Identifier: LGPL-2.1-or-later

use super::events;
use crate::json::to_json;
use crate::runtime::core;
use lautta_core::app_transfers::{shown_kind, shown_state, split_error, wait_reason_name, ProgressBook};
use lautta_core::bridge::Level;
use lautta_core::num::Num as _;
use lautta_core::ops::OperationKind;
use lautta_core::transfer::model::kind_name;
use lautta_core::transfer::{ItemState, TransferEvent, TransferItem, TransferState};
use lautta_core::vpath::display_name;
use lautta_core::Uri;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::collections::HashMap;

const ROLES: [&str; 14] = [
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
    "errorPlace",
    "unreadable",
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
    error_place: String,
    unreadable: String,
    retryable: bool,
}

fn name_of(uri: Option<&Uri>) -> String {
    uri.and_then(Uri::name).map(display_name).unwrap_or_default()
}

impl ItemData {
    fn of(i: &TransferItem, delete: bool) -> Self {
        let (error_kind, error_message) = i.error.as_deref().map(split_error).unwrap_or_default();
        let named = if delete { &i.plan.src } else { &i.plan.dst };
        Self {
            seq: i64::from(i.seq),
            name: name_of(Some(named)),
            src: i.plan.src.to_string(),
            dst: i.plan.dst.to_string(),
            kind: kind_name(i.plan.kind),
            size: i64::try_from(i.size()).unwrap_or(i64::MAX),
            committed: i64::try_from(i.committed).unwrap_or(i64::MAX),
            state: i.state.name(),
            error_kind,
            error_message,
            error_place: String::new(),
            unreadable: name_of(i.unreadable.as_ref()),
            retryable: i.state == ItemState::Failed && i.plan.failure.is_none(),
        }
    }

    fn progress(&self) -> f64 {
        match self.state {
            "done" | "skipped" => 1.0,
            _ if self.size > 0 => (self.committed.to_f64() / self.size.to_f64()).clamp(0.0, 1.0),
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
            "errorPlace" => s(&self.error_place),
            "unreadable" => s(&self.unreadable),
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
        self.rows.len().to_i32()
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let row = usize::try_from(index.row()).ok().and_then(|i| self.rows.get(i));
        let name = usize::try_from(role.saturating_sub(FIRST_ROLE))
            .ok()
            .and_then(|i| ROLES.get(i));
        match (row, name) {
            (Some(r), Some(n)) => r.value(n),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        ROLES
            .iter()
            .enumerate()
            .map(|(i, n)| (FIRST_ROLE.saturating_add(i.to_i32()), QByteArray::from(*n)))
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
                self.refresh();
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
        let task = core.engine.get(id);
        let row = |i: &TransferItem| {
            let delete = task.as_ref().is_some_and(|s| s.kind == OperationKind::Delete);
            let mut row = ItemData::of(i, delete);
            if let Some(s) = task.as_ref().filter(|_| i.error.is_some()) {
                row.error_place = core.error_place(i, &s.dest);
            }
            row
        };
        let changes = core.engine.items_since(id, self.rev);
        let (rev, all, new) = match changes {
            Ok(c) => (c.rev, c.all, c.items.iter().map(row).collect()),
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
                    self.reset(c.items.iter().map(row).collect());
                }
            }
        }
        self.publish_summary();
    }

    fn rows_changed(&mut self, runs: &[(usize, usize)]) {
        for (first, last) in runs {
            let (a, b) = (
                self.row_index((*first).to_i32()),
                self.row_index((*last).to_i32()),
            );
            self.data_changed(a, b);
        }
    }

    fn reset(&mut self, new: Vec<ItemData>) {
        self.begin_reset_model();
        self.rows = new;
        self.end_reset_model();
        self.count = self.rows.len().to_i32();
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
        if let Some(shown) = rows.get_mut(i).filter(|shown| *shown != row) {
            shown.clone_from(row);
            touched.push(i);
        }
    }
    touched.sort_unstable();
    touched.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for i in touched {
        match runs.last_mut() {
            Some((_, last)) if (*last).saturating_add(1) == i => *last = i,
            _ => runs.push((i, i)),
        }
    }
    Some(runs)
}

pub(super) fn summary_json(core: &lautta_core::app::Core, id: i64, book: &ProgressBook) -> Option<String> {
    let s = core.task(id)?;
    let first = core.engine.first_item(id);
    let (done, rate, eta) = book.of(&s);
    let source_dir = first.as_ref().and_then(|i| i.src.parent());
    let loc_name = |u: &Uri| core.locations.name(&u.location).unwrap_or_default();
    let (refused_level, refused_name) = if s.state == TransferState::Failed {
        refused(core, id)
    } else {
        ("", String::new())
    };
    Some(to_json(&serde_json::json!({
        "id": s.id,
        "kind": shown_kind(&s),
        "title": s.title,
        "state": shown_state(&s),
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
        "direction": core.task_direction(&s).name(),
        "destination": core.locations.display_address(&s.dest),
        "destName": core.display_title(&s.dest),
        "sourceAddress": source_dir.as_ref().map(|u| core.locations.display_address(u)),
        "sourceName": source_dir.as_ref().map(loc_name),
        "checkedBy": core.engine.weakest_check(id).map_or("", |c| c.name()),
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
#[allow(clippy::arithmetic_side_effects, clippy::float_cmp)]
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
            unreadable: None,
            check: None,
        }
    }

    #[test]
    fn item_rows_carry_names_errors_and_progress() {
        own_process!();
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
        assert_eq!(d.unreadable, "", "no file to blame");
        let mut blamed = item(ItemState::Failed, Some("PermissionDenied: x"), 100, 0);
        blamed.unreadable = Some(Uri::parse("lautta://a/x/b%20c.txt").unwrap());
        let model = ItemData::of(&blamed, false);
        assert_eq!(model.value("unreadable").to_qstring().to_string(), "b c.txt");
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
    fn a_skipped_item_is_complete() {
        own_process!();
        let d = ItemData::of(&item(ItemState::Skipped, None, 100, 0), false);
        assert_eq!(d.progress(), 1.0);
    }

    fn summary(id: i64) -> lautta_core::transfer::TransferSummary {
        lautta_core::transfer::TransferSummary {
            id,
            kind: OperationKind::Copy,
            title: String::new(),
            state: TransferState::Running,
            dest: lautta_core::Uri::root(String::from("a")),
            position: 0,
            created_ms: 0,
            finished_ms: None,
            bytes_total: 1000,
            bytes_done: 0,
            items_total: 1,
            items_done: 0,
            items_failed: 0,
            items_skipped: 0,
            error: None,
            options: lautta_core::transfer::TransferOptions::default(),
        }
    }

    #[test]
    fn progress_of_other_transfers_is_ignored() {
        own_process!();
        let mut model = TransferItemsModel {
            transferId: 5,
            ..Default::default()
        };
        let progress = |id| TransferEvent::Progress {
            id,
            bytes_done: 100,
            rate: 7,
            eta_secs: Some(3),
        };
        model.on_event(&progress(6));
        assert_eq!(
            model.book.of(&summary(6)),
            (0, 0, None),
            "another transfer's progress was kept"
        );
        model.on_event(&progress(5));
        assert_eq!(model.book.of(&summary(5)), (100, 7, Some(3)));
    }

    struct Finished {
        _home: tempfile::TempDir,
        core: std::sync::Arc<lautta_core::app::Core>,
        id: i64,
    }

    fn finished(kind: OperationKind) -> Finished {
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents/src", "Downloads"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        for f in ["a.txt", "b.txt"] {
            std::fs::write(home.path().join("Documents/src").join(f), f).unwrap();
        }
        std::fs::write(home.path().join("Downloads/a.txt"), "there before").unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let uri = |s: &str| lautta_core::Uri::parse(s).unwrap();
        let (sources, dest) = match kind {
            OperationKind::Delete => (
                vec![
                    uri("lautta://user-documents/src/a.txt"),
                    uri("lautta://user-documents/src/b.txt"),
                ],
                uri("lautta://user-documents/src"),
            ),
            _ => (
                vec![
                    uri("lautta://user-documents/src/a.txt"),
                    uri("lautta://user-documents/src/b.txt"),
                ],
                uri("lautta://user-downloads/"),
            ),
        };
        let id = crate::runtime::handle().block_on(async {
            core.start_transfers(false).await.unwrap();
            let plan = core.plan(kind, sources, dest).await.unwrap();
            core.engine
                .add(
                    plan,
                    "t",
                    lautta_core::transfer::TransferOptions {
                        resolve_all: Some(lautta_core::ops::ConflictChoice::KeepBoth),
                        ..lautta_core::transfer::TransferOptions::default()
                    },
                )
                .await
                .unwrap()
        });
        crate::wait::eventually_blocking("the transfer ends", || {
            core.engine.get(id).is_some_and(|s| s.state.is_finished())
        });
        Finished {
            _home: home,
            core,
            id,
        }
    }

    fn texts(model: &TransferItemsModel, role: &str) -> Vec<String> {
        let names = model.role_names();
        let (&id, _) = names.iter().find(|(_, n)| n.to_string() == role).unwrap();
        (0..model.row_count())
            .map(|i| model.data(model.row_index(i), id).to_qstring().to_string())
            .collect()
    }

    #[test]
    fn rows_show_each_item_through_its_role() {
        own_process!();
        let t = finished(OperationKind::Copy);
        let model = QObjectBox::new(TransferItemsModel::default());
        let model = model.pinned();
        model.get_or_create_cpp_object();
        model.borrow_mut().set_transfer_id(t.id.to_i32());
        let m = model.borrow();
        assert_eq!(m.row_count(), 2);
        assert_eq!(
            texts(m, "name"),
            ["a 2.txt", "b.txt"],
            "a copy shows the name it made"
        );
        assert_eq!(texts(m, "state"), ["done", "done"]);
        assert_eq!(texts(m, "kind"), ["file", "file"]);
        assert_eq!(texts(m, "seq"), ["0", "1"]);
        assert_eq!(texts(m, "progress"), ["1", "1"]);
        assert_eq!(
            texts(m, "dst"),
            [
                "lautta://user-downloads/a%202.txt",
                "lautta://user-downloads/b.txt"
            ]
        );
        assert_eq!(m.role_names().len(), ROLES.len());
        assert!(m.role_names().keys().all(|r| *r >= FIRST_ROLE));
        let _ = &t.core;
    }

    #[test]
    fn a_delete_names_what_it_deletes() {
        own_process!();
        let t = finished(OperationKind::Delete);
        let model = QObjectBox::new(TransferItemsModel::default());
        let model = model.pinned();
        model.get_or_create_cpp_object();
        model.borrow_mut().set_transfer_id(t.id.to_i32());
        assert_eq!(texts(model.borrow(), "name"), ["a.txt", "b.txt"]);
    }

    #[test]
    fn the_model_follows_its_own_transfer_and_reloads() {
        own_process!();
        let t = finished(OperationKind::Copy);
        let model = QObjectBox::new(TransferItemsModel::default());
        let model = model.pinned();
        model.get_or_create_cpp_object();
        let forget = || {
            let mut m = model.borrow_mut();
            m.rows.clear();
            m.rev = 0;
        };
        let shown = || model.borrow().rows.len();
        model.borrow_mut().set_transfer_id(t.id.to_i32());
        assert_eq!(shown(), 2);
        let answer = |id| TransferEvent::NeedsAnswer { id, item: 0 };
        for other in [
            TransferEvent::Changed(t.id + 1),
            TransferEvent::Added(t.id + 1),
            TransferEvent::Finished(t.id + 1),
            answer(t.id + 1),
        ] {
            forget();
            model.borrow_mut().on_event(&other);
            assert_eq!(shown(), 0, "another transfer's {other:?} reloaded the items");
        }
        for own in [
            TransferEvent::Changed(t.id),
            TransferEvent::Added(t.id),
            TransferEvent::Finished(t.id),
            TransferEvent::Changed(events::RELOAD),
            answer(t.id),
        ] {
            forget();
            model.borrow_mut().on_event(&own);
            assert_eq!(shown(), 2, "{own:?} did not reload the items");
        }
        forget();
        events::dispatch(&TransferEvent::Changed(t.id));
        assert_eq!(shown(), 2, "the model does not listen to the transfers");
    }

    #[test]
    fn only_items_that_failed_while_running_can_be_retried() {
        own_process!();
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
        own_process!();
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
        own_process!();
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
        own_process!();
        let d = ItemData::default();
        for r in ROLES {
            assert!(d.value(r).is_valid(), "{r}");
        }
        assert_eq!(ROLES.len(), 14);
    }

    #[test]
    fn summary_describes_a_finished_copy() {
        use lautta_core::app::{Core, Started};

        use lautta_core::locations::LocationRegistry;

        use lautta_core::paths::AppPaths;

        own_process!();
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
        assert_eq!(v["checkedBy"], "size");
    }
    #[test]
    fn summary_names_the_archive_a_finished_extract_read_from() {
        use lautta_core::app::{Core, Started};

        use lautta_core::compress::ArchiveKind;

        use lautta_core::locations::LocationRegistry;

        use lautta_core::paths::AppPaths;

        own_process!();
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
            let sources = [Uri::parse("lautta://user-documents/src").unwrap()];
            let downloads = Uri::parse("lautta://user-downloads/").unwrap();
            let id = core
                .compress(&sources, &downloads, "packed", ArchiveKind::Zip, None)
                .await
                .unwrap();
            core.engine.wait_for(id, |s| s.state.is_finished()).await.unwrap();
            let zip = downloads.join(b"packed.zip").unwrap();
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
        assert_eq!(v["sourceAddress"], "Downloads › packed.zip");
    }
}
