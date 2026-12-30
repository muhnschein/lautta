// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::home::{watch_sources, Guard};
use crate::runtime::core;
use lautta_core::app::Core;
use lautta_core::locations::{Location, LocationKind, LocationStatus};
use lautta_core::num::Num as _;
use lautta_core::Uri;
use qmetaobject::prelude::*;
use qmetaobject::{QByteArray, QPointer};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

const ROLE_URI: i32 = 0x0100;
const ROLE_NAME: i32 = 0x0101;
const ROLE_KIND: i32 = 0x0102;
const ROLE_STATUS: i32 = 0x0103;
const ROLE_ATTENTION: i32 = 0x0104;
const ROLE_SELECTABLE: i32 = 0x0105;
const ROLE_WRITABLE: i32 = 0x0106;
const ROLE_ICON: i32 = 0x0107;

#[derive(Clone)]
struct Root {
    uri: String,
    name: String,
    kind: &'static str,
    icon: &'static str,
    status: &'static str,
    attention: String,
    writable: bool,
}

#[derive(QObject, Default)]
pub struct PickerRootsModel {
    base: qt_base_class!(trait QAbstractListModel),
    refresh: qt_method!(fn(&mut self)),
    hasRemote: qt_method!(fn(&self) -> bool),
    rows: RefCell<Option<Vec<Root>>>,
    watching: Cell<bool>,
    guard: Guard,
}

lautta_core::opaque_debug!(PickerRootsModel);

fn kind_name(kind: &LocationKind) -> &'static str {
    match kind {
        LocationKind::UserFolder => "folder",
        LocationKind::Android => "android",
        LocationKind::Volume => "volume",
        LocationKind::Server { .. } => "server",
        LocationKind::Archive => "archive",
    }
}

fn status_name(s: LocationStatus) -> &'static str {
    match s {
        LocationStatus::Ready => "ready",
        LocationStatus::Connecting => "connecting",
        LocationStatus::Offline => "offline",
        LocationStatus::NeedsAttention => "attention",
    }
}

fn to_root(core: &Core, l: Location) -> Root {
    let level = core.bridge.as_ref().and_then(|b| b.access(&l.id));
    Root {
        writable: level.is_none_or(lautta_core::bridge::Level::adds),
        uri: Uri::root(l.id.clone()).to_string(),
        kind: kind_name(&l.kind),
        icon: core.location_icon(&l),
        status: status_name(l.status),
        attention: l.attention.unwrap_or_default(),
        name: l.name,
    }
}

impl PickerRootsModel {
    fn load() -> Vec<Root> {
        core()
            .map(|c| {
                c.picker_locations()
                    .into_iter()
                    .filter(|l| l.kind != LocationKind::Archive)
                    .map(|l| to_root(&c, l))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn watch(&self) {
        let Some(core) = core() else { return };
        if !self.watching.replace(true) {
            watch_sources(QPointer::from(self), &core, &self.guard, Self::refresh);
        }
    }

    fn with_rows<T>(&self, f: impl FnOnce(&[Root]) -> T) -> T {
        self.watch();
        let mut rows = self.rows.borrow_mut();
        f(rows.get_or_insert_with(Self::load))
    }

    fn refresh(&mut self) {
        self.begin_reset_model();
        *self.rows.borrow_mut() = None;
        self.end_reset_model();
    }

    fn hasRemote(&self) -> bool {
        self.with_rows(|r| r.iter().any(|x| x.kind == "server"))
    }
}

impl QAbstractListModel for PickerRootsModel {
    fn row_count(&self) -> i32 {
        self.with_rows(|r| r.len().to_i32())
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let row = usize::try_from(index.row()).ok();
        let Some(root) = row.and_then(|i| self.with_rows(|r| r.get(i).cloned())) else {
            return QVariant::default();
        };
        match role {
            ROLE_URI => QString::from(root.uri.as_str()).into(),
            ROLE_NAME => QString::from(root.name.as_str()).into(),
            ROLE_KIND => QString::from(root.kind).into(),
            ROLE_STATUS => QString::from(root.status).into(),
            ROLE_ATTENTION => QString::from(root.attention.as_str()).into(),
            ROLE_SELECTABLE => (root.status == "ready").into(),
            ROLE_WRITABLE => root.writable.into(),
            ROLE_ICON => QString::from(root.icon).into(),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        HashMap::from([
            (ROLE_URI, "uri".into()),
            (ROLE_NAME, "name".into()),
            (ROLE_KIND, "kind".into()),
            (ROLE_STATUS, "status".into()),
            (ROLE_ATTENTION, "attention".into()),
            (ROLE_SELECTABLE, "selectable".into()),
            (ROLE_WRITABLE, "writable".into()),
            (ROLE_ICON, "icon".into()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lautta_core::provider::memory::MemoryProvider;
    use std::sync::Arc;

    #[test]
    fn a_server_counts_as_remote_and_each_place_shows_its_state() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("Documents")).unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let boxed = QObjectBox::new(PickerRootsModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        assert!(!pinned.borrow().hasRemote());
        core.locations.register(
            Location::remote(
                "nv-qt-picker",
                LocationKind::Server {
                    provider: "sftp".into(),
                },
                "NAS",
                None,
            ),
            Arc::new(MemoryProvider::default()),
        );
        let mut model = pinned.borrow_mut();
        model.refresh();
        assert!(model.hasRemote());
        let rows: Vec<(String, String)> = (0..model.row_count())
            .map(|i| {
                let at = model.row_index(i);
                (
                    model.data(at, ROLE_URI).to_qstring().to_string(),
                    model.data(at, ROLE_STATUS).to_qstring().to_string(),
                )
            })
            .collect();
        let docs = rows.iter().find(|(uri, _)| uri == "lautta://user-documents/");
        assert_eq!(docs.map(|(_, s)| s.as_str()), Some("ready"), "{rows:?}");
        let nas = rows.iter().find(|(uri, _)| uri == "lautta://nv-qt-picker/");
        assert!(nas.is_some_and(|(_, s)| !s.is_empty()), "{rows:?}");
    }
}
