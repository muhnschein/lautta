// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::trash::remove_tree;
use std::collections::HashSet;
use std::fs::DirEntry;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

const COPY_PREFIX: &[u8] = b".lautta-copy-";
const CASE_PREFIX: &[u8] = b".lautta-case-";
const RESTORE_PREFIX: &[u8] = b".lautta-restore-";
const OLD_PREFIX: &[u8] = b".lautta-tmp-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leftover {
    Copy,
    Case,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Ours(Leftover, Run),
    Old(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    pid: u32,
    start: u64,
}

fn this_run() -> Option<Run> {
    static RUN: OnceLock<Option<Run>> = OnceLock::new();
    *RUN.get_or_init(|| {
        let pid = std::process::id();
        Some(Run {
            pid,
            start: start_of(pid)?,
        })
    })
}

fn start_of(pid: u32) -> Option<u64> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.iter().rposition(|b| *b == b')')?;
    let rest = std::str::from_utf8(stat.get(close.saturating_add(1)..).unwrap_or_default()).ok()?;
    rest.split_ascii_whitespace().nth(19)?.parse().ok()
}

pub(super) fn sibling(path: &Path, kind: Leftover) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let prefix = match kind {
        Leftover::Copy => COPY_PREFIX,
        Leftover::Case => CASE_PREFIX,
        Leftover::Restore => RESTORE_PREFIX,
    };
    let run = this_run().unwrap_or_else(|| Run {
        pid: std::process::id(),
        start: 0,
    });
    let mut name = prefix.to_vec();
    name.extend_from_slice(format!("{}-{}-{n}", run.pid, run.start).as_bytes());
    path.with_file_name(std::ffi::OsStr::from_bytes(&name))
}

pub(super) fn is_leftover_name(name: &[u8]) -> bool {
    parse(name).is_some()
}

pub(super) fn sweep_once(dir: &Path, case_insensitive: bool) {
    static SWEPT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
    let first = SWEPT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashSet::new)
        .insert(dir.to_owned());
    if let (true, Some(run)) = (first, this_run()) {
        let case_insensitive = case_insensitive || super::fs_kind(dir).case_insensitive();
        sweep(dir, case_insensitive, run, &own_name());
    }
}

fn own_name() -> Vec<u8> {
    std::fs::read("/proc/self/comm").unwrap_or_default()
}

fn sweep(dir: &Path, case_insensitive: bool, run: Run, own: &[u8]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(found) = parse(entry.file_name().as_bytes()) else {
            continue;
        };
        if let Err(e) = settle(&entry, dir, found, case_insensitive, run, own) {
            log::debug!("leftover stays: {e}");
        }
    }
}

fn settle(
    entry: &DirEntry,
    dir: &Path,
    found: Found,
    case_insensitive: bool,
    run: Run,
    own: &[u8],
) -> std::io::Result<()> {
    let kind = entry.file_type()?;
    let plain = kind.is_file() || kind.is_symlink();
    match found {
        Found::Ours(_, of) if of == run || runs(of) => Ok(()),
        Found::Ours(Leftover::Copy, _) if plain => std::fs::remove_file(entry.path()), // NOSONAR
        Found::Ours(Leftover::Restore, _) => remove_tree(&entry.path()).map_err(std::io::Error::other),
        Found::Ours(Leftover::Case, _) if kind.is_dir() => restore(&entry.path(), dir),
        Found::Old(pid) if plain && !case_insensitive && !runs_old(pid, own) => {
            std::fs::remove_file(entry.path()) // NOSONAR
        }
        _ => Ok(()),
    }
}

fn parse(name: &[u8]) -> Option<Found> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = name.strip_prefix(OLD_PREFIX) {
        let (pid, n) = std::str::from_utf8(rest).ok()?.split_once('-')?;
        return (digits(pid) && digits(n))
            .then(|| pid.parse().ok())
            .flatten()
            .map(Found::Old);
    }
    let (kind, rest) = [
        (Leftover::Copy, COPY_PREFIX),
        (Leftover::Case, CASE_PREFIX),
        (Leftover::Restore, RESTORE_PREFIX),
    ]
    .into_iter()
    .find_map(|(kind, prefix)| name.strip_prefix(prefix).map(|rest| (kind, rest)))?;
    let parts: Vec<&str> = std::str::from_utf8(rest).ok()?.split('-').collect();
    let [pid, start, n] = parts.as_slice() else {
        return None;
    };
    if !(digits(pid) && digits(start) && digits(n)) {
        return None;
    }
    let run = Run {
        pid: pid.parse().ok()?,
        start: start.parse().ok()?,
    };
    Some(Found::Ours(kind, run))
}

