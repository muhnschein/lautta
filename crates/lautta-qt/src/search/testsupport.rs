// SPDX-License-Identifier: LGPL-2.1-or-later

use cpp::cpp;
use qmetaobject::prelude::*;
use std::path::PathBuf;

cpp! {{
    #include <QtCore/QCoreApplication>
    #include <QtCore/QElapsedTimer>
    #include <QtCore/QThread>
}}

#[derive(QObject, Default)]
pub struct SearchTestSupport {
    base: qt_base_class!(trait QObject),
    spin: qt_method!(fn(&self, ms: i32)),
    prepare: qt_method!(fn(&self)),
    write: qt_method!(fn(&self, rel: QString, text: QString, mtime_secs: i64) -> bool),
    exists: qt_method!(fn(&self, rel: QString) -> bool),
}

fn path_of(rel: &QString) -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let rel = rel.to_string();
    if rel.split('/').any(|c| c == "..") {
        return None;
    }
    Some(home.join(rel.trim_start_matches('/')))
}

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl SearchTestSupport {
    fn spin(&self, ms: i32) {
        // SAFETY: `ms` is a plain integer and the event loop runs on the thread that owns it.
        unsafe {
            cpp!([ms as "int"] {
                QElapsedTimer t;
                t.start();
                while (t.elapsed() < ms) {
                    QCoreApplication::processEvents(QEventLoop::AllEvents, 10);
                    QThread::msleep(2);
                }
            });
        }
    }

    fn prepare(&self) {
        for dir in ["Documents", "Downloads", "Pictures"] {
            if let Some(path) = path_of(&QString::from(dir)) {
                std::fs::create_dir_all(path).ok();
            }
        }
        if let Some(core) = crate::runtime::core() {
            core.locations.refresh();
        }
    }

    fn write(&self, rel: QString, text: QString, mtime_secs: i64) -> bool {
        let Some(path) = path_of(&rel) else {
            return false;
        };
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        if std::fs::write(&path, text.to_string()).is_err() {
            return false;
        }
        match u64::try_from(mtime_secs).ok().filter(|s| *s > 0) {
            Some(secs) => std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|f| {
                    let when = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs));
                    f.set_modified(when.unwrap_or(std::time::UNIX_EPOCH))
                })
                .is_ok(),
            None => true,
        }
    }

    fn exists(&self, rel: QString) -> bool {
        path_of(&rel).is_some_and(|p| p.exists())
    }
}
