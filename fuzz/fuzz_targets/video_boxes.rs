// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use lautta_core::preview::boxes::nested_too_deeply;
use lautta_core::provider::{Lane, Provider};
use lautta_fuzz::{app_panic_rules, one_file, runtime};
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let (mem, path) = one_file("a.mp4", data);
        runtime().block_on(async {
            if let Ok(handle) = mem.open_read(&path, Lane::Interactive).await {
                let _ = nested_too_deeply(handle.as_ref()).await;
            }
        });
    }
);
