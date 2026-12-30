// SPDX-License-Identifier: LGPL-2.1-or-later

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};

thread_local! {
    static CATCHING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panicked;

pub fn catch<T>(work: impl FnOnce() -> T) -> Result<T, Panicked> {
    let outer = CATCHING.replace(true);
    let done = catch_unwind(AssertUnwindSafe(work));
    CATCHING.set(outer);
    done.map_err(|_cause| Panicked)
}

pub fn abort_outside_catch() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        report(info);
        if !CATCHING.get() {
            std::process::abort();
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_that_returns_gives_its_value() {
        assert_eq!(catch(|| 42), Ok(42));
        assert!(!CATCHING.get(), "outside again");
    }

    #[test]
    fn a_panic_ends_in_the_catch() {
        let caught = catch(|| -> u8 { panic!("render") });
        assert_eq!(caught, Err(Panicked));
        assert!(!CATCHING.get(), "outside again after a panic too");
    }

    #[test]
    fn the_work_runs_marked_as_caught_and_nesting_keeps_the_mark() {
        let inside = catch(|| {
            let inner = catch(|| CATCHING.get());
            (inner, CATCHING.get())
        });
        assert_eq!(
            inside,
            Ok((Ok(true), true)),
            "an inner catch leaves the outer one marked"
        );
    }

    #[test]
    fn the_mark_is_per_thread() {
        let other = catch(|| std::thread::spawn(|| CATCHING.get()).join().unwrap());
        assert_eq!(other, Ok(false), "a thread started inside is not caught");
    }
}