fn runs(of: Run) -> bool {
    match std::fs::read(format!("/proc/{}/stat", of.pid)) {
        Ok(_) => start_of(of.pid) == Some(of.start),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

fn runs_old(pid: u32, own: &[u8]) -> bool {
    if pid == std::process::id() {
        return false;
    }
    match std::fs::read(format!("/proc/{pid}/comm")) {
        Ok(theirs) => theirs == own,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

fn restore(temp: &Path, dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(temp)?.flatten() {
        let back = dir.join(entry.file_name());
        if let Err(e) = super::rename_noreplace_compat(&entry.path(), &back) {
            log::debug!("leftover stays: {e}");
        }
    }
    std::fs::remove_dir(temp) // NOSONAR
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::num::Num as _;

    const GONE: u32 = 4_194_305;

    struct Child(std::process::Child);

    impl Child {
        fn start() -> Self {
            Self(std::process::Command::new("sleep").arg("600").spawn().unwrap())
        }

        fn run(&self) -> Run {
            let pid = self.0.id();
            Run {
                pid,
                start: start_of(pid).unwrap(),
            }
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }

    fn name_of(kind: &str, run: Run, n: u32) -> String {
        format!(".lautta-{kind}-{}-{}-{n}", run.pid, run.start)
    }

    fn left(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn me() -> Run {
        this_run().unwrap()
    }

    fn ticks_since_boot() -> u64 {
        let uptime = std::fs::read_to_string("/proc/uptime").unwrap();
        let secs: f64 = uptime.split_whitespace().next().unwrap().parse().unwrap();
        (secs.to_u64() + 1) * 100
    }

    #[test]
    fn this_run_is_this_process_at_its_start() {
        let run = me();
        assert_eq!(run.pid, std::process::id());
        assert!(run.start > 0);
        assert!(run.start <= ticks_since_boot());
        let child = Child::start();
        let later = child.run();
        assert!(later.start >= run.start);
        assert!(later.start <= ticks_since_boot());
    }

    #[test]
    fn leftover_names_are_told_apart() {
        let run = Run { pid: 42, start: 900 };
        assert_eq!(
            parse(b".lautta-copy-42-900-7"),
            Some(Found::Ours(Leftover::Copy, run))
        );
        assert_eq!(
            parse(b".lautta-case-42-900-0"),
            Some(Found::Ours(Leftover::Case, run))
        );
        assert_eq!(parse(b".lautta-tmp-42-7"), Some(Found::Old(42)));
        for name in [
            &b".lautta-copy-42-7"[..],
            b".lautta-copy-42-9-7-1",
            b".lautta-copy-x-9-7",
            b".lautta-case-1-2-",
            b".lautta-tmp-42",
            b".lautta-tmp--1",
            b".lautta-tmp-1-2x",
            b"lautta-tmp-1-2",
            b".photo.lautta-1234abcd.partial",
        ] {
            assert_eq!(parse(name), None, "{}", String::from_utf8_lossy(name));
            assert!(!is_leftover_name(name));
        }
        assert!(is_leftover_name(b".lautta-tmp-42-7"));
        let made = sibling(Path::new("/r/a.txt"), Leftover::Copy);
        assert_eq!(made.parent(), Some(Path::new("/r")));
        assert_eq!(
            parse(made.file_name().unwrap().as_bytes()),
            Some(Found::Ours(Leftover::Copy, me()))
        );
        let case = sibling(Path::new("/r/a.txt"), Leftover::Case);
        assert_eq!(
            parse(case.file_name().unwrap().as_bytes()),
            Some(Found::Ours(Leftover::Case, me()))
        );
        assert_ne!(sibling(Path::new("/r/a.txt"), Leftover::Copy), made);
    }

    #[test]
    fn copies_left_by_runs_that_are_gone_are_swept() {
        let d = tempfile::tempdir().unwrap();
        let child = Child::start();
        let earlier = Run {
            pid: me().pid,
            start: me().start - 1,
        };
        let reused = Run {
            pid: child.run().pid,
            start: child.run().start + 1,
        };
        let names = [
            name_of("copy", me(), 0),
            name_of("copy", child.run(), 0),
            name_of("copy", earlier, 0),
            name_of("copy", reused, 0),
            name_of("copy", Run { pid: GONE, start: 5 }, 0),
            "keep.txt".to_owned(),
        ];
        for name in &names {
            std::fs::write(d.path().join(name), b"x").unwrap();
        }
        sweep(d.path(), false, me(), &own_name());
        let mut want = vec![names[0].clone(), names[1].clone(), "keep.txt".to_owned()];
        want.sort();
        assert_eq!(
            left(d.path()),
            want,
            "only this run's and a running process's stay"
        );
    }

    #[test]
    fn copies_of_older_versions_go_only_where_names_keep_their_case() {
        let d = tempfile::tempdir().unwrap();
        let child = Child::start();
        let old = format!(".lautta-tmp-{GONE}-0");
        let running = format!(".lautta-tmp-{}-0", child.run().pid);
        let folder = format!(".lautta-tmp-{GONE}-1");
        std::fs::write(d.path().join(&old), b"x").unwrap();
        std::fs::write(d.path().join(&running), b"x").unwrap();
        std::fs::create_dir(d.path().join(&folder)).unwrap();
        sweep(d.path(), true, me(), &own_name());
        assert_eq!(
            left(d.path()).len(),
            3,
            "a FAT card may hold a file an older rename hid"
        );
        let sleeping = std::fs::read(format!("/proc/{}/comm", child.run().pid)).unwrap();
        sweep(d.path(), false, me(), &sleeping);
        let mut both = vec![folder.clone(), running];
        both.sort();
        assert_eq!(left(d.path()), both);
        sweep(d.path(), false, me(), &own_name());
        assert_eq!(left(d.path()), [folder], "another program's pid is no Lautta");
    }

    #[test]
    fn a_copy_of_an_older_version_that_had_this_run_s_pid_is_swept() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join(format!(".lautta-tmp-{}-0", std::process::id()));
        std::fs::write(&old, b"x").unwrap();
        sweep(d.path(), false, me(), &own_name());
        assert!(!old.exists(), "this run never names a copy the old way");
    }

    #[test]
    fn a_file_left_in_a_case_rename_comes_back_under_its_old_name() {
        let d = tempfile::tempdir().unwrap();
        let gone = Run { pid: GONE, start: 5 };
        let temp = d.path().join(name_of("case", gone, 0));
        std::fs::create_dir(&temp).unwrap();
        std::fs::write(temp.join("photo.jpg"), b"data").unwrap();
        let held = d.path().join(name_of("case", gone, 1));
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join("taken.txt"), b"old").unwrap();
        std::fs::write(d.path().join("taken.txt"), b"new").unwrap();
        let mine = d.path().join(name_of("case", me(), 0));
        std::fs::create_dir(&mine).unwrap();
        std::fs::write(mine.join("busy.txt"), b"x").unwrap();
        sweep(d.path(), true, me(), &own_name());
        assert_eq!(std::fs::read(d.path().join("photo.jpg")).unwrap(), b"data");
        assert!(!temp.exists());
        assert_eq!(std::fs::read(d.path().join("taken.txt")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(held.join("taken.txt")).unwrap(),
            b"old",
            "never overwrites"
        );
        assert!(
            mine.join("busy.txt").exists(),
            "a rename of this run is left alone"
        );
    }

    #[test]
    fn links_with_leftover_names_are_never_followed() {
        let d = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("mine.txt"), b"x").unwrap();
        let gone = Run { pid: GONE, start: 5 };
        let case = d.path().join(name_of("case", gone, 0));
        std::os::unix::fs::symlink(elsewhere.path(), &case).unwrap();
        let copy = d.path().join(name_of("copy", gone, 1));
        std::fs::create_dir(&copy).unwrap();
        sweep(d.path(), false, me(), &own_name());
        assert!(elsewhere.path().join("mine.txt").exists());
        assert!(!d.path().join("mine.txt").exists());
        assert!(case.symlink_metadata().is_ok() && copy.is_dir());
    }

    fn uptime_ticks() -> u64 {
        let uptime = std::fs::read_to_string("/proc/uptime").unwrap();
        let secs: f64 = uptime.split_whitespace().next().unwrap().parse().unwrap();
        (secs * 100.0).to_u64()
    }

    #[test]
    fn a_process_started_now_has_a_start_time_of_now() {
        let before = uptime_ticks();
        let child = Child::start();
        assert!(child.run().start + 1 >= before);
        assert!(child.run().start <= ticks_since_boot());
    }

    #[test]
    fn only_files_and_links_with_copy_names_are_swept() {
        let d = tempfile::tempdir().unwrap();
        let gone = Run { pid: GONE, start: 5 };
        let pipe = d.path().join(name_of("copy", gone, 0));
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &pipe,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        sweep(d.path(), false, me(), &own_name());
        pipe.symlink_metadata().unwrap();
    }

    #[test]
    fn a_folder_said_to_ignore_case_keeps_copies_of_older_versions() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join(format!(".lautta-tmp-{GONE}-0"));
        std::fs::write(&old, b"x").unwrap();
        sweep_once(d.path(), true);
        assert!(old.exists());
    }

    #[test]
    fn a_copy_of_an_older_version_stays_while_a_lautta_of_that_pid_runs() {
        use std::os::unix::process::CommandExt;
        let d = tempfile::tempdir().unwrap();
        let own = own_name();
        let name = std::str::from_utf8(&own).unwrap().trim_end();
        assert!(!name.is_empty());
        let sleep = which_sleep();
        let alias = d.path().join(name);
        std::os::unix::fs::symlink(&sleep, &alias).unwrap();
        let mut child = std::process::Command::new(&alias)
            .arg0("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let pid = child.id();
        crate::wait::eventually_blocking("the child to take the name of this program", || {
            std::fs::read(format!("/proc/{pid}/comm")).is_ok_and(|theirs| theirs == own)
        });
        let folder = d.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let old = folder.join(format!(".lautta-tmp-{pid}-0"));
        std::fs::write(&old, b"x").unwrap();
        sweep_once(&folder, false);
        let kept = old.exists();
        child.kill().ok();
        child.wait().ok();
        assert!(kept);
    }

    fn which_sleep() -> PathBuf {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .map(|d| d.join("sleep"))
            .find(|p| p.is_file())
            .unwrap()
    }

    #[test]
    fn half_restored_files_and_folders_of_runs_that_are_gone_are_swept() {
        let d = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("mine.txt"), b"x").unwrap();
        let gone = Run { pid: GONE, start: 5 };
        let folder = d.path().join(name_of("restore", gone, 0));
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("sub/a"), b"half").unwrap();
        std::fs::write(d.path().join(name_of("restore", gone, 1)), b"half").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), d.path().join(name_of("restore", gone, 2))).unwrap();
        let mine = sibling(&d.path().join("a.txt"), Leftover::Restore);
        std::fs::create_dir(&mine).unwrap();
        sweep(d.path(), true, me(), &own_name());
        assert_eq!(
            left(d.path()),
            [mine.file_name().unwrap().to_str().unwrap()],
            "a restore of this run is left alone"
        );
        assert!(elsewhere.path().join("mine.txt").exists());
        assert!(is_leftover_name(mine.file_name().unwrap().as_bytes()));
    }

    #[test]
    fn a_folder_is_swept_once_per_run() {
        let d = tempfile::tempdir().unwrap();
        let name = name_of("copy", Run { pid: GONE, start: 5 }, 0);
        std::fs::write(d.path().join(&name), b"x").unwrap();
        sweep_once(d.path(), false);
        assert!(!d.path().join(&name).exists());
        std::fs::write(d.path().join(&name), b"x").unwrap();
        sweep_once(d.path(), false);
        assert!(d.path().join(&name).exists());
    }
}
