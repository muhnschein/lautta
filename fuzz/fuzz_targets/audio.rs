// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use std::io::Cursor;

use lautta_core::preview::audio::read_audio;
use lautta_fuzz::app_panic_rules;
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let _ = read_audio(Cursor::new(data), true);
    }
);
