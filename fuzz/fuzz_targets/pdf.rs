// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use lautta_core::thumbs_pdf::first_page;
use lautta_fuzz::app_panic_rules;
use lautta_pdf::PdfDocument;
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let _ = first_page(data.to_vec(), 64);
        let Ok(doc) = PdfDocument::open(data.to_vec()) else {
            return;
        };
        let _ = doc.outline();
        if doc.page_count() > 0 {
            let _ = doc.render(0, 96);
            let _ = doc.search_page(0, "e");
            let _ = doc.links(0);
        }
    }
);
