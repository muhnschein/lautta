// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{cell_data, error_parts, role_names, store_changed, Cell};
use crate::json::to_json;
use crate::runtime::{blocking_then, core};
use lautta_core::app::Core;
use lautta_core::num::Num as _;
use lautta_core::org::favourites::ICONS;
use lautta_core::Uri;
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QVariantList};
use std::collections::HashMap;
use std::sync::Arc;

const COLUMNS: [&str; 8] = [
    "itemId",
    "uri",
    "label",
    "colour",
    "place",
    "isDir",
    "icon",
    "defaultIcon",
];

fn load(core: &Core) -> lautta_core::Result<Vec<Vec<Cell>>> {
    Ok(core
        .favourites
        .list()?
        .into_iter()
        .map(|f| {
            let place = core.favourite_place(&f);
            let default_icon = f.default_icon();
            vec![
                Cell::Int(f.id),
                Cell::Str(f.uri.to_string()),
                Cell::Str(f.label),
                Cell::Str(f.colour.unwrap_or_default()),
                Cell::Str(place),
                Cell::Bool(f.is_dir),
                Cell::Str(f.icon.unwrap_or_default()),
                Cell::s(default_icon),
            ]
        })
        .collect())
}

fn int_at(row: &[Cell], col: usize) -> i64 {
    match row.get(col) {
        Some(Cell::Int(i)) => *i,
        _ => -1,
    }
}

fn str_at(row: &[Cell], col: usize) -> &str {
    match row.get(col) {
        Some(Cell::Str(s)) => s,
        _ => "",
    }
}

fn bool_at(row: &[Cell], col: usize) -> bool {
    matches!(row.get(col), Some(Cell::Bool(true)))
}

fn chosen(value: &str) -> Option<&str> {
    Some(value).filter(|c| !c.is_empty())
}

#[derive(QObject, Default)]
pub struct FavouritesModel {
    base: qt_base_class!(trait QAbstractListModel),
    count: qt_property!(i32; NOTIFY countChanged),
    countChanged: qt_signal!(),
    loaded: qt_property!(bool; NOTIFY loadedChanged),
    loadedChanged: qt_signal!(),

    reload: qt_method!(fn(&mut self)),
    add: qt_method!(fn(&mut self, uri: QString, label: QString, colour: QString)),
    save:
        qt_method!(fn(&mut self, uri: QString, label: QString, colour: QString, icon: QString, isDir: bool)),
    edit: qt_method!(fn(&mut self, id: i32, label: QString, colour: QString)),
    remove: qt_method!(fn(&mut self, id: i32)),
    removeUri: qt_method!(fn(&mut self, uri: QString)),
    moveTo: qt_method!(fn(&mut self, id: i32, index: i32)),
    get: qt_method!(fn(&self, id: i32) -> QString),
    idOf: qt_method!(fn(&self, uri: QString) -> i32),
    placeOf: qt_method!(fn(&self, uri: QString) -> QString),
    iconChoices: qt_method!(fn(&self) -> QVariantList),
    failed: qt_signal!(kind: QString, message: QString),

