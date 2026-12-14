// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use lautta_core::preview::markdown::{self, Style};
use lautta_core::preview::text;
use lautta_core::thumbs_text::thumb_text;
use lautta_core::vpath::VPath;
use lautta_fuzz::app_panic_rules;
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let _ = thumb_text(data);
        let doc = text::analyze(data);
        let _ = markdown::render(&doc.text, &Style::default());
        let _ = markdown::render_prose(&doc.text);
        if let Ok(here) = VPath::parse(b"a/b/readme.md") {
            let _ = markdown::link_target(&here, &doc.text);
        }
    }
);
