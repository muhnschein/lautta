// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::provider::ProgressSink;
use crate::sys;
use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const BUF: usize = 256 * 1024;

#[derive(Default)]
pub struct Stop(Mutex<bool>);

crate::opaque_debug!(Stop);

impl Stop {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_set(&self) -> bool {
        *self.lock()
    }

    pub fn check(&self) -> io::Result<()> {
        if self.is_set() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn commit<T, E: From<io::Error>>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let stopped = self.lock();
        if *stopped {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        f()
    }

    fn set(&self) {
        *self.lock() = true;
    }
}

pub struct StopOnDrop(pub Arc<Stop>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.set();
    }
}

pub fn copy_fd(
    src: &File,
    dst: &File,
    base: u64,
    total: Option<u64>,
    try_clone: bool,
    progress: &ProgressSink,
    stop: &Stop,
) -> io::Result<u64> {
    stop.check()?;
    if try_clone && sys::clone_file(dst, src).is_ok() {
        let size = src.metadata()?.len();
        progress(size, Some(size));
        return Ok(size);
    }
    let mut copied = 0u64;
    let kernel = sys::copy_range_all(src, dst, &mut |t| {
        copied = t;
        progress(base.saturating_add(t), total);
        stop.check()
    });
    match kernel {
        Ok(_) => return Ok(copied),
        Err(e) if stop.is_set() => return Err(e),
        Err(_) => {}
    }
    copy_rest_buffered(src, dst, base, copied, total, progress, stop)
}

fn copy_rest_buffered(
    src: &File,
    dst: &File,
    base: u64,
    done: u64,
    total: Option<u64>,
    progress: &ProgressSink,
    stop: &Stop,
) -> io::Result<u64> {
    let rest = copy_buffered(src, dst, &mut |t| {
        progress(base.saturating_add(done).saturating_add(t), total);
        stop.check()
    })?;
    Ok(done.saturating_add(rest))
}

pub fn from_the_start(base: u64, offset: u64) -> bool {
    base == 0 && offset == 0
}

