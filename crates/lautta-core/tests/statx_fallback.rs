// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

fn statement(code: u32, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: u16::try_from(code).unwrap(),
        jt,
        jf,
        k,
    }
}

fn fail_statx_on_this_thread(errno: i32) {
    let errno = u32::try_from(errno).unwrap();
    let statx = u32::try_from(libc::SYS_statx).unwrap();
    let mut program = [
        statement(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0),
        statement(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, statx, 0, 1),
        statement(libc::BPF_RET | libc::BPF_K, libc::SECCOMP_RET_ERRNO | errno, 0, 0),
        statement(libc::BPF_RET | libc::BPF_K, libc::SECCOMP_RET_ALLOW, 0, 0),
    ];
    let filter = libc::sock_fprog {
        len: u16::try_from(program.len()).unwrap(),
        filter: program.as_mut_ptr(),
    };
    // SAFETY: `prctl` gets plain integers.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }, 0);
    assert_eq!(
        // SAFETY: `filter` points to a filter that outlives the call.
        unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &raw const filter) },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
}

#[allow(clippy::unwrap_in_result)]
fn stat_without_statx(errno: i32, path: &Path) -> std::io::Result<lautta_core::sys::FileStat> {
    let path = path.to_owned();
    std::thread::spawn(move || {
        fail_statx_on_this_thread(errno);
        lautta_core::sys::stat(&path, true)
    })
    .join()
    .unwrap()
}

fn statx_is_refused_on_that_thread(errno: i32) -> bool {
    std::thread::spawn(move || {
        fail_statx_on_this_thread(errno);
        rustix::fs::statx(
            rustix::fs::CWD,
            "/",
            rustix::fs::AtFlags::empty(),
            rustix::fs::StatxFlags::BASIC_STATS,
        )
        .err()
            == Some(rustix::io::Errno::from_raw_os_error(errno))
    })
    .join()
    .unwrap()
}

#[test]
fn stat_works_where_the_kernel_has_no_statx() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f");
    std::fs::write(&file, "12345").unwrap();
    assert!(statx_is_refused_on_that_thread(libc::ENOSYS));
    let st = stat_without_statx(libc::ENOSYS, &file).unwrap();
    assert!(st.is_file());
    assert_eq!(st.size, 5);
}
