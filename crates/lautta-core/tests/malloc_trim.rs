// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(unsafe_code)]

const SMALL: usize = 16 << 10;
const FREED: usize = 64 << 20;

fn resident_bytes() -> usize {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: usize = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
    // SAFETY: `sysconf` takes a plain integer.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages * usize::try_from(page).unwrap()
}

#[test]
fn trimming_hands_freed_heap_pages_back() {
    let blocks: Vec<Vec<u8>> = (0..FREED / SMALL).map(|_| vec![7_u8; SMALL]).collect();
    let keeps_top = Box::new([7_u8; 64]);
    drop(blocks);
    let before = resident_bytes();
    lautta_core::sys::trim_heap();
    let after = resident_bytes();
    assert_eq!(keeps_top.len(), 64);
    assert!(before.saturating_sub(after) >= FREED / 2, "{before} -> {after}");
}
