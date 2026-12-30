// SPDX-License-Identifier: LGPL-2.1-or-later

use super::error_parts;
use crate::rows::{update_rows, KeyedRows};
use crate::runtime::{core, spawn_then};
use lautta_core::app_operations::TrashEntry;
use lautta_core::date_group::DateGroup;
use lautta_core::trash::now_secs;
use lautta_core::{Error, Result};
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::collections::HashMap;

const ROLE_ID: i32 = 0x100;
const ROLE_NAME: i32 = 0x101;
const ROLE_ORIGINAL: i32 = 0x102;
const ROLE_FOLDER_URI: i32 = 0x103;
const ROLE_FOLDER_NAME: i32 = 0x104;
const ROLE_IS_DIR: i32 = 0x105;
const ROLE_SIZE: i32 = 0x106;
const ROLE_TRASHED_AT: i32 = 0x107;
const ROLE_DAYS_LEFT: i32 = 0x108;
const ROLE_MIME_TYPE: i32 = 0x109;
const ROLE_THUMBNAIL: i32 = 0x10a;
const ROLE_DATE_GROUP: i32 = 0x10b;

fn total_size(entries: &[TrashEntry]) -> i64 {
    entries
        .iter()
        .map(|e| i64::try_from(e.size.unwrap_or(0)).unwrap_or(i64::MAX))
        .fold(0i64, i64::saturating_add)
}

fn date_group(entry: &TrashEntry, now_secs: i64) -> DateGroup {
    DateGroup::at(
        entry.trashed_at.saturating_mul(1000),
        now_secs.saturating_mul(1000),
    )
}

#[derive(QObject, Default)]
pub struct TrashModel {
    base: qt_base_class!(trait QAbstractListModel),
    count: qt_property!(i32; NOTIFY changed),
    totalSize: qt_property!(i64; NOTIFY changed),
    loaded: qt_property!(bool; NOTIFY changed),
    busy: qt_property!(bool; NOTIFY changed),
    changed: qt_signal!(),

    reload: qt_method!(fn(&mut self)),
    restore: qt_method!(fn(&mut self, id: i64)),
    remove: qt_method!(fn(&mut self, id: i64)),
    empty: qt_method!(fn(&mut self)),

    restored: qt_signal!(id: i64, uri: QString),
    removedItem: qt_signal!(id: i64),
    emptied: qt_signal!(count: i32),
    failed: qt_signal!(kind: QString, message: QString),

    entries: Vec<(TrashEntry, DateGroup)>,
}

lautta_core::opaque_debug!(TrashModel);

impl QAbstractListModel for TrashModel {
    fn row_count(&self) -> i32 {
        i32::try_from(self.entries.len()).unwrap_or(i32::MAX)
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let Some((e, group)) = usize::try_from(index.row())
            .ok()
            .and_then(|i| self.entries.get(i))
        else {
            return QVariant::default();
        };
        let text = |s: &str| -> QVariant { QString::from(s).into() };
        match role {
            ROLE_ID => e.id.into(),
            ROLE_NAME => text(&e.name),
            ROLE_ORIGINAL => text(&e.original_uri),
            ROLE_FOLDER_URI => text(&e.folder_uri),
            ROLE_FOLDER_NAME => text(&e.folder_name),
            ROLE_IS_DIR => e.is_dir.into(),
            ROLE_SIZE => e.size.and_then(|s| i64::try_from(s).ok()).unwrap_or(-1).into(),
            ROLE_TRASHED_AT => e.trashed_at.into(),
            ROLE_DAYS_LEFT => e.days_left.into(),
            ROLE_MIME_TYPE => text(&e.mime_type),
            ROLE_THUMBNAIL => text(&e.thumbnail_source),
            ROLE_DATE_GROUP => text(group.name()),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        let mut names = HashMap::new();
        names.insert(ROLE_ID, "trashId".into());
        names.insert(ROLE_NAME, "name".into());
        names.insert(ROLE_ORIGINAL, "originalUri".into());
        names.insert(ROLE_FOLDER_URI, "folderUri".into());
        names.insert(ROLE_FOLDER_NAME, "folderName".into());
        names.insert(ROLE_IS_DIR, "isDir".into());
        names.insert(ROLE_SIZE, "size".into());
        names.insert(ROLE_TRASHED_AT, "trashedAt".into());
        names.insert(ROLE_DAYS_LEFT, "daysLeft".into());
        names.insert(ROLE_MIME_TYPE, "mimeType".into());
        names.insert(ROLE_THUMBNAIL, "thumbnailSource".into());
        names.insert(ROLE_DATE_GROUP, "dateGroup".into());
        names
    }
}

impl KeyedRows for TrashModel {
    type Row = (TrashEntry, DateGroup);

    fn rows_mut(&mut self) -> &mut Vec<Self::Row> {
        &mut self.entries
    }

