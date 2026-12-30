// SPDX-License-Identifier: LGPL-2.1-or-later

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn monotonic_ms(&self) -> i64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        crate::entry::system_time_to_ms(std::time::SystemTime::now())
    }

    fn monotonic_ms(&self) -> i64 {
        static START: OnceLock<Instant> = OnceLock::new();
        let since = START.get_or_init(Instant::now).elapsed().as_millis();
        i64::try_from(since).unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Default)]
pub struct ManualClock {
    now: AtomicI64,
    monotonic: AtomicI64,
}

impl ManualClock {
    #[must_use]
    pub fn new(start_ms: i64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(start_ms),
            monotonic: AtomicI64::new(0),
        })
    }

    pub fn set(&self, ms: i64) {
        self.now.store(ms, Ordering::SeqCst);
    }

    pub fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
        self.monotonic.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn monotonic_ms(&self) -> i64 {
        self.monotonic.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_moves_only_when_told() {
        let c = ManualClock::new(100);
        assert_eq!(c.now_ms(), 100);
        c.advance(50);
        assert_eq!(c.now_ms(), 150);
        c.set(7);
        assert_eq!(c.now_ms(), 7);
    }

    #[test]
    fn setting_the_manual_wall_clock_leaves_its_monotonic_time() {
        let c = ManualClock::new(100);
        c.advance(50);
        assert_eq!(c.monotonic_ms(), 50);
        c.set(-1_000);
        assert_eq!(c.monotonic_ms(), 50);
        c.advance(5);
        assert_eq!((c.now_ms(), c.monotonic_ms()), (-995, 55));
    }

    #[test]
    fn system_monotonic_time_moves_on() {
        let start = SystemClock.monotonic_ms();
        let guard = Instant::now() + std::time::Duration::from_secs(5);
        while SystemClock.monotonic_ms() <= start {
            assert!(Instant::now() < guard, "monotonic time stood still at {start}");
            std::hint::spin_loop();
        }
    }

    #[test]
    fn system_clock_is_recent() {
        assert!(SystemClock.now_ms() > 1_600_000_000_000);
    }
}
