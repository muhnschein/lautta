// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{cell_data, role_names, watch_sources, Cell, Guard};
use crate::json::to_json;
use crate::rows::{update_rows, KeyedRows};
use crate::runtime::{core, spawn_then};
use lautta_core::app_home::Row;
use lautta_core::num::Num as _;
use lautta_core::provider::SpaceInfo;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::collections::HashMap;

const COLUMNS: [&str; 20] = [
    "section",
    "uri",
    "name",
    "kind",
    "icon",
    "status",
    "attention",
    "colour",
    "itemId",
    "place",
    "provider",
    "host",
    "free",
    "total",
    "fs",
    "connection",
    "connectionError",
    "isFile",
    "drive",
    "tiles",
];

const KEY_COLUMNS: [usize; 4] = [0, 1, 3, 8];

fn cells(r: &Row) -> Vec<Cell> {
    vec![
        Cell::s(r.section),
        Cell::s(&r.uri),
        Cell::s(&r.name),
        Cell::s(r.kind),
        Cell::s(&r.icon),
        Cell::s(r.status),
        Cell::s(&r.attention),
        Cell::s(&r.colour),
        Cell::s(&r.item_id),
        Cell::s(&r.place),
        Cell::s(&r.provider),
        Cell::s(&r.host),
        Cell::Int(r.free),
        Cell::Int(r.total),
        Cell::s(&r.fs),
        Cell::s(r.connection),
        Cell::s(&r.connection_error),
        Cell::Bool(r.is_file),
        Cell::s(&r.drive),
        Cell::Str(if r.tiles.is_empty() {
            String::new()
        } else {
            to_json(&r.tiles)
        }),
    ]
}

fn space_cells(space: Option<SpaceInfo>) -> (i64, i64) {
    let cell = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    space.map_or((-1, -1), |s| (cell(s.free), cell(s.total)))
}

#[derive(QObject, Default)]
pub struct LocationsModel {
    base: qt_base_class!(trait QAbstractListModel),
    count: qt_property!(i32; NOTIFY countChanged),
    nearbyCount: qt_property!(i32; NOTIFY countChanged),
    countChanged: qt_signal!(),
    deviceFree: qt_property!(i64; NOTIFY deviceSpaceChanged),
    deviceTotal: qt_property!(i64; NOTIFY deviceSpaceChanged),
    deviceSpaceChanged: qt_signal!(),
    refresh: qt_method!(fn(&mut self)),
    sectionCount: qt_method!(fn(&self, section: QString) -> i32),
    serverCleared: qt_method!(fn(&self, item_id: QString) -> bool),

    rows: Vec<Vec<Cell>>,
    sections: Vec<String>,
    cleared: Vec<String>,
    watching: bool,
    generation: u64,
    guard: Guard,
}

#[allow(clippy::needless_pass_by_value)]
impl LocationsModel {
    fn refresh(&mut self) {
        let Some(core) = core() else { return };
        if !self.watching {
            self.watching = true;
            watch_sources(QPointer::from(&*self), &core, &self.guard, Self::refresh);
        }
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        let me = QPointer::from(&*self);
        spawn_then(
            async move { (core.home_rows().await, core.device_space().await) },
            move |(rows, space)| {
                if let Some(model) = me.as_pinned() {
                    let mut model = model.borrow_mut();
                    if model.generation == generation {
                        model.apply(rows);
                        model.apply_space(space);
                    }
                }
            },
        );
    }

    fn apply_space(&mut self, space: Option<SpaceInfo>) {
        let (free, total) = space_cells(space);
        if (self.deviceFree, self.deviceTotal) != (free, total) {
            self.deviceFree = free;
            self.deviceTotal = total;
            self.deviceSpaceChanged();
        }
    }

    fn sectionCount(&self, section: QString) -> i32 {
        let section = section.to_string();
        self.sections.iter().filter(|s| **s == section).count().to_i32()
    }

    fn serverCleared(&self, item_id: QString) -> bool {
        self.cleared.contains(&item_id.to_string())
    }

    fn apply(&mut self, rows: Vec<Row>) {
        self.cleared = rows
            .iter()
            .filter(|r| r.kind == "account" && r.attention.is_empty())
            .map(|r| r.item_id.clone())
            .collect();
        self.sections = rows.iter().map(|r| r.section.to_owned()).collect();
        self.nearbyCount = rows.iter().filter(|r| r.kind == "nearby").count().to_i32();
        update_rows(self, rows.iter().map(cells).collect());
        self.count = self.rows.len().to_i32();
        self.countChanged();
    }
}

impl KeyedRows for LocationsModel {
    type Row = Vec<Cell>;

    fn rows_mut(&mut self) -> &mut Vec<Vec<Cell>> {
        &mut self.rows
    }

    fn same_item(a: &Vec<Cell>, b: &Vec<Cell>) -> bool {
        KEY_COLUMNS.iter().all(|c| a.get(*c) == b.get(*c))
    }
}

impl QAbstractListModel for LocationsModel {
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
    use lautta_core::app_home::{RecentLook, RecentTile};

