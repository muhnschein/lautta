// SPDX-License-Identifier: LGPL-2.1-or-later

pub mod audio;
pub mod docs;
pub mod exif;
pub mod images;
pub mod media;
pub mod pdf;
pub mod server_wait;
pub mod tools;

use crate::runtime::spawn_then;
use lautta_core::{Result, Uri};
use qmetaobject::{QObject, QPointer, QString};
use std::future::Future;
use tokio::task::AbortHandle;

pub fn register() {
    audio::register();
    docs::register();
    exif::register();
    images::register();
    media::register();
    pdf::register();
    server_wait::register();
    tools::register();
}

pub(crate) fn parse_uri(s: &QString) -> Option<Uri> {
    Uri::parse(&s.to_string()).ok()
}

pub(crate) fn qstr(s: &str) -> QString {
    QString::from(s)
}

pub(crate) fn run_then<O, T, F>(me: &O, fut: F, done: impl FnOnce(&mut O, Result<T>) + 'static) -> AbortHandle
where
    O: QObject + 'static,
    T: Send + 'static,
    F: Future<Output = Result<T>> + Send + 'static,
{
    let ptr = QPointer::from(me);
    spawn_then(fut, move |res| {
        if let Some(pinned) = ptr.as_pinned() {
            done(&mut pinned.borrow_mut(), res);
        }
    })
}
