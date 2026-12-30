// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{parse_uri, qstr};
use crate::runtime::{core, handle, queued_callback};
use lautta_core::error::ErrorKind;
use qmetaobject::prelude::*;
use qmetaobject::{qml_register_type, QPointer};
use tokio::task::AbortHandle;

pub fn register() {
    qml_register_type::<ServerWait>(&crate::qml_uri(), 1, 0, &crate::cstr("ServerWait"));
}

#[derive(QObject, Default)]
pub struct ServerWait {
    base: qt_base_class!(trait QObject),
    uri: qt_property!(QString; WRITE set_uri NOTIFY uriChanged),
    uriChanged: qt_signal!(),
    errorKind: qt_property!(QString; NOTIFY errorKindChanged),
    errorKindChanged: qt_signal!(),
    watch: Option<AbortHandle>,
}

lautta_core::opaque_debug!(ServerWait);

impl ServerWait {
    fn set_uri(&mut self, uri: QString) {
        if self.uri == uri {
            return;
        }
        self.uri = uri;
        self.uriChanged();
        self.look();
        if self.watch.is_none() {
            self.follow();
        }
    }

    fn look(&mut self) {
        let waiting = core()
            .zip(parse_uri(&self.uri))
            .and_then(|(core, uri)| core.out_of_reach(&uri));
        let kind = qstr(waiting.map_or("", ErrorKind::name));
        if self.errorKind != kind {
            self.errorKind = kind;
            self.errorKindChanged();
        }
    }

    fn follow(&mut self) {
        let Some(core) = core() else { return };
        let me = QPointer::from(&*self);
        let notify = queued_callback(move |()| {
            if let Some(wait) = me.as_pinned() {
                wait.borrow_mut().look();
            }
        });
        let mut waits = core.watch_out_of_reach();
        let task = handle().spawn(async move {
            while waits.changed().await.is_ok() {
                notify(());
            }
        });
        self.watch = Some(task.abort_handle());
    }
}

impl Drop for ServerWait {
    fn drop(&mut self) {
        if let Some(watch) = &self.watch {
            watch.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::eventually_blocking;
    use lautta_core::paths::AppPaths;

    #[test]
    fn a_photo_that_is_gone_no_longer_watches_its_server() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        crate::runtime::init(AppPaths::new(home.path())).unwrap();
        let mut wait = ServerWait::default();
        wait.set_uri("lautta://nv-a/a.jpg".into());
        let watch = wait.watch.clone().unwrap();
        assert!(!watch.is_finished());
        drop(wait);
        eventually_blocking("the watch ends", || watch.is_finished());
    }
}
