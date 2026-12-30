// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]
#![allow(unsafe_code)]

use std::os::raw::{c_char, c_int};

#[repr(align(128))]
struct HybrisTlsGap(#[allow(dead_code)] u8);

thread_local! {
    static HYBRIS_TLS_GAP: HybrisTlsGap = const { HybrisTlsGap(0) };
}

/// # Safety
/// Called by C runtime with process arguments.
#[no_mangle]
#[allow(clippy::similar_names)]
pub unsafe extern "C" fn main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    HYBRIS_TLS_GAP.with(|g| {
        std::hint::black_box(std::ptr::from_ref::<HybrisTlsGap>(g));
    });
    // SAFETY: the C runtime passes the process arguments, which `run` asks for.
    unsafe { lautta_qt::run(argc, argv) }
}
