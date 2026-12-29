// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(unsafe_code)]

use crate::num::Num as _;
use rustix::fs::{
    copy_file_range, fadvise, fstatvfs as rx_fstatvfs, ioctl_ficlone, renameat_with, statvfs as rx_statvfs,
    utimensat, Access, Advice, AtFlags, RenameFlags, StatxFlags, Timespec, Timestamps, CWD, UTIME_OMIT,
};
use rustix::io::Errno;
use std::fs::File;
use std::io;
use std::os::fd::BorrowedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const COPY_CHUNK: usize = 8 << 20;

const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub mode: u32,
    pub size: u64,
    pub uid: u32,
    pub gid: u32,
    pub mtime: SystemTime,
    pub btime: Option<SystemTime>,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
}

impl FileStat {
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    #[must_use]
    pub fn is_file(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }

    #[must_use]
    pub fn is_symlink(&self) -> bool {
        self.mode & S_IFMT == S_IFLNK
    }

    #[must_use]
    pub fn permissions(&self) -> u32 {
        self.mode & 0o7777
    }

    #[must_use]
    pub fn from_metadata(m: &std::fs::Metadata) -> Self {
        Self {
            mode: m.mode(),
            size: m.size(),
            uid: m.uid(),
            gid: m.gid(),
            mtime: timestamp(m.mtime(), u32::try_from(m.mtime_nsec()).unwrap_or(0)),
            btime: m.created().ok(),
            dev: m.dev(),
            ino: m.ino(),
            nlink: m.nlink(),
        }
    }
}

#[must_use]
pub fn later(at: std::time::Instant, by: Duration) -> std::time::Instant {
    at.checked_add(by).unwrap_or(at)
}

pub(crate) fn later_tick(at: tokio::time::Instant, by: Duration) -> tokio::time::Instant {
    at.checked_add(by).unwrap_or(at)
}

#[must_use]
pub fn timestamp(sec: i64, nsec: u32) -> SystemTime {
    let whole = if sec >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(sec.unsigned_abs()))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(sec.unsigned_abs()))
    }
    .unwrap_or(SystemTime::UNIX_EPOCH);
    whole
        .checked_add(Duration::from_nanos(u64::from(nsec)))
        .unwrap_or(whole)
}

pub fn stat(path: &Path, follow: bool) -> io::Result<FileStat> {
    let flags = if follow {
        AtFlags::empty()
    } else {
        AtFlags::SYMLINK_NOFOLLOW
    };
    match rustix::fs::statx(CWD, path, flags, StatxFlags::BASIC_STATS | StatxFlags::BTIME) {
        Ok(sx) => {
            let btime = (sx.stx_mask & StatxFlags::BTIME.bits() != 0)
                .then(|| timestamp(sx.stx_btime.tv_sec, sx.stx_btime.tv_nsec));
            Ok(FileStat {
                mode: u32::from(sx.stx_mode),
                size: sx.stx_size,
                uid: sx.stx_uid,
                gid: sx.stx_gid,
                mtime: timestamp(sx.stx_mtime.tv_sec, sx.stx_mtime.tv_nsec),
                btime,
                dev: (u64::from(sx.stx_dev_major) << 32) | u64::from(sx.stx_dev_minor),
                ino: sx.stx_ino,
                nlink: u64::from(sx.stx_nlink),
            })
        }
        Err(e) if statx_unavailable(e) => {
            let meta = if follow {
                std::fs::metadata(path)?
            } else {
                std::fs::symlink_metadata(path)?
            };
            Ok(FileStat::from_metadata(&meta))
        }
        Err(e) => Err(e.into()),
    }
}

fn statx_unavailable(e: Errno) -> bool {
    e == Errno::NOSYS || e == Errno::PERM || e == Errno::INVAL
}

pub fn sync_tree(path: &Path) -> io::Result<()> {
    let st = stat(path, false)?;
    if st.is_symlink() {
        return Ok(());
    }
    if st.is_dir() {
        for entry in std::fs::read_dir(path)? {
            sync_tree(&entry?.path())?;
        }
    }
    File::open(path)?.sync_all()
}

