// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(unsafe_code)]

use std::sync::{Arc, Barrier};

const THREADS: usize = 8;
const BLOCK: usize = 1 << 16;

fn arenas() -> usize {
    let mut buffer: *mut libc::c_char = std::ptr::null_mut();
    let mut length: libc::size_t = 0;
    let stream = unsafe { libc::open_memstream(&raw mut buffer, &raw mut length) };
    assert!(!stream.is_null());
    assert_eq!(unsafe { libc::malloc_info(0, stream) }, 0);
    assert_eq!(unsafe { libc::fclose(stream) }, 0);
    let text = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), length) })
        .into_owned();
    unsafe { libc::free(buffer.cast()) };
    text.matches("<heap nr=").count()
}

#[test]
fn capped_arenas_stay_capped_while_eight_threads_allocate() {
    lautta_core::sys::cap_malloc_arenas(2).unwrap();
    let before = arenas();
    let barrier = Arc::new(Barrier::new(THREADS));
    let threads: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let block = vec![7_u8; BLOCK];
                barrier.wait();
                block.len()
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().unwrap(), BLOCK);
    }
    assert!(before <= 2, "{before}");
    assert!(arenas() <= 2, "{}", arenas());
}
