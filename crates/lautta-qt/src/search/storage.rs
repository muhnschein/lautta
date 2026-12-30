// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::runtime::{blocking_then, core};
use lautta_core::num::Num as _;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;

#[derive(QObject, Default)]
pub struct CacheInfo {
    base: qt_base_class!(trait QObject),
    cacheBytes: qt_property!(i64; NOTIFY changed),
    thumbnailBytes: qt_property!(i64; NOTIFY changed),
    listingBytes: qt_property!(i64; NOTIFY changed),
    archiveBytes: qt_property!(i64; NOTIFY changed),
    busy: qt_property!(bool; NOTIFY changed),
    changed: qt_signal!(),

    refresh: qt_method!(fn(&mut self)),
    clearCache: qt_method!(fn(&mut self)),
    clearRecents: qt_method!(fn(&mut self)),

    cacheCleared: qt_signal!(freedBytes: i64),
    recentsCleared: qt_signal!(),
    failed: qt_signal!(kind: QString, message: QString),
}

fn err(e: lautta_core::Error) -> (String, String) {
    (e.kind.name().to_owned(), e.message)
}

impl CacheInfo {
    fn refresh(&mut self) {
        let Some(core) = core() else { return };
        let me = QPointer::from(&*self);
        blocking_then(
            move || core.cache_sizes(),
            move |sizes| {
                if let Some(model) = me.as_pinned() {
                    let mut m = model.borrow_mut();
                    m.thumbnailBytes = sizes.thumbnails.to_i64();
                    m.listingBytes = sizes.listings.to_i64();
                    m.archiveBytes = sizes.archives.to_i64();
                    m.cacheBytes = sizes.total().to_i64();
                    m.changed();
                }
            },
        );
    }

    fn clearCache(&mut self) {
        let Some(core) = core() else { return };
        self.set_busy(true);
        let me = QPointer::from(&*self);
        blocking_then(
            move || core.clear_cache().map_err(err),
            move |res| {
                let Some(model) = me.as_pinned() else { return };
                let mut m = model.borrow_mut();
                m.set_busy(false);
                match res {
                    Ok(freed) => {
                        m.cacheCleared(freed.to_i64());
                        m.refresh();
                    }
                    Err((k, msg)) => m.failed(QString::from(k.as_str()), QString::from(msg.as_str())),
                }
            },
        );
    }

    fn clearRecents(&mut self) {
        let Some(core) = core() else { return };
        let me = QPointer::from(&*self);
        blocking_then(
            move || core.recents.clear().map_err(err),
            move |res| {
                let Some(model) = me.as_pinned() else { return };
                let m = model.borrow();
                match res {
                    Ok(_) => m.recentsCleared(),
                    Err((k, msg)) => m.failed(QString::from(k.as_str()), QString::from(msg.as_str())),
                }
            },
        );
    }

    fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        self.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::err;
    use lautta_core::error::{Error, ErrorKind};

    #[test]
    fn a_failure_reports_its_kind_and_message() {
        let e = Error::new(ErrorKind::PermissionDenied, "no way");
        assert_eq!(
            err(e),
            (ErrorKind::PermissionDenied.name().to_owned(), "no way".to_owned())
        );
        assert!(!ErrorKind::PermissionDenied.name().is_empty());
    }
}
