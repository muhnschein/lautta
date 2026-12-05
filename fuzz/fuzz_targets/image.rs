// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use lautta_core::preview::{exif, svg};
use lautta_core::thumbs::render_thumbnail;
use lautta_fuzz::app_panic_rules;
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let _ = svg::svg_refusal(data);
        let _ = exif::read_exif(data);
        let orientation = exif::orientation(data);
        if let Some(thumb) = exif::exif_thumbnail(data) {
            let _ = render_thumbnail(&thumb, 64, orientation);
        }
        let _ = render_thumbnail(data, 64, orientation);
    }
);
