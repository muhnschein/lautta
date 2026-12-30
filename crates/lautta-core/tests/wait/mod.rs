// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(dead_code)]
#![allow(clippy::arithmetic_side_effects)]

use std::time::{Duration, Instant};

const HANG_GUARD: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(5);

pub async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + HANG_GUARD;
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(POLL).await;
    }
}

#[allow(clippy::disallowed_methods)]
pub fn eventually_blocking(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + HANG_GUARD;
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}
