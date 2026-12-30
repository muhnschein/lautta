// SPDX-License-Identifier: LGPL-2.1-or-later

use super::events;
use crate::rows::{update_rows, KeyedRows};
use crate::runtime::core;
use lautta_core::app_transfers::ProgressBook;
use lautta_core::app_transfers::{shown_state, wait_reason_name, TransferRow};
use lautta_core::num::Num as _;
use lautta_core::transfer::TransferEvent;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

const ROLES: [&str; 25] = [
    "transferId",
    "group",
    "dateGroup",
    "kind",
    "title",
    "state",
    "waitReason",
    "bytesDone",
    "bytesTotal",
    "rate",
    "eta",
    "itemsDone",
    "itemsTotal",
    "itemsFailed",
    "itemsSkipped",
    "direction",
    "destination",
    "destName",
    "createdMs",
    "finishedMs",
    "questions",
    "progress",
    "failed",
    "name",
    "destUri",
];
const FIRST_ROLE: i32 = 257;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RowData {
    pub id: i64,
    pub group: &'static str,
    pub date_group: &'static str,
    pub kind: &'static str,
    pub title: String,
    pub state: String,
    pub wait_reason: &'static str,
    pub bytes_done: i64,
    pub bytes_total: i64,
    pub rate: i64,
    pub eta: i64,
    pub items_done: i64,
    pub items_total: i64,
    pub items_failed: i64,
    pub items_skipped: i64,
    pub direction: &'static str,
    pub destination: String,
    pub dest_name: String,
    pub dest_uri: String,
    pub created_ms: i64,
    pub finished_ms: i64,
    pub questions: i64,
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

impl RowData {
    fn progress(&self) -> f64 {
        if self.bytes_total > 0 {
            (self.bytes_done.to_f64() / self.bytes_total.to_f64()).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn value(&self, role: &str) -> QVariant {
        let s = |v: &str| QVariant::from(QString::from(v));
        match role {
            "transferId" => QVariant::from(self.id),
            "group" => s(self.group),
            "dateGroup" => s(self.date_group),
            "kind" => s(self.kind),
            "title" | "name" => s(&self.title),
            "state" => s(&self.state),
            "waitReason" => s(self.wait_reason),
            "bytesDone" => QVariant::from(self.bytes_done),
            "bytesTotal" => QVariant::from(self.bytes_total),
            "rate" => QVariant::from(self.rate),
            "eta" => QVariant::from(self.eta),
            "itemsDone" => QVariant::from(self.items_done),
            "itemsTotal" => QVariant::from(self.items_total),
            "itemsFailed" => QVariant::from(self.items_failed),
            "itemsSkipped" => QVariant::from(self.items_skipped),
            "failed" => QVariant::from(self.items_failed > 0),
            "direction" => s(self.direction),
            "destination" => s(&self.destination),
            "destName" => s(&self.dest_name),
            "destUri" => s(&self.dest_uri),
            "createdMs" => QVariant::from(self.created_ms),
            "finishedMs" => QVariant::from(self.finished_ms),
            "questions" => QVariant::from(self.questions),
            "progress" => QVariant::from(self.progress()),
            _ => QVariant::default(),
        }
    }
}

pub(super) fn transfer_row(r: &TransferRow) -> RowData {
    let s = &r.summary;
    RowData {
        id: s.id,
        group: r.group.name(),
        date_group: r.date_group.name(),
        kind: r.kind_name(),
        title: s.title.clone(),
        state: shown_state(s).to_owned(),
        wait_reason: wait_reason_name(s.state),
        bytes_done: to_i64(r.bytes_done),
        bytes_total: to_i64(s.bytes_total),
        rate: to_i64(r.rate),
        eta: r.eta_secs.map_or(-1, to_i64),
        items_done: to_i64(s.items_done),
        items_total: to_i64(s.items_total),
        items_failed: to_i64(s.items_failed),
        items_skipped: to_i64(s.items_skipped),
        direction: r.direction.name(),
        destination: r.dest_address.clone(),
        dest_name: r.dest_name.clone(),
        dest_uri: s.dest.to_string(),
        created_ms: s.created_ms,
        finished_ms: s.finished_ms.unwrap_or(-1),
        questions: r.questions.to_i64(),
    }
}

#[derive(QObject, Default)]
pub struct TransfersModel {
    base: qt_base_class!(trait QAbstractListModel),
    count: qt_property!(i32; NOTIFY countChanged),
    countChanged: qt_signal!(),
    refresh: qt_method!(fn(&mut self)),

    rows: Vec<RowData>,
    book: ProgressBook,
    registered: Cell<bool>,
}

impl QAbstractListModel for TransfersModel {
    fn row_count(&self) -> i32 {
        self.ensure_registered();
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
        self.ensure_registered();
        ROLES
            .iter()
            .enumerate()
            .map(|(i, n)| (FIRST_ROLE.saturating_add(i.to_i32()), QByteArray::from(*n)))
            .collect()
    }
}

impl KeyedRows for TransfersModel {
    type Row = RowData;

    fn rows_mut(&mut self) -> &mut Vec<RowData> {
        &mut self.rows
    }

    fn same_item(a: &RowData, b: &RowData) -> bool {
        a.id == b.id
    }
}

impl TransfersModel {
    fn ensure_registered(&self) {
        if self.registered.replace(true) {
            return;
        }
        events::ensure_forwarder();
        let me = QPointer::from(self);
        events::listen(move |ev| match me.as_pinned() {
            Some(p) => {
                p.borrow_mut().on_event(ev);
                true
            }
            None => false,
        });
        let me = QPointer::from(self);
        crate::timer::single_shot(std::time::Duration::from_millis(0), move || {
            if let Some(p) = me.as_pinned() {
                p.borrow_mut().refresh();
            }
        });
    }

    fn on_event(&mut self, ev: &TransferEvent) {
        if let TransferEvent::Progress {
            id,
            bytes_done,
            rate,
            eta_secs,
        } = ev
        {
            self.book.update(*id, *bytes_done, *rate, *eta_secs);
        }
        self.rebuild();
    }

    fn refresh(&mut self) {
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let Some(core) = core() else { return };
        let rows = core.transfer_rows(&self.book);
        let ids: HashSet<i64> = rows.iter().map(|r| r.summary.id).collect();
        self.book.retain(&ids);
        self.apply(rows.iter().map(transfer_row).collect());
    }

    fn apply(&mut self, new: Vec<RowData>) {
        update_rows(self, new);
        let count = self.rows.len().to_i32();
        if self.count != count {
            self.count = count;
            self.countChanged();
        }
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_a_clamped_fraction() {
        own_process!();
        let mut r = RowData::default();
        assert_eq!(r.progress(), 0.0);
        r.bytes_total = 200;
        r.bytes_done = 50;
        assert_eq!(r.progress(), 0.25);
        r.bytes_done = 500;
        assert_eq!(r.progress(), 1.0);
    }

    #[test]
    fn a_row_is_the_same_transfer_by_its_id_alone() {
        own_process!();
        let row = |id, title: &str| RowData {
            id,
            title: title.into(),
            ..RowData::default()
        };
        assert!(TransfersModel::same_item(&row(1, "a"), &row(1, "b")));
        assert!(!TransfersModel::same_item(&row(1, "a"), &row(2, "a")));
    }

    #[test]
    fn rows_carry_their_date_section() {
        use lautta_core::app_transfers::{Direction, TransferGroup};

        use lautta_core::date_group::DateGroup;

        use lautta_core::ops::OperationKind;

        use lautta_core::transfer::{TransferOptions, TransferState, TransferSummary};

        own_process!();
        let row = TransferRow {
            summary: TransferSummary {
                id: 3,
                kind: OperationKind::Copy,
                title: "t".into(),
                state: TransferState::Completed,
                dest: lautta_core::Uri::root("a"),
                position: 0,
                created_ms: 1,
                finished_ms: Some(2),
                bytes_total: 0,
                bytes_done: 0,
                items_total: 1,
                items_done: 1,
                items_failed: 0,
                items_skipped: 0,
                error: None,
                options: TransferOptions::default(),
            },
            group: TransferGroup::History,
            date_group: DateGroup::LastSevenDays,
            direction: Direction::Local,
            bytes_done: 0,
            rate: 0,
            eta_secs: None,
            questions: 0,
            dest_name: String::new(),
            dest_address: String::new(),
        };
        let data = transfer_row(&row);
        assert_eq!((data.group, data.date_group), ("history", "last7Days"));
        assert_eq!(data.value("dateGroup").to_qstring().to_string(), "last7Days");
        assert_eq!(data.value("group").to_qstring().to_string(), "history");
        assert_eq!(data.value("destUri").to_qstring().to_string(), "lautta://a/");
    }

    #[test]
    fn roles_cover_every_field_name() {
        own_process!();
        let r = RowData::default();
        for name in ROLES {
            assert!(r.value(name).is_valid(), "role {name} has no value");
        }
        assert!(!r.value("nonsense").is_valid());
        assert_eq!(r.value("transferId").to_int(), 0);
    }

    #[test]
    fn counts_beyond_what_qml_holds_stay_at_the_largest() {
        own_process!();
        assert_eq!((to_i64(5), to_i64(u64::MAX)), (5, i64::MAX));
    }

    #[test]
    fn a_row_is_failed_only_when_an_item_failed() {
        own_process!();
        let mut r = RowData::default();
        assert!(!r.value("failed").to_bool());
        r.items_failed = 1;
        assert!(r.value("failed").to_bool());
    }

    #[test]
    fn a_running_transfer_has_no_time_left_or_end_yet() {
        use lautta_core::app_transfers::{Direction, TransferGroup};

        use lautta_core::date_group::DateGroup;

        use lautta_core::ops::OperationKind;

        use lautta_core::transfer::{TransferOptions, TransferState, TransferSummary};

        own_process!();
        let row = TransferRow {
            summary: TransferSummary {
                id: 4,
                kind: OperationKind::Copy,
                title: "t".into(),
                state: TransferState::Running,
                dest: lautta_core::Uri::root("a"),
                position: 0,
                created_ms: 1,
                finished_ms: None,
                bytes_total: 0,
                bytes_done: 0,
                items_total: 1,
                items_done: 0,
                items_failed: 0,
                items_skipped: 0,
                error: None,
                options: TransferOptions::default(),
            },
            group: TransferGroup::Active,
            date_group: DateGroup::Today,
            direction: Direction::Local,
            bytes_done: 0,
            rate: 0,
            eta_secs: None,
            questions: 0,
            dest_name: String::new(),
            dest_address: String::new(),
        };
        let data = transfer_row(&row);
        assert_eq!((data.eta, data.finished_ms), (-1, -1));
    }

    #[test]
    fn a_refresh_lists_the_transfers_already_there() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents", "Downloads"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        std::fs::write(home.path().join("Documents/a.txt"), "a").unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let uri = |s: &str| lautta_core::Uri::parse(s).unwrap();
        let id = crate::runtime::handle().block_on(async {
            core.start_transfers(false).await.unwrap();
            let plan = core
                .plan(
                    lautta_core::ops::OperationKind::Copy,
                    vec![uri("lautta://user-documents/a.txt")],
                    uri("lautta://user-downloads/"),
                )
                .await
                .unwrap();
            core.engine
                .add(plan, "t", lautta_core::transfer::TransferOptions::default())
                .await
                .unwrap()
        });
        let boxed = QObjectBox::new(TransfersModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        assert_eq!(model.count, 0);
        model.refresh();
        assert_eq!(model.count, 1);
        assert_eq!(model.rows[0].id, id);
    }
}
