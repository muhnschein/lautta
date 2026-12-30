// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{cell_data, error_parts, role_names, store_changed, Cell};
use crate::rows::{update_rows, KeyedRows};
use crate::runtime::{blocking_then, core};
use lautta_core::app::Core;
use lautta_core::app_home::RecentRow;
use lautta_core::num::Num as _;
use lautta_core::org::RecentsFilter;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::collections::HashMap;

const COLUMNS: [&str; 13] = [
    "itemId",
    "uri",
    "name",
    "kind",
    "place",
    "at",
    "dateGroup",
    "category",
    "mimeType",
    "thumbnailSource",
    "textThumb",
    "textMono",
    "typeIcon",
];

const ID_COLUMN: usize = 0;

fn cells(r: RecentRow) -> Vec<Cell> {
    vec![
        Cell::Int(r.id),
        Cell::Str(r.uri),
        Cell::Str(r.name),
        Cell::s(r.kind),
        Cell::Str(r.place),
        Cell::Int(r.at_ms),
        Cell::s(r.date_group.name()),
        Cell::s(r.look.category),
        Cell::Str(r.look.mime_type),
        Cell::Str(r.look.thumbnail_source),
        Cell::Bool(r.look.text_thumb),
        Cell::Bool(r.look.text_mono),
        Cell::s(r.look.type_icon),
    ]
}

#[derive(QObject, Default)]
pub struct RecentsModel {
    base: qt_base_class!(trait QAbstractListModel),
    count: qt_property!(i32; NOTIFY countChanged),
    enabled: qt_property!(bool; NOTIFY countChanged),
    loaded: qt_property!(bool; NOTIFY countChanged),
    countChanged: qt_signal!(),

    reload: qt_method!(fn(&mut self)),
    clear: qt_method!(fn(&mut self)),
    remove: qt_method!(fn(&mut self, id: i32)),
    failed: qt_signal!(kind: QString, message: QString),

    rows: Vec<Vec<Cell>>,
    generation: u64,
}

impl RecentsModel {
    fn reload(&mut self) {
        let Some(core) = core() else { return };
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        let me = QPointer::from(&*self);
        blocking_then(
            move || {
                (
                    core.recent_rows(&RecentsFilter::default()),
                    core.recents.is_enabled(),
                )
            },
            move |(res, enabled)| {
                let Some(model) = me.as_pinned() else { return };
                let mut model = model.borrow_mut();
                if model.generation != generation {
                    return;
                }
                match res {
                    Ok(rows) => {
                        update_rows(&mut **model, rows.into_iter().map(cells).collect());
                        model.count = model.rows.len().to_i32();
                    }
                    Err(e) => {
                        let (kind, message) = error_parts(&e);
                        model.failed(kind, message);
                    }
                }
                model.enabled = enabled;
                model.loaded = true;
                model.countChanged();
            },
        );
    }

    fn change(&mut self, work: impl FnOnce(&Core) -> lautta_core::Result<()> + Send + 'static) {
        let Some(core) = core() else { return };
        let me = QPointer::from(&*self);
        blocking_then(
            move || work(&core),
            move |res| {
                let Some(model) = me.as_pinned() else { return };
                let mut model = model.borrow_mut();
                if let Err(e) = res {
                    let (kind, message) = error_parts(&e);
                    model.failed(kind, message);
                }
                store_changed();
                model.reload();
            },
        );
    }

    fn clear(&mut self) {
        self.change(|core| core.recents.clear().map(|_| ()));
    }

    fn remove(&mut self, id: i32) {
        self.change(move |core| core.recents.remove(i64::from(id)).map(|_| ()));
    }
}

impl KeyedRows for RecentsModel {
    type Row = Vec<Cell>;

    fn rows_mut(&mut self) -> &mut Vec<Vec<Cell>> {
        &mut self.rows
    }

    fn same_item(a: &Vec<Cell>, b: &Vec<Cell>) -> bool {
        a.get(ID_COLUMN) == b.get(ID_COLUMN)
    }
}

impl QAbstractListModel for RecentsModel {
    fn row_count(&self) -> i32 {
        self.rows.len().to_i32()
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        cell_data(&self.rows, index.row(), role)
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        role_names(&COLUMNS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lautta_core::app_home::RecentLook;
    use lautta_core::date_group::DateGroup;

    #[test]
    fn a_row_is_the_same_item_by_its_id_alone() {
        let row = |id, name: &str| vec![Cell::Int(id), Cell::s(name)];
        assert!(RecentsModel::same_item(&row(1, "a"), &row(1, "b")));
        assert!(!RecentsModel::same_item(&row(1, "a"), &row(2, "a")));
    }

    #[test]
    fn rows_match_the_columns() {
        let row = RecentRow {
            id: 1,
            uri: "lautta://a/b".into(),
            name: "b".into(),
            kind: "opened",
            place: "A".into(),
            at_ms: 5,
            date_group: DateGroup::LastThirtyDays,
            look: RecentLook {
                category: "image",
                mime_type: "image/jpeg".into(),
                thumbnail_source: "file:///p/b.jpg".into(),
                text_thumb: true,
                text_mono: true,
                type_icon: "types/json",
            },
        };
        let rows = vec![cells(row)];
        assert_eq!(rows[0].len(), COLUMNS.len());
        let roles = role_names(&COLUMNS);
        let value = |column: &str| {
            let (role, _) = roles.iter().find(|(_, name)| name.to_string() == column).unwrap();
            cell_data(&rows, 0, *role).to_qstring().to_string()
        };
        assert_eq!(value("dateGroup"), "last30Days");
        assert_eq!(value("category"), "image");
        assert_eq!(value("mimeType"), "image/jpeg");
        assert_eq!(value("thumbnailSource"), "file:///p/b.jpg");
        assert_eq!(
            (value("textThumb"), value("textMono"), value("typeIcon")),
            ("true".into(), "true".into(), "types/json".into())
        );
    }
}
