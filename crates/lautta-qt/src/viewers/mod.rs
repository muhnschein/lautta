// SPDX-License-Identifier: LGPL-2.1-or-later

pub mod audio;
pub mod docs;
pub mod exif;
pub mod images;
pub mod media;
pub mod pdf;
pub mod server_wait;
pub mod tools;

pub(crate) use crate::runtime::run_then;
use lautta_core::Uri;
use qmetaobject::QString;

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
