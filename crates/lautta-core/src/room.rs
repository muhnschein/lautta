// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::{Error, ErrorKind, Result};
use crate::provider::ProgressSink;
use crate::sys::{fstatvfs, VfsInfo};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::Notify;

pub const KEEP_FREE: u64 = 256 << 20;
pub const RECHECK_EVERY: u64 = 4 << 20;
const KEEP_FREE_SHARE: u64 = 10;

pub type SpaceProbe = Arc<dyn Fn(BorrowedFd<'_>) -> io::Result<VfsInfo> + Send + Sync>;

#[derive(Clone)]
pub struct Room {
    keep_free: u64,
    probe: SpaceProbe,
    claims: Arc<Claims>,
}

#[derive(Default)]
struct Claims {
    turn: tokio::sync::Mutex<()>,
    bytes: Mutex<HashMap<String, u64>>,
    ended: Notify,
}

impl Claims {
    fn on(&self, disk: &str) -> u64 {
        self.lock().get(disk).copied().unwrap_or(0)
    }

    fn change(&self, disk: &str, from: u64, to: u64) {
        let mut bytes = self.lock();
        let all = bytes.entry(disk.to_owned()).or_default();
        *all = (*all).saturating_sub(from).saturating_add(to);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        self.bytes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Claim {
    claims: Arc<Claims>,
    disk: String,
    left: Mutex<u64>,
}

impl Claim {
    fn shrink_to(&self, bytes: u64) {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        if bytes < *left {
            self.claims.change(&self.disk, *left, bytes);
            *left = bytes;
        }
    }

    pub fn follow(self: &Arc<Self>, end: u64, progress: ProgressSink) -> ProgressSink {
        let claim = Arc::downgrade(self);
        Arc::new(move |done, total| {
            if let Some(claim) = claim.upgrade() {
                claim.shrink_to(end.saturating_sub(done));
            }
            progress(done, total);
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.shrink_to(0);
        self.claims.ended.notify_waiters();
    }
}

impl Default for Room {
    fn default() -> Self {
        Room::new(KEEP_FREE, Arc::new(fstatvfs))
    }
}

impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Room")
            .field("keep_free", &self.keep_free)
            .finish()
    }
}

impl Room {
    pub fn new(keep_free: u64, probe: SpaceProbe) -> Room {
        Room {
            keep_free,
            probe,
            claims: Arc::default(),
        }
    }

    pub fn ensure(&self, fd: BorrowedFd<'_>, need: u64) -> Result<()> {
        let (free, total) = self.space(fd)?;
        self.check(free, total, need)
    }

    pub fn space(&self, fd: BorrowedFd<'_>) -> Result<(u64, u64)> {
        let v = (self.probe)(fd)?;
        Ok((v.free, v.total))
    }

    pub async fn claim<S>(&self, disk: &str, need: u64, space: impl Fn() -> S) -> Result<Arc<Claim>>
    where
        S: Future<Output = Result<(u64, u64)>>,
    {
        loop {
            let mut ended = pin!(self.claims.ended.notified());
            ended.as_mut().enable();
            if let Some(claim) = self.try_claim(disk, need, &space).await? {
                return Ok(Arc::new(claim));
            }
            ended.await;
        }
    }

    async fn try_claim<S>(&self, disk: &str, need: u64, space: &impl Fn() -> S) -> Result<Option<Claim>>
    where
        S: Future<Output = Result<(u64, u64)>>,
    {
        let _turn = self.claims.turn.lock().await;
        let others = self.claims.on(disk);
        let (free, total) = space().await?;
        self.check(free, total, need)?;
        if self.check(free, total, need.saturating_add(others)).is_err() {
            return Ok(None);
        }
        self.claims.change(disk, 0, need);
        Ok(Some(Claim {
            claims: self.claims.clone(),
            disk: disk.to_owned(),
            left: Mutex::new(need),
        }))
    }

    pub fn check(&self, free: u64, total: u64, need: u64) -> Result<()> {
        let keep = self.keep_free.min(total / KEEP_FREE_SHARE);
        if free >= need.saturating_add(keep) {
            return Ok(());
        }
        Err(Error::new(
            ErrorKind::NoSpace,
            format!("{need} bytes do not fit: {free} free, {keep} must stay free"),
        ))
    }

    pub fn meter(&self) -> Meter {
        Meter {
            room: self.clone(),
            unchecked: RECHECK_EVERY,
        }
    }

    pub fn guard<W: Write + AsFd>(&self, inner: W, need: u64) -> Result<Guarded<W>> {
        self.ensure(inner.as_fd(), need)?;
        Ok(Guarded {
            inner,
            meter: Meter {
                room: self.clone(),
                unchecked: 0,
            },
        })
    }
}

pub struct Meter {
    room: Room,
    unchecked: u64,
}

impl Meter {
    pub fn before_write(&mut self, fd: BorrowedFd<'_>, len: u64) -> Result<()> {
        if self.unchecked >= RECHECK_EVERY {
            self.room.ensure(fd, len)?;
            self.unchecked = 0;
        }
        self.unchecked = self.unchecked.saturating_add(len);
        Ok(())
    }
}

pub struct Guarded<W> {
    inner: W,
    meter: Meter,
}

impl<W> Guarded<W> {
    pub fn get_ref(&self) -> &W {
        &self.inner
    }
}

impl<W: Write + AsFd> Write for Guarded<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.meter
            .before_write(self.inner.as_fd(), buf.len() as u64)
            .map_err(|e| io::Error::new(io::ErrorKind::StorageFull, e))?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: io::Read> io::Read for Guarded<W> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<W: io::Seek> io::Seek for Guarded<W> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn info(free: u64, total: u64) -> VfsInfo {
        VfsInfo {
            free,
            total,
            used: total - free,
            read_only: false,
            name_max: 255,
        }
    }

    fn fixed(free: u64, total: u64) -> Room {
        Room::new(100, Arc::new(move |_| Ok(info(free, total))))
    }

    fn scratch() -> File {
        tempfile::tempfile().unwrap()
    }

    fn kind(r: Result<()>) -> Option<ErrorKind> {
        r.err().map(|e| e.kind)
    }

    #[test]
    fn ensure_keeps_the_reserve_free() {
        let f = scratch();
        assert_eq!(
            kind(fixed(150, 10_000).ensure(f.as_fd(), 50)),
            None,
            "exactly fits"
        );
        assert_eq!(
            kind(fixed(149, 10_000).ensure(f.as_fd(), 50)),
            Some(ErrorKind::NoSpace)
        );
        assert_eq!(
            kind(fixed(1000, 10_000).ensure(f.as_fd(), u64::MAX)),
            Some(ErrorKind::NoSpace)
        );
    }

    #[test]
    fn small_filesystems_keep_a_tenth_free() {
        let f = scratch();
        assert_eq!(kind(fixed(60, 500).ensure(f.as_fd(), 10)), None);
        assert_eq!(
            kind(fixed(59, 500).ensure(f.as_fd(), 10)),
            Some(ErrorKind::NoSpace)
        );
    }

    #[test]
    fn default_keeps_256_mib_free() {
        let r = Room::default();
        assert_eq!(r.keep_free, KEEP_FREE);
        assert_eq!(KEEP_FREE, 256 << 20);
        assert!(r.ensure(scratch().as_fd(), u64::MAX / 2).is_err());
        assert!(format!("{r:?}").contains(&KEEP_FREE.to_string()));
    }

    #[test]
    fn probe_failure_is_an_error() {
        let r = Room::new(
            0,
            Arc::new(|_| Err(io::Error::from(io::ErrorKind::PermissionDenied))),
        );
        assert_eq!(
            kind(r.ensure(scratch().as_fd(), 0)),
            Some(ErrorKind::PermissionDenied)
        );
    }

    #[test]
    fn guard_refuses_before_writing_when_the_whole_file_cannot_fit() {
        let f = scratch();
        let err = fixed(149, 10_000).guard(&f, 50).err();
        assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    }

    #[test]
    fn guard_stops_writing_once_free_space_runs_out() {
        let free = Arc::new(AtomicU64::new(1 << 30));
        let calls = Arc::new(AtomicU64::new(0));
        let (f2, c2) = (free.clone(), calls.clone());
        let room = Room::new(
            1 << 20,
            Arc::new(move |_| {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(info(f2.load(Ordering::SeqCst), 1 << 40))
            }),
        );
        let f = scratch();
        let mut w = room.guard(&f, 0).unwrap();
        let chunk = vec![1u8; 1 << 20];
        for _ in 0..(RECHECK_EVERY >> 20) {
            w.write_all(&chunk).unwrap();
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "no probe before {RECHECK_EVERY} bytes"
        );
        free.store((1 << 20) + (1 << 20) - 1, Ordering::SeqCst);
        let err = w.write_all(&chunk).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        let inner = err
            .get_ref()
            .and_then(|e| e.downcast_ref::<Error>())
            .map(|e| e.kind);
        assert_eq!(inner, Some(ErrorKind::NoSpace));
        assert_eq!(
            f.metadata().unwrap().len(),
            RECHECK_EVERY,
            "nothing written past the check"
        );
        free.store(1 << 30, Ordering::SeqCst);
        w.write_all(&chunk).unwrap();
        w.flush().unwrap();
        assert_eq!(f.metadata().unwrap().len(), RECHECK_EVERY + (1 << 20));
    }

    struct Buffered {
        file: File,
        held: Vec<u8>,
    }

    impl Write for Buffered {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.held.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.write_all(&std::mem::take(&mut self.held))
        }
    }

    impl AsFd for Buffered {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.file.as_fd()
        }
    }

    #[test]
    fn guard_passes_a_flush_on_to_what_it_guards() {
        let f = scratch();
        let inner = Buffered {
            file: f.try_clone().unwrap(),
            held: Vec::new(),
        };
        let mut w = fixed(1 << 30, 1 << 40).guard(inner, 0).unwrap();
        w.write_all(b"abc").unwrap();
        assert_eq!(f.metadata().unwrap().len(), 0, "still held");
        w.flush().unwrap();
        assert_eq!(f.metadata().unwrap().len(), 3);
    }

    #[test]
    fn meter_checks_on_first_write_then_every_step() {
        let calls = Arc::new(AtomicU64::new(0));
        let c2 = calls.clone();
        let room = Room::new(
            0,
            Arc::new(move |_| {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(info(1 << 30, 1 << 40))
            }),
        );
        let f = scratch();
        let mut m = room.meter();
        m.before_write(f.as_fd(), 1).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        m.before_write(f.as_fd(), RECHECK_EVERY - 2).unwrap();
        m.before_write(f.as_fd(), 1).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "below the step");
        m.before_write(f.as_fd(), 1).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "step reached");
    }

    async fn space(free: u64) -> Result<(u64, u64)> {
        Ok((free, 10_000))
    }

    async fn waits(claim: std::pin::Pin<&mut impl Future>) -> bool {
        let mut claim = Some(claim);
        std::future::poll_fn(|cx| {
            let claim = claim.take().unwrap();
            std::task::Poll::Ready(claim.poll(cx).is_pending())
        })
        .await
    }

    #[tokio::test]
    async fn a_claim_waits_for_the_ones_it_does_not_fit_beside() {
        let room = fixed(0, 10_000);
        let first = room.clone().claim("a", 50, || space(200)).await.unwrap();
        let beside = room.claim("a", 50, || space(200)).await.unwrap();
        let asked = AtomicU64::new(0);
        let mut third = pin!(room.claim("a", 50, || {
            asked.fetch_add(1, Ordering::SeqCst);
            space(200)
        }));
        assert!(waits(third.as_mut()).await, "both others may still write 100");
        room.claim("b", 100, || space(200)).await.unwrap();
        drop(first);
        third.await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 2, "looks again once one ended");
        drop(beside);
    }

    #[tokio::test]
    async fn a_claim_covers_only_what_is_still_to_be_written() {
        let room = fixed(0, 10_000);
        let seen = Arc::new(AtomicU64::new(0));
        let told = seen.clone();
        let first = room.claim("a", 60, || space(200)).await.unwrap();
        let progress = first.follow(80, Arc::new(move |done, _| told.store(done, Ordering::SeqCst)));
        progress(20, None);
        assert!(waits(pin!(room.claim("a", 41, || space(200)))).await);
        progress(21, None);
        assert_eq!(seen.load(Ordering::SeqCst), 21);
        let mut second = pin!(room.claim("a", 41, || space(200)));
        assert!(!waits(second.as_mut()).await, "59 are left of the first");
        progress(0, None);
        assert_eq!(room.claims.on("a"), 59, "never grows back");
        drop(first);
        progress(80, None);
        assert_eq!(room.claims.on("a"), 0);
    }

    #[tokio::test]
    async fn a_claim_that_never_fits_fails_at_once() {
        let room = fixed(0, 10_000);
        let _first = room.claim("a", 50, || space(200)).await.unwrap();
        let second = room.claim("a", 101, || space(200)).await;
        assert_eq!(second.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
    }
}