pub fn copy_buffered(
    mut src: impl Read,
    mut dst: &File,
    progress: &mut dyn FnMut(u64) -> io::Result<()>,
) -> io::Result<u64> {
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        dst.write_all(buf.get(..n).unwrap_or_default())?;
        total = total.saturating_add(n as u64);
        progress(total)?;
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::num::Num as _;
    use crate::provider::no_progress;
    use std::io::{Seek, SeekFrom};
    use std::sync::{Arc, Mutex};

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 253).to_u8()).collect()
    }

    type ProgressLog = Arc<Mutex<Vec<(u64, Option<u64>)>>>;

    fn recorder() -> (ProgressSink, ProgressLog) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l2 = Arc::clone(&log);
        (Arc::new(move |d, t| l2.lock().unwrap().push((d, t))), log)
    }

    #[test]
    fn copies_whole_file_and_reports_progress() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(1_000_000);
        std::fs::write(d.path().join("s"), &data).unwrap();
        let src = File::open(d.path().join("s")).unwrap();
        let dst = File::create(d.path().join("d")).unwrap();
        let (sink, log) = recorder();
        let n = copy_fd(&src, &dst, 0, Some(1_000_000), true, &sink, &Stop::default()).unwrap();
        assert_eq!(n, 1_000_000);
        assert_eq!(std::fs::read(d.path().join("d")).unwrap(), data);
        let log = log.lock().unwrap();
        assert_eq!(log.last(), Some(&(1_000_000, Some(1_000_000))));
        assert!(log.windows(2).all(|w| w[0].0 <= w[1].0));
        drop(log);
    }

    #[test]
    fn the_buffered_rest_of_a_copy_counts_on_from_what_the_kernel_copied() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(5000);
        std::fs::write(d.path().join("s"), &data).unwrap();
        std::fs::write(d.path().join("d"), &data[..3000]).unwrap();
        let mut src = File::open(d.path().join("s")).unwrap();
        src.seek(SeekFrom::Start(3000)).unwrap();
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .open(d.path().join("d"))
            .unwrap();
        dst.seek(SeekFrom::Start(3000)).unwrap();
        let (sink, log) = recorder();
        let n = copy_rest_buffered(&src, &dst, 1000, 2000, Some(5000), &sink, &Stop::default()).unwrap();
        assert_eq!(n, 4000);
        assert_eq!(std::fs::read(d.path().join("d")).unwrap(), data);
        assert_eq!(*log.lock().unwrap(), [(5000, Some(5000))]);
    }

    #[test]
    fn empty_file_copies() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("s"), "").unwrap();
        let src = File::open(d.path().join("s")).unwrap();
        let dst = File::create(d.path().join("d")).unwrap();
        assert_eq!(
            copy_fd(&src, &dst, 0, Some(0), true, &no_progress(), &Stop::default()).unwrap(),
            0
        );
        assert_eq!(std::fs::metadata(d.path().join("d")).unwrap().len(), 0);
    }

    #[test]
    fn progress_is_shifted_by_the_resume_base() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(5000);
        std::fs::write(d.path().join("s"), &data).unwrap();
        std::fs::write(d.path().join("d"), &data[..2000]).unwrap();
        let mut src = File::open(d.path().join("s")).unwrap();
        src.seek(SeekFrom::Start(2000)).unwrap();
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .open(d.path().join("d"))
            .unwrap();
        dst.seek(SeekFrom::Start(2000)).unwrap();
        let (sink, log) = recorder();
        let n = copy_fd(&src, &dst, 2000, Some(5000), false, &sink, &Stop::default()).unwrap();
        assert_eq!(n, 3000);
        assert_eq!(std::fs::read(d.path().join("d")).unwrap(), data);
        assert_eq!(log.lock().unwrap().last(), Some(&(5000, Some(5000))));
    }

    #[test]
    fn buffered_copy_works_on_its_own() {
        let d = tempfile::tempdir().unwrap();
        let data = pattern(600_000);
        std::fs::write(d.path().join("s"), &data).unwrap();
        let src = File::open(d.path().join("s")).unwrap();
        let dst = File::create(d.path().join("d")).unwrap();
        let mut steps = Vec::new();
        assert_eq!(
            copy_buffered(&src, &dst, &mut |t| {
                steps.push(t);
                Ok(())
            })
            .unwrap(),
            600_000
        );
        assert_eq!(steps, [262_144, 524_288, 600_000]);
        assert_eq!(std::fs::read(d.path().join("d")).unwrap(), data);
    }

    #[test]
    fn pipes_fall_back_to_the_buffered_path() {
        let d = tempfile::tempdir().unwrap();
        let (r, w) = rustix::pipe::pipe().unwrap();
        let data = pattern(40_000);
        let mut wf = File::from(w);
        wf.write_all(&data).unwrap();
        drop(wf);
        let src = File::from(r);
        let dst = File::create(d.path().join("d")).unwrap();
        let (sink, log) = recorder();
        let n = copy_fd(&src, &dst, 0, None, true, &sink, &Stop::default()).unwrap();
        assert_eq!(n, 40_000);
        assert_eq!(std::fs::read(d.path().join("d")).unwrap(), data);
        assert_eq!(log.lock().unwrap().last(), Some(&(40_000, None)));
    }

    #[test]
    fn buffered_progress_is_shifted_by_the_resume_base() {
        let d = tempfile::tempdir().unwrap();
        let (r, w) = rustix::pipe::pipe().unwrap();
        let mut wf = File::from(w);
        wf.write_all(&pattern(3000)).unwrap();
        drop(wf);
        let dst = File::create(d.path().join("d")).unwrap();
        let (sink, log) = recorder();
        let n = copy_fd(
            &File::from(r),
            &dst,
            2000,
            Some(5000),
            false,
            &sink,
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(n, 3000);
        assert_eq!(log.lock().unwrap().last(), Some(&(5000, Some(5000))));
    }

    #[test]
    fn read_errors_are_reported() {
        let d = tempfile::tempdir().unwrap();
        let src = File::open(d.path()).unwrap();
        let dst = File::create(d.path().join("d")).unwrap();
        copy_fd(&src, &dst, 0, None, true, &no_progress(), &Stop::default()).unwrap_err();
    }
}