pub fn sync_entry(path: &Path) -> io::Result<()> {
    sync_tree(path)?;
    match path.parent() {
        Some(parent) => File::open(parent)?.sync_all(),
        None => Ok(()),
    }
}

pub fn same_device(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(stat(a, true)?.dev == stat(b, true)?.dev)
}

#[must_use]
pub fn can_change(dir: &Path) -> bool {
    rustix::fs::access(dir, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[must_use]
pub fn is_flag_unsupported(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(code)
        if [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP].iter().any(|k| k.raw_os_error() == code))
}

pub fn clone_file(dst: &File, src: &File) -> io::Result<()> {
    ioctl_ficlone(dst, src).map_err(Into::into)
}

pub fn copy_range_all(
    src: &File,
    dst: &File,
    progress: &mut dyn FnMut(u64) -> io::Result<()>,
) -> io::Result<u64> {
    let mut total = 0u64;
    loop {
        match copy_file_range(src, None, dst, None, COPY_CHUNK) {
            Ok(0) => return Ok(total),
            Ok(n) => {
                total = total.saturating_add(n as u64);
                progress(total)?;
            }
            Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

pub fn fs_magic(path: &Path) -> io::Result<u64> {
    let st = rustix::fs::statfs(path)?;
    Ok(st.f_type.to_u64() & 0xFFFF_FFFF)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsInfo {
    pub free: u64,
    pub total: u64,
    pub used: u64,
    pub read_only: bool,
    pub name_max: u64,
}

pub fn statvfs(path: &Path) -> io::Result<VfsInfo> {
    Ok(vfs_info(&rx_statvfs(path)?))
}

pub fn fstatvfs(fd: BorrowedFd<'_>) -> io::Result<VfsInfo> {
    Ok(vfs_info(&rx_fstatvfs(fd)?))
}

fn vfs_info(v: &rustix::fs::StatVfs) -> VfsInfo {
    let total = v.f_blocks.saturating_mul(v.f_frsize);
    let free_all = v.f_bfree.saturating_mul(v.f_frsize);
    VfsInfo {
        free: v.f_bavail.saturating_mul(v.f_frsize),
        total,
        used: total.saturating_sub(free_all),
        read_only: v.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY),
        name_max: v.f_namemax,
    }
}

pub fn set_mtime(path: &Path, mtime: SystemTime) -> io::Result<()> {
    let (sec, nsec) = match mtime.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => (
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            i64::from(d.subsec_nanos()),
        ),
        Err(e) => {
            let d = e.duration();
            let whole = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            match d.subsec_nanos() {
                0 => (whole.saturating_neg(), 0),
                n => (
                    whole.saturating_neg().saturating_sub(1),
                    1_000_000_000_i64.saturating_sub(i64::from(n)),
                ),
            }
        }
    };
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        last_modification: Timespec {
            tv_sec: sec,
            tv_nsec: nsec,
        },
    };
    utimensat(CWD, path, &times, AtFlags::empty()).map_err(Into::into)
}

pub fn advise_willneed(file: &File, offset: u64, len: u64) {
    fadvise(file, offset, std::num::NonZeroU64::new(len), Advice::WillNeed).ok();
}

#[must_use]
pub fn effective_ids() -> (u32, u32) {
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

pub struct InstalledBuild {
    stamp: PathBuf,
    at_start: Option<Vec<u8>>,
}

crate::opaque_debug!(InstalledBuild);

impl InstalledBuild {
    pub fn note(stamp: impl Into<PathBuf>) -> Self {
        let stamp = stamp.into();
        let at_start = std::fs::read(&stamp).ok();
        Self { stamp, at_start }
    }

    #[must_use]
    pub fn replaced(&self) -> bool {
        self.at_start.is_some() && std::fs::read(&self.stamp).ok() != self.at_start
    }
}

pub fn cap_malloc_arenas(arenas: i32) -> io::Result<()> {
    // SAFETY: `mallopt` takes plain integers.
    let ok = unsafe { libc::mallopt(libc::M_ARENA_MAX, arenas) };
    if ok == 1 {
        Ok(())
    } else {
        Err(io::Error::other("glibc refused M_ARENA_MAX"))
    }
}

pub fn trim_heap() {
    // SAFETY: `malloc_trim` takes a plain integer and may be called from any thread.
    unsafe { libc::malloc_trim(0) };
}

pub fn readable_fd(fd: std::os::fd::OwnedFd) -> io::Result<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>> {
    // SAFETY: `OwnedFd` keeps one descriptor open for as long as the `AsyncFd` owns it.
    unsafe { tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE) }
        .map_err(io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn only_a_different_build_replaces_the_running_one() {
        let d = tmp();
        let stamp = d.path().join("build");
        let install = |build: &str| {
            let new = d.path().join("new");
            std::fs::write(&new, build).unwrap();
            std::fs::rename(new, &stamp).unwrap();
        };
        install("one");
        let running = InstalledBuild::note(&stamp);
        assert!(!running.replaced());
        install("one");
        assert!(!running.replaced(), "the same build again");
        install("two");
        assert!(running.replaced());
        assert!(!InstalledBuild::note(&stamp).replaced(), "opened again");
        std::fs::remove_file(&stamp).unwrap();
        assert!(running.replaced(), "a build without the file");
    }

    #[test]
    fn a_program_that_was_not_installed_is_not_replaced() {
        let d = tmp();
        let running = InstalledBuild::note(d.path().join("build"));
        assert!(!running.replaced());
    }

    #[test]
    fn noreplace_refuses_existing_destination() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        let err = rename_noreplace(&a, &b).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&a).unwrap(), b"A");
        assert_eq!(std::fs::read(&b).unwrap(), b"B");
    }

    #[test]
    fn noreplace_moves_when_free() {
        let d = tmp();
        let (a, c) = (d.path().join("a"), d.path().join("c"));
        std::fs::write(&a, "A").unwrap();
        rename_noreplace(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&c).unwrap(), b"A");
    }

    #[test]
    fn noreplace_handles_non_utf8_names() {
        let d = tmp();
        let a = d.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        let b = d.path().join(std::ffi::OsStr::from_bytes(b"\xff\xfe"));
        std::fs::write(&a, "x").unwrap();
        rename_noreplace(&a, &b).unwrap();
        assert!(b.exists() && !a.exists());
    }

    #[test]
    fn flag_unsupported_classification() {
        let e = io::Error::from_raw_os_error(Errno::INVAL.raw_os_error());
        assert!(is_flag_unsupported(&e));
        let e = io::Error::from_raw_os_error(Errno::OPNOTSUPP.raw_os_error());
        assert!(is_flag_unsupported(&e));
        let e = io::Error::from_raw_os_error(Errno::EXIST.raw_os_error());
        assert!(!is_flag_unsupported(&e));
        assert!(!is_flag_unsupported(&io::Error::other("x")));
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn clone_either_works_or_reports_unsupported() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, "reflink me").unwrap();
        let src = File::open(&a).unwrap();
        let dst = File::create(&b).unwrap();
        match clone_file(&dst, &src) {
            Ok(()) => assert_eq!(std::fs::read(&b).unwrap(), b"reflink me"),
            Err(e) => {
                assert!(
                    matches!(e.raw_os_error(), Some(c) if [
                        Errno::OPNOTSUPP, Errno::XDEV, Errno::INVAL, Errno::NOTTY, Errno::NOSYS, Errno::BADF
                    ].iter().any(|k| k.raw_os_error() == c)),
                    "unexpected error {e}"
                );
                assert_eq!(std::fs::read(&b).unwrap(), b"");
            }
        }
    }

    #[test]
    fn copy_range_copies_everything_from_the_current_position() {
        let d = tmp();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&a, &data).unwrap();
        let mut src = File::open(&a).unwrap();
        src.seek(SeekFrom::Start(1000)).unwrap();
        let dst = File::create(&b).unwrap();
        let mut last = 0;
        let n = copy_range_all(&src, &dst, &mut |t| {
            last = t;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 299_000);
        assert_eq!(last, 299_000);
        assert_eq!(std::fs::read(&b).unwrap(), &data[1000..]);
    }

    #[test]
    fn copy_range_rejects_directories() {
        let d = tmp();
        let src = File::open(d.path()).unwrap();
        let dst = File::create(d.path().join("o")).unwrap();
        copy_range_all(&src, &dst, &mut |_| Ok(())).unwrap_err();
    }

    #[test]
    fn stat_reports_type_size_and_times() {
        let d = tmp();
        let f = d.path().join("f");
        std::fs::write(&f, "12345").unwrap();
        let st = stat(&f, true).unwrap();
        assert!(st.is_file() && !st.is_dir() && !st.is_symlink());
        assert_eq!(st.size, 5);
        assert!(st.nlink >= 1);
        let age = SystemTime::now().duration_since(st.mtime).unwrap_or_default();
        assert!(age < Duration::from_mins(1));
        assert!(stat(d.path(), true).unwrap().is_dir());
        assert_eq!(st.btime, std::fs::metadata(&f).unwrap().created().ok());
    }

    #[test]
    fn stat_follow_selects_link_or_target() {
        let d = tmp();
        let f = d.path().join("f");
        let l = d.path().join("l");
        std::fs::write(f, "123456789").unwrap();
        std::os::unix::fs::symlink("f", &l).unwrap();
        let lst = stat(&l, false).unwrap();
        assert!(lst.is_symlink());
        assert_eq!(lst.size, 1);
        let fst = stat(&l, true).unwrap();
        assert!(fst.is_file());
        assert_eq!(fst.size, 9);
        std::os::unix::fs::symlink("nowhere", d.path().join("dangling")).unwrap();
        assert_eq!(
            stat(&d.path().join("dangling"), true).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(stat(&d.path().join("dangling"), false).unwrap().is_symlink());
    }

    #[test]
    fn stat_matches_metadata_fallback() {
        let d = tmp();
        let f = d.path().join("f");
        std::fs::write(&f, "abc").unwrap();
        let a = stat(&f, true).unwrap();
        let b = FileStat::from_metadata(&std::fs::metadata(&f).unwrap());
        assert_eq!(a.mode, b.mode);
        assert_eq!(a.size, b.size);
        assert_eq!(a.uid, b.uid);
        assert_eq!(a.mtime, b.mtime);
        assert_eq!(a.permissions(), b.permissions());
    }

    #[test]
    fn stat_gives_no_birth_time_where_the_file_system_keeps_none() {
        assert_eq!(stat(Path::new("/proc/self/stat"), true).unwrap().btime, None);
    }

    #[test]
    fn stat_device_carries_major_and_minor() {
        let d = tmp();
        let raw = std::fs::metadata(d.path()).unwrap().dev();
        let (major, minor) = (rustix::fs::major(raw), rustix::fs::minor(raw));
        assert_eq!(
            stat(d.path(), true).unwrap().dev,
            (u64::from(major) << 32) | u64::from(minor)
        );
    }

    #[test]
    fn stat_falls_back_to_std_when_statx_calls_the_request_invalid() {
        let err = stat(Path::new("a\0b"), true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(err.raw_os_error(), None);
    }

    #[test]
    fn stat_handles_non_utf8_path() {
        let d = tmp();
        let f = d.path().join(std::ffi::OsStr::from_bytes(b"\xc3\x28"));
        std::fs::write(&f, "x").unwrap();
        assert_eq!(stat(&f, true).unwrap().size, 1);
    }

    #[test]
    fn timestamp_at_the_limits_does_not_overflow() {
        let top = SystemTime::UNIX_EPOCH + Duration::from_secs(i64::MAX.unsigned_abs());
        assert_eq!(timestamp(i64::MAX, u32::MAX), top);
        let bottom = SystemTime::UNIX_EPOCH - Duration::from_secs(i64::MIN.unsigned_abs());
        assert_eq!(timestamp(i64::MIN, 5), bottom + Duration::from_nanos(5));
    }

    #[test]
    fn timestamp_handles_negative_seconds() {
        let t = timestamp(-10, 500_000_000);
        assert_eq!(
            SystemTime::UNIX_EPOCH.duration_since(t).unwrap(),
            Duration::from_millis(9500)
        );
        let t = timestamp(10, 5);
        assert_eq!(
            t.duration_since(SystemTime::UNIX_EPOCH).unwrap(),
            Duration::new(10, 5)
        );
    }

    #[test]
    fn fs_magic_of_temp_dir_is_known() {
        let d = tmp();
        let magic = fs_magic(d.path()).unwrap();
        assert_ne!(magic, 0);
        assert_eq!(
            fs_magic(&d.path().join("nope")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn fs_magic_names_procfs() {
        assert_eq!(fs_magic(Path::new("/proc")).unwrap(), 0x9fa0);
    }

    #[test]
    fn statvfs_is_consistent() {
        let d = tmp();
        let v = statvfs(d.path()).unwrap();
        assert!(v.total > 0);
        assert!(v.free <= v.total);
        assert!(v.used <= v.total);
        assert!(!v.read_only);
        assert!(v.name_max >= 100);
        let f = File::create(d.path().join("f")).unwrap();
        let by_fd = fstatvfs(std::os::fd::AsFd::as_fd(&f)).unwrap();
        assert_eq!((by_fd.total, by_fd.name_max), (v.total, v.name_max));
    }

    #[test]
    fn set_mtime_round_trips_including_before_epoch() {
        let d = tmp();
        let f = d.path().join("f");
        std::fs::write(&f, "x").unwrap();
        let t = SystemTime::UNIX_EPOCH + Duration::new(1_600_000_000, 123_000_000);
        set_mtime(&f, t).unwrap();
        assert_eq!(stat(&f, true).unwrap().mtime, t);
        let old = SystemTime::UNIX_EPOCH - Duration::new(86_400, 250_000_000);
        set_mtime(&f, old).unwrap();
        assert_eq!(stat(&f, true).unwrap().mtime, old);
        let whole = SystemTime::UNIX_EPOCH - Duration::from_hours(24);
        set_mtime(&f, whole).unwrap();
        assert_eq!(stat(&f, true).unwrap().mtime, whole);
        assert_eq!(
            set_mtime(&d.path().join("missing"), t).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn set_mtime_leaves_content_alone() {
        let d = tmp();
        let f = d.path().join("f");
        std::fs::write(&f, "keep").unwrap();
        set_mtime(&f, SystemTime::UNIX_EPOCH + Duration::from_secs(5)).unwrap();
        let mut s = String::new();
        File::open(&f).unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "keep");
    }

    #[test]
    fn same_device_for_siblings() {
        let d = tmp();
        let f = d.path().join("f");
        std::fs::write(&f, "x").unwrap();
        assert!(same_device(&f, d.path()).unwrap());
        same_device(&f, &d.path().join("missing")).unwrap_err();
    }

    #[test]
    fn can_change_needs_write_and_search_permission() {
        let d = tmp();
        assert!(can_change(d.path()));
        assert!(!can_change(&d.path().join("missing")));
        let locked = d.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(can_change(&locked), effective_ids().0 == 0);
    }

    #[test]
    fn effective_ids_match_metadata_of_new_file() {
        let d = tmp();
        let f = d.path().join("f");
        let mut h = File::create(&f).unwrap();
        h.write_all(b"x").unwrap();
        let (uid, _gid) = effective_ids();
        assert_eq!(stat(&f, true).unwrap().uid, uid);
    }
}
