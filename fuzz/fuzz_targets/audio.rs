// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use std::io::Cursor;

use lautta_core::preview::audio::{read_audio, RangeReader, READ_BUDGET};
use lautta_fuzz::app_panic_rules;
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let _ = read_audio(Cursor::new(data), true);
        let claimed = data.len() as u64 + u64::from(data.first().copied().unwrap_or(0)) * 1000;
        let short = RangeReader::new(claimed, READ_BUDGET, |off, max| {
            let start = usize::try_from(off).unwrap_or(usize::MAX).min(data.len());
            Ok(data[start..start.saturating_add(max).min(data.len())].to_vec())
        });
        let _ = read_audio(short, true);
    }
);