    fn same_item(a: &Self::Row, b: &Self::Row) -> bool {
        a.0.id == b.0.id
    }
}

impl TrashModel {
    fn reload(&mut self) {
        let Some(core) = core() else { return };
        let me = QPointer::from(&*self);
        spawn_then(
            async move {
                let now = now_secs();
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = core.purge_trash(now) {
                        log::warn!("purging the Trash failed: {e}");
                    }
                    core.trash_entries(now).map(|entries| (entries, now))
                })
                .await
                .unwrap_or_else(|e| Err(Error::new(lautta_core::ErrorKind::Internal, e.to_string())))
            },
            move |res| {
                let Some(p) = me.as_pinned() else { return };
                match res {
                    Ok((entries, now)) => {
                        p.borrow_mut().replace(entries, now);
                        p.borrow().changed();
                    }
                    Err(e) => p.borrow().report(&e),
                }
            },
        );
    }

    fn replace(&mut self, entries: Vec<TrashEntry>, now_secs: i64) {
        self.totalSize = total_size(&entries);
        let rows = entries
            .into_iter()
            .map(|e| {
                let group = date_group(&e, now_secs);
                (e, group)
            })
            .collect();
        update_rows(self, rows);
        self.count = i32::try_from(self.entries.len()).unwrap_or(i32::MAX);
        self.loaded = true;
    }

    fn report(&self, e: &Error) {
        let (kind, message) = error_parts(e);
        self.failed(kind, message);
    }

    fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        self.changed();
    }

    fn run<T, F>(&mut self, work: F, done: impl FnOnce(&Self, T) + 'static)
    where
        T: Send + 'static,
        F: FnOnce(std::sync::Arc<lautta_core::app::Core>) -> Result<T> + Send + 'static,
    {
        let Some(core) = core() else { return };
        self.set_busy(true);
        let me = QPointer::from(&*self);
        spawn_then(
            async move {
                tokio::task::spawn_blocking(move || work(core))
                    .await
                    .unwrap_or_else(|e| Err(Error::new(lautta_core::ErrorKind::Internal, e.to_string())))
            },
            move |res| {
                let Some(p) = me.as_pinned() else { return };
                p.borrow_mut().busy = false;
                match res {
                    Ok(v) => done(p.borrow(), v),
                    Err(e) => p.borrow().report(&e),
                }
                p.borrow().changed();
                p.borrow_mut().reload();
            },
        );
    }

    fn restore(&mut self, id: i64) {
        let Some(core) = core() else { return };
        self.set_busy(true);
        let me = QPointer::from(&*self);
        spawn_then(async move { core.restore(id).await }, move |res| {
            let Some(p) = me.as_pinned() else { return };
            p.borrow_mut().busy = false;
            match res {
                Ok(back) if back.transfer.is_none() => p
                    .borrow()
                    .restored(id, QString::from(back.uri.to_string().as_str())),
                Ok(_) => {}
                Err(e) => p.borrow().report(&e),
            }
            p.borrow().changed();
            p.borrow_mut().reload();
        });
    }

    fn remove(&mut self, id: i64) {
        self.run(
            move |core| core.delete_trashed(id),
            move |this, ()| this.removedItem(id),
        );
    }

    fn empty(&mut self) {
        self.run(
            |core| core.empty_trash(),
            |this, n| this.emptied(i32::try_from(n).unwrap_or(i32::MAX)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpp::cpp;
    use lautta_core::Uri;
    use std::os::raw::c_void;

    cpp! {{
        #include <QtCore/QCoreApplication>
        #include <QtCore/QEventLoop>
        #include <QtQml/QQmlComponent>
        #include <QtQml/QQmlContext>
        #include <QtQml/QQmlEngine>
    }}

    fn listen_for_restored(trash: *mut c_void) -> *mut c_void {
        cpp!(unsafe [trash as "QObject *"] -> *mut c_void as "QObject *" {
            static int count = 1;
            static char arg0[] = "trash";
            static char *args[] = {arg0, nullptr};
            if (QCoreApplication::instance() == nullptr) {
                new QCoreApplication(count, args);
            }
            static QQmlEngine *engine = new QQmlEngine;
            QQmlComponent component(engine);
            component.setData("import QtQml 2.2\n"
                              "QtObject {\n"
                              "    property QtObject trash\n"
                              "    property string heard\n"
                              "    Component.onCompleted: trash.restored.connect(function (id, uri) { heard += uri + ';' })\n"
                              "}\n", QUrl());
            QObject *listener = component.beginCreate(engine->rootContext());
            listener->setProperty("trash", QVariant::fromValue(trash));
            component.completeCreate();
            return listener;
        })
    }

    fn heard(listener: *mut c_void) -> String {
        cpp!(unsafe [listener as "QObject *"] -> QString as "QString" {
            QCoreApplication::processEvents(QEventLoop::AllEvents, 10);
            return listener->property("heard").toString();
        })
        .to_string()
    }

    #[test]
    fn only_a_file_already_back_is_told_as_restored() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let documents = tempfile::tempdir_in("/dev/shm").unwrap();
        std::os::unix::fs::symlink(documents.path(), home.path().join("Documents")).unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let uris = ["slow.txt", "quick.txt"].map(|name| {
            std::fs::write(documents.path().join(name), name).unwrap();
            Uri::parse(&format!("lautta://user-documents/{name}")).unwrap()
        });
        crate::runtime::handle().block_on(core.delete(&uris)).unwrap();
        let id_of = |uri: &Uri| {
            let items = core.trash.list().unwrap();
            items.iter().find(|i| i.original_uri == *uri).unwrap().id
        };
        let tasks_from = |items: u64| {
            let mut settings = core.settings();
            settings.large_op_items = items;
            core.apply_settings(settings);
        };
        let (slow, quick) = (id_of(&uris[0]), id_of(&uris[1]));
        let boxed = QObjectBox::new(TrashModel::default());
        let trash = boxed.pinned();
        let listener = listen_for_restored(trash.get_or_create_cpp_object());
        let restore = |id: i64| {
            trash.borrow_mut().restore(id);
            assert!(trash.borrow().busy);
            crate::wait::eventually_blocking("the restore is answered", || {
                heard(listener);
                !trash.borrow().busy
            });
            heard(listener)
        };
        tasks_from(1);
        assert_eq!(restore(slow), "", "a task brings it back later");
        assert_eq!(core.engine.list().len(), 1);
        tasks_from(100);
        assert_eq!(restore(quick), "lautta://user-documents/quick.txt;");
    }

    #[test]
    fn a_row_is_the_same_item_by_its_id_alone() {
        let row = |id, days_left| {
            let entry = TrashEntry {
                id,
                days_left,
                ..entry(None)
            };
            (entry, DateGroup::Today)
        };
        assert!(TrashModel::same_item(&row(1, 30), &row(1, 29)));
        assert!(!TrashModel::same_item(&row(1, 30), &row(2, 30)));
    }

    fn entry(size: Option<u64>) -> TrashEntry {
        TrashEntry {
            id: 1,
            name: "n".into(),
            original_uri: "lautta://user-documents/n".into(),
            folder_uri: "lautta://user-documents/".into(),
            folder_name: "Documents".into(),
            is_dir: false,
            size,
            trashed_at: 0,
            days_left: 30,
            mime_type: String::new(),
            thumbnail_source: String::new(),
        }
    }

    #[test]
    fn rows_show_each_entry_through_its_role() {
        let model = QObjectBox::new(TrashModel::default());
        let model = model.pinned();
        model.get_or_create_cpp_object();
        let file = TrashEntry {
            trashed_at: 1_000,
            days_left: 12,
            ..entry(Some(5))
        };
        let folder = TrashEntry {
            id: 2,
            is_dir: true,
            ..entry(None)
        };
        model.borrow_mut().replace(vec![file, folder], 1_000);
        let m = model.borrow();
        let names = m.role_names();
        let value = |row: i32, name: &str| {
            let (&role, _) = names.iter().find(|(_, n)| n.to_string() == name).unwrap();
            m.data(m.row_index(row), role)
        };
        let text = |row, name| value(row, name).to_qstring().to_string();
        assert_eq!(text(0, "originalUri"), "lautta://user-documents/n");
        assert_eq!(text(0, "folderUri"), "lautta://user-documents/");
        assert_eq!(text(0, "folderName"), "Documents");
        assert_eq!(
            (text(0, "isDir"), text(1, "isDir")),
            ("false".into(), "true".into())
        );
        assert_eq!((text(0, "size"), text(1, "size")), ("5".into(), "-1".into()));
        assert_eq!(text(0, "trashedAt"), "1000");
        assert_eq!(text(0, "daysLeft"), "12");
    }

    #[test]
    fn sizes_add_up_and_unknown_counts_as_zero() {
        assert_eq!(total_size(&[]), 0);
        assert_eq!(total_size(&[entry(Some(5)), entry(None), entry(Some(7))]), 12);
    }

    #[test]
    fn sections_follow_the_delete_time() {
        let day = 86_400;
        let now = 1_790_000_000;
        let at = |secs_back: i64| TrashEntry {
            trashed_at: now - secs_back,
            ..entry(None)
        };
        assert_eq!(date_group(&at(0), now), DateGroup::Today);
        assert_eq!(date_group(&at(3 * day), now), DateGroup::LastSevenDays);
        assert_eq!(date_group(&at(12 * day), now), DateGroup::LastThirtyDays);
        assert_eq!(date_group(&at(40 * day), now), DateGroup::Older);
    }
}
