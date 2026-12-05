// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use lautta_core::thumbs::render_thumbnail;
use lautta_core::thumbs_embedded::{
    embedded_thumbnail, epub_cover_path, epub_package_path, office_thumbnail_path, psd_bytes_needed,
    psd_thumbnail, EmbeddedPreview,
};
use lautta_fuzz::{app_panic_rules, one_file, runtime};
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let _ = psd_bytes_needed(data);
        if let Some(jpeg) = psd_thumbnail(data) {
            let _ = render_thumbnail(&jpeg, 64, 1);
        }
        let _ = epub_package_path(data);
        let _ = epub_cover_path(data, "OEBPS/content.opf");
        let _ = office_thumbnail_path(data);
        let (provider, path) = one_file("a.psd", data);
        let dir = std::env::temp_dir().join("lautta-fuzz-embedded");
        let _ = runtime().block_on(embedded_thumbnail(provider, &path, EmbeddedPreview::Photoshop, 64, dir));
    }
);
