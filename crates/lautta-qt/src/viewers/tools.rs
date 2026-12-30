// SPDX-License-Identifier: LGPL-2.1-or-later

use super::parse_uri;
use crate::runtime::core;
use cpp::cpp;
use lautta_core::num::Num as _;
use lautta_core::org::recents::RecentKind;
use qmetaobject::prelude::*;
use qmetaobject::qml_register_type;
use std::path::PathBuf;

cpp! {{
    #include <QtCore/QCoreApplication>
    #include <QtCore/QElapsedTimer>
    #include <QtCore/QEventLoop>
    #include <QtCore/QTimer>
    #include <QtGui/QMouseEvent>
    #include <QtQuick/QQuickItem>
    #include <QtQuick/QQuickWindow>
}}

pub fn register() {
    qml_register_type::<ViewerNotes>(&crate::qml_uri(), 1, 0, &crate::cstr("ViewerNotes"));
}

pub fn register_test_types() {
    qml_register_type::<ViewerTools>(&crate::qml_uri(), 1, 0, &crate::cstr("ViewerTools"));
}

#[derive(QObject, Default)]
pub struct ViewerNotes {
    base: qt_base_class!(trait QObject),
    noteViewed: qt_method!(fn(&self, uri: QString)),
    noteOpened: qt_method!(fn(&self, uri: QString)),
    keepWhileLoading: qt_method!(fn(&self, source: QVariant, obj: QVariant) -> bool),
}

lautta_core::opaque_debug!(ViewerNotes);

#[derive(QObject, Default)]
pub struct ViewerTools {
    base: qt_base_class!(trait QObject),
    pump: qt_method!(fn(&self, ms: i32)),
    installFixture: qt_method!(fn(&self, source_url: QString, dest_uri: QString) -> bool),
    installRepeated: qt_method!(fn(&self, source_url: QString, dest_uri: QString, times: i32) -> bool),
    installLink: qt_method!(fn(&self, target: QString, dest_uri: QString) -> bool),
    setModified: qt_method!(fn(&self, uri: QString, ms: f64) -> bool),
    mouse: qt_method!(fn(&self, item: QVariant, kind: QString, x: f64, y: f64) -> bool),
}

lautta_core::opaque_debug!(ViewerTools);

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl ViewerNotes {
    fn note(&self, uri: QString, kind: RecentKind) {
        if let (Some(core), Some(u)) = (core(), parse_uri(&uri)) {
            core.note_viewed(&u, kind);
        }
    }

    fn noteViewed(&self, uri: QString) {
        self.note(uri, RecentKind::Previewed);
    }

    fn noteOpened(&self, uri: QString) {
        self.note(uri, RecentKind::Opened);
    }

    fn keepWhileLoading(&self, source: QVariant, obj: QVariant) -> bool {
        super::media::keep_while_loading(&source, &obj)
    }
}

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl ViewerTools {
    fn pump(&self, ms: i32) {
        cpp!(unsafe [ms as "int"] {
            QEventLoop loop;
            QTimer::singleShot(ms, &loop, &QEventLoop::quit);
            loop.exec();
        });
    }

    fn mouse(&self, item: QVariant, kind: QString, x: f64, y: f64) -> bool {
        let kind: i32 = match kind.to_string().as_str() {
            "press" => 0,
            "move" => 1,
            "release" => 2,
            _ => return false,
        };
        let item = &item;
        cpp!(unsafe [item as "const QVariant*", kind as "int", x as "double", y as "double"] -> bool as "bool" {
            QQuickItem *target = qobject_cast<QQuickItem *>(qvariant_cast<QObject *>(*item));
            if (!target)
                return false;
            QQuickWindow *window = target->window();
            if (!window) {
                QQuickItem *root = target;
                while (root->parentItem())
                    root = root->parentItem();
                window = new QQuickWindow;
                window->resize(qMax(1, qRound(root->width())), qMax(1, qRound(root->height())));
                root->setParentItem(window->contentItem());
                QObject::connect(root, &QObject::destroyed, window, &QObject::deleteLater);
            }
            static QElapsedTimer clock;
            static qint64 last = 0;
            if (!clock.isValid())
                clock.start();
            last = qMax(clock.elapsed() + 1, last + 16);
            const QPointF scene = target->mapToScene(QPointF(x, y));
            const QEvent::Type type = kind == 0 ? QEvent::MouseButtonPress
                                    : kind == 1 ? QEvent::MouseMove : QEvent::MouseButtonRelease;
            const Qt::MouseButton button = kind == 1 ? Qt::NoButton : Qt::LeftButton;
            const Qt::MouseButtons held = kind == 2 ? Qt::NoButton : Qt::LeftButton;
            QMouseEvent event(type, scene, scene, window->mapToGlobal(scene.toPoint()), button, held,
                              Qt::NoModifier);
            event.setTimestamp(static_cast<ulong>(last));
            QCoreApplication::sendEvent(window, &event);
            return true;
        })
    }

    fn setModified(&self, uri: QString, ms: f64) -> bool {
        let (Some(core), Some(item)) = (core(), parse_uri(&uri)) else {
            return false;
        };
        let Some(path) = core.locations.to_local_path(&item) else {
            return false;
        };
        let when = lautta_core::entry::ms_to_system_time(ms.max(0.0).to_i64());
        std::fs::File::open(path)
            .and_then(|file| file.set_modified(when))
            .is_ok()
    }

    fn installFixture(&self, source_url: QString, dest_uri: QString) -> bool {
        fixture_paths(&source_url, &dest_uri)
            .is_some_and(|(source, target)| std::fs::copy(source, target).is_ok())
    }

    fn installRepeated(&self, source_url: QString, dest_uri: QString, times: i32) -> bool {
        let Some((source, target)) = fixture_paths(&source_url, &dest_uri) else {
            return false;
        };
        let times = usize::try_from(times).unwrap_or_default();
        std::fs::read(source).is_ok_and(|bytes| std::fs::write(target, bytes.repeat(times)).is_ok())
    }

    fn installLink(&self, target: QString, dest_uri: QString) -> bool {
        link_path(&dest_uri).is_some_and(|link| std::os::unix::fs::symlink(target.to_string(), link).is_ok())
    }
}

fn link_path(dest_uri: &QString) -> Option<PathBuf> {
    core()?.locations.to_local_path(&parse_uri(dest_uri)?)
}

fn fixture_paths(source_url: &QString, dest_uri: &QString) -> Option<(PathBuf, PathBuf)> {
    let (core, dest) = (core()?, parse_uri(dest_uri)?);
    let source = PathBuf::from(source_url.to_string().strip_prefix("file://")?);
    Some((source, core.locations.to_local_path(&dest)?))
}