    #[test]
    fn cells_match_the_columns() {
        let cells = cells(&Row::default());
        assert_eq!(cells.len(), COLUMNS.len());
    }

    #[test]
    fn a_server_is_cleared_once_its_mark_is_gone() {
        own_process!();
        let model = QObjectBox::new(LocationsModel::default());
        model.pinned().get_or_create_cpp_object();
        let row = |kind, id: &str, attention: &str| Row {
            kind,
            item_id: id.into(),
            attention: attention.into(),
            ..Row::default()
        };
        let cleared = |id: &str| model.pinned().borrow().serverCleared(id.into());
        model.pinned().borrow_mut().apply(vec![
            row("account", "nas", "auth-failed"),
            row("account", "pi", ""),
            row("volume", "stick", ""),
        ]);
        assert_eq!(
            [cleared("nas"), cleared("pi"), cleared("stick"), cleared("gone")],
            [false, true, false, false]
        );
        model.pinned().borrow_mut().apply(vec![row("account", "nas", "")]);
        assert_eq!([cleared("nas"), cleared("pi")], [true, false]);
    }

    #[test]
    fn no_row_shows_an_item_count() {
        assert!(!COLUMNS.contains(&"count"), "Home shows no counts");
    }

    #[test]
    fn a_server_row_tells_its_connection() {
        let row = Row {
            kind: "account",
            connection: "failed",
            connection_error: "Timeout".into(),
            ..Row::default()
        };
        let cells = cells(&row);
        let at = |name: &str| &cells[COLUMNS.iter().position(|c| *c == name).unwrap()];
        assert_eq!(at("connection"), &Cell::s("failed"));
        assert_eq!(at("connectionError"), &Cell::s("Timeout"));
        assert_eq!(at("kind"), &Cell::s("account"));
    }

    #[test]
    fn a_volume_row_names_its_drive() {
        let row = Row {
            kind: "volume",
            status: "unmounted",
            drive: "mmcblk1p1".into(),
            ..Row::default()
        };
        let cells = cells(&row);
        let at = |name: &str| &cells[COLUMNS.iter().position(|c| *c == name).unwrap()];
        assert_eq!(at("drive"), &Cell::s("mmcblk1p1"));
        assert_eq!(at("status"), &Cell::s("unmounted"));
    }

    #[test]
    fn a_recents_row_carries_its_tiles_as_json() {
        let at = |cells: &[Cell], name: &str| cells[COLUMNS.iter().position(|c| *c == name).unwrap()].clone();
        let row = Row {
            kind: "recent-strip",
            tiles: vec![RecentTile {
                id: 7,
                uri: "lautta://user-pictures/a.jpg".into(),
                name: "a.jpg".into(),
                kind: "previewed",
                look: RecentLook {
                    category: "image",
                    mime_type: "image/jpeg".into(),
                    thumbnail_source: "file:///p/a.jpg".into(),
                    text_thumb: false,
                    text_mono: false,
                    type_icon: "types/text",
                },
            }],
            ..Row::default()
        };
        let Cell::Str(json) = at(&cells(&row), "tiles") else {
            panic!("tiles are text")
        };
        let tiles: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            tiles,
            serde_json::json!([{
                "id": 7,
                "uri": "lautta://user-pictures/a.jpg",
                "name": "a.jpg",
                "kind": "previewed",
                "category": "image",
                "mimeType": "image/jpeg",
                "thumbnailSource": "file:///p/a.jpg",
                "textThumb": false,
                "textMono": false,
                "typeIcon": "types/text"
            }])
        );
        assert_eq!(at(&cells(&Row::default()), "tiles"), Cell::s(""));
    }

    #[test]
    fn unknown_device_space_is_minus_one() {
        assert_eq!(space_cells(None), (-1, -1));
        let space = SpaceInfo {
            free: 42,
            total: 128,
            used: 86,
        };
        assert_eq!(space_cells(Some(space)), (42, 128));
        let huge = SpaceInfo {
            free: u64::MAX,
            total: u64::MAX,
            used: 0,
        };
        assert_eq!(space_cells(Some(huge)), (i64::MAX, i64::MAX));
    }

    #[test]
    fn rows_are_told_apart_by_place_kind_and_item() {
        let row = Row {
            section: "servers",
            kind: "account",
            uri: "lautta://nas/".into(),
            item_id: "1".into(),
            ..Row::default()
        };
        let same = |b: &Row| LocationsModel::same_item(&cells(&row), &cells(b));
        assert!(same(&Row {
            name: "renamed".into(),
            status: "offline",
            ..row.clone()
        }));
        for other in [
            Row {
                section: "volumes",
                ..row.clone()
            },
            Row {
                kind: "volume",
                ..row.clone()
            },
            Row {
                uri: "lautta://pi/".into(),
                ..row.clone()
            },
            Row {
                item_id: "2".into(),
                ..row.clone()
            },
        ] {
            assert!(!same(&other), "{other:?}");
        }
    }
}