    rows: Vec<Vec<Cell>>,
    generation: u64,
}

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl FavouritesModel {
    fn reload(&mut self) {
        let Some(core) = core() else { return };
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        let me = QPointer::from(&*self);
        blocking_then(
            move || load(&core),
            move |res| {
                if let Some(model) = me.as_pinned() {
                    model.borrow_mut().apply_load(generation, res);
                }
            },
        );
    }

    fn apply_load(&mut self, generation: u64, res: lautta_core::Result<Vec<Vec<Cell>>>) {
        if generation != self.generation {
            return;
        }
        match res {
            Ok(rows) => self.show(rows),
            Err(e) => self.report(&e),
        }
    }

    fn show(&mut self, rows: Vec<Vec<Cell>>) {
        self.begin_reset_model();
        self.rows = rows;
        self.end_reset_model();
        self.count = self.rows.len().to_i32();
        self.countChanged();
        if !self.loaded {
            self.loaded = true;
            self.loadedChanged();
        }
    }

    fn report(&self, e: &lautta_core::Error) {
        let (kind, message) = error_parts(e);
        self.failed(kind, message);
    }

    fn change(&mut self, work: impl FnOnce(Arc<Core>) -> lautta_core::Result<()> + Send + 'static) {
        let Some(core) = core() else { return };
        let me = QPointer::from(&*self);
        blocking_then(
            move || work(core),
            move |res| {
                store_changed();
                let Some(model) = me.as_pinned() else { return };
                let mut model = model.borrow_mut();
                if let Err(e) = res {
                    model.report(&e);
                }
                model.reload();
            },
        );
    }

    fn add(&mut self, uri: QString, label: QString, colour: QString) {
        let (uri, label, colour) = (uri.to_string(), label.to_string(), colour.to_string());
        self.change(move |core| {
            core.favourites
                .add(&Uri::parse(&uri)?, &label, chosen(&colour), true)
                .map(|_| ())
        });
    }

    fn save(&mut self, uri: QString, label: QString, colour: QString, icon: QString, isDir: bool) {
        let (uri, label) = (uri.to_string(), label.to_string());
        let (colour, icon) = (colour.to_string(), icon.to_string());
        self.change(move |core| {
            core.favourites
                .save(&Uri::parse(&uri)?, &label, chosen(&colour), chosen(&icon), isDir)
                .map(|_| ())
        });
    }

    fn edit(&mut self, id: i32, label: QString, colour: QString) {
        let (label, colour) = (label.to_string(), colour.to_string());
        self.change(move |core| core.favourites.update(i64::from(id), &label, chosen(&colour)));
    }

    fn remove(&mut self, id: i32) {
        self.change(move |core| core.favourites.remove(i64::from(id)).map(|_| ()));
    }

    fn removeUri(&mut self, uri: QString) {
        let uri = uri.to_string();
        self.change(move |core| core.favourites.remove_uri(&Uri::parse(&uri)?).map(|_| ()));
    }

    fn moveTo(&mut self, id: i32, index: i32) {
        let index = usize::try_from(index).unwrap_or(0);
        self.change(move |core| core.favourites.move_to(i64::from(id), index));
    }

    fn get(&self, id: i32) -> QString {
        let value = self
            .rows
            .iter()
            .find(|r| int_at(r, 0) == i64::from(id))
            .map_or_else(
                || serde_json::json!({}),
                |r| {
                    serde_json::json!({
                        "id": int_at(r, 0), "uri": str_at(r, 1), "label": str_at(r, 2),
                        "colour": str_at(r, 3), "place": str_at(r, 4), "isDir": bool_at(r, 5),
                        "icon": str_at(r, 6), "defaultIcon": str_at(r, 7),
                    })
                },
            );
        QString::from(to_json(&value).as_str())
    }

    fn placeOf(&self, uri: QString) -> QString {
        match (core(), Uri::parse(&uri.to_string())) {
            (Some(core), Ok(uri)) => QString::from(core.place_of(&uri).as_str()),
            _ => QString::default(),
        }
    }

    fn iconChoices(&self) -> QVariantList {
        ICONS
            .iter()
            .map(|name| QVariant::from(QString::from(*name)))
            .collect()
    }

    fn idOf(&self, uri: QString) -> i32 {
        let uri = uri.to_string();
        self.rows
            .iter()
            .find(|r| str_at(r, 1) == uri)
            .map_or(-1, |r| int_at(r, 0).to_i32())
    }
}

impl QAbstractListModel for FavouritesModel {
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

    fn row(id: i64) -> Vec<Cell> {
        vec![
            Cell::Int(id),
            Cell::s("u"),
            Cell::s("l"),
            Cell::s(""),
            Cell::s("p"),
            Cell::Bool(true),
            Cell::s("home"),
            Cell::s("image://theme/icon-m-favorite"),
        ]
    }

    #[test]
    fn a_load_started_before_a_later_reload_never_shows() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let model = QObjectBox::new(FavouritesModel::default());
        let model = model.pinned();
        model.get_or_create_cpp_object();
        model.borrow_mut().reload();
        let first = model.borrow().generation;
        model.borrow_mut().reload();
        let latest = model.borrow().generation;
        model.borrow_mut().apply_load(latest, Ok(vec![]));
        model.borrow_mut().apply_load(first, Ok(vec![row(1)]));
        assert_eq!(model.borrow().count, 0, "an older list replaced the newest");
        assert!(model.borrow().loaded, "the newest list counts as loaded");
        model.borrow_mut().apply_load(latest, Ok(vec![row(1), row(2)]));
        assert_eq!(model.borrow().count, 2, "the newest list shows");
    }

    #[test]
    fn rows_have_every_column() {
        assert_eq!(row(1).len(), COLUMNS.len());
        assert_eq!((COLUMNS[6], COLUMNS[7]), ("icon", "defaultIcon"));
    }

    #[test]
    fn empty_colour_or_icon_is_none() {
        assert_eq!(chosen(""), None);
        assert_eq!(chosen("#f00"), Some("#f00"));
        assert_eq!(chosen("home"), Some("home"));
    }

    #[test]
    fn the_icon_choices_start_with_the_star() {
        let list = FavouritesModel::default().iconChoices();
        let choices: Vec<String> = list.into_iter().map(|v| v.to_qstring().to_string()).collect();
        assert_eq!(choices.len(), ICONS.len());
        assert_eq!((choices[0].as_str(), choices[1].as_str()), ("favorite", "home"));
    }

    #[test]
    fn cell_readers_are_forgiving() {
        let r = row(4);
        assert_eq!((int_at(&r, 0), int_at(&r, 1), int_at(&r, 9)), (4, -1, -1));
        assert_eq!((str_at(&r, 4), str_at(&r, 0), str_at(&r, 9)), ("p", "", ""));
        assert_eq!(
            (bool_at(&r, 5), bool_at(&r, 4), bool_at(&r, 9)),
            (true, false, false)
        );
    }
}
