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

pub const PHONE: &str = "phone";
pub const KEEP_FREE: u64 = 256 << 20;
pub const RECHECK_EVERY: u64 = 4 << 20;
const KEEP_FREE_SHARE: u64 = 10;
const NEVER_BORROWED_SHARE: u64 = 4;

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
    disks: Mutex<HashMap<String, Held>>,
    ended: Notify,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Held {
    lasting: u64,
    borrowed: u64,
    returns: u64,
    may_return: u64,
    running: u32,
    careful: u32,
}

impl Held {
    fn unwritten(&mut self, borrowed: bool) -> &mut u64 {
        if borrowed {
            &mut self.borrowed
        } else {
            &mut self.lasting
        }
    }
}

impl Claims {
    fn on(&self, disk: &str) -> Held {
        self.lock().get(disk).copied().unwrap_or_default()
    }

    fn change(&self, disk: &str, change: impl FnOnce(&mut Held)) {
        change(self.lock().entry(disk.to_owned()).or_default());
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Held>> {
        self.disks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Now,
    Later,
    Never,
}

#[derive(Debug, Clone, Copy)]
pub struct Need {
    bytes: u64,
    borrowed: bool,
}

impl Need {
    #[must_use]
    pub fn lasting(bytes: u64) -> Self {
        Self {
            bytes,
            borrowed: false,
        }
    }

    #[must_use]
    pub fn until_the_original_goes(bytes: u64) -> Self {
        Self {
            bytes,
            borrowed: true,
        }
    }
}

pub struct Share {
    claims: Arc<Claims>,
    disk: String,
    returns: u64,
    may_return: u64,
    careful: bool,
}

crate::opaque_debug!(Share);

impl Share {
    fn change(&self, change: impl Fn(&mut u64, u64), count: impl Fn(&mut u32, u32)) {
        self.claims.change(&self.disk, |held| {
            change(&mut held.returns, self.returns);
            change(&mut held.may_return, self.may_return);
            count(&mut held.running, 1);
            count(&mut held.careful, u32::from(self.careful));
        });
    }

    fn taken(self) -> Self {
        self.change(
            |sum, mine| *sum = (*sum).saturating_add(mine),
            |sum, mine| *sum = (*sum).saturating_add(mine),
        );
        self
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.change(
            |sum, mine| *sum = (*sum).saturating_sub(mine),
            |sum, mine| *sum = (*sum).saturating_sub(mine),
        );
        self.claims.ended.notify_waiters();
    }
}

pub struct Claim {
    share: Share,
    borrowed: bool,
    left: Mutex<u64>,
}

crate::opaque_debug!(Claim);

impl Claim {
    fn shrink_to(&self, bytes: u64) {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        if bytes < *left {
            let written = (*left).saturating_sub(bytes);
            self.share.claims.change(&self.share.disk, |held| {
                *held.unwritten(self.borrowed) = (*held.unwritten(self.borrowed)).saturating_sub(written);
            });
            *left = bytes;
        }
    }

    pub fn follow(self: &Arc<Self>, end: u64, progress: ProgressSink) -> ProgressSink {
        let claim = Arc::clone(self);
        Arc::new(move |done, total| {
            claim.shrink_to(end.saturating_sub(done));
            progress(done, total);
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.shrink_to(0);
    }
}

impl Default for Room {
    fn default() -> Self {
        Self::new(KEEP_FREE, Arc::new(fstatvfs))
    }
}

impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Room")
            .field("keep_free", &self.keep_free)
            .finish_non_exhaustive()
    }
}

impl Room {
    pub fn new(keep_free: u64, probe: SpaceProbe) -> Self {
        Self {
            keep_free,
            probe,
            claims: Arc::default(),
        }
    }

    pub fn ensure(&self, fd: BorrowedFd<'_>, need: u64) -> Result<()> {
        let (free, total) = self.space(fd)?;
        self.check(free, total, need)
    }

    pub fn ensure_free(&self, fd: BorrowedFd<'_>, need: u64) -> Result<()> {
        let (free, _) = self.space(fd)?;
        if free >= need {
            return Ok(());
        }
        Err(Error::new(
            ErrorKind::NoSpace,
            format!("{need} bytes do not fit: {free} free"),
        ))
    }

    pub fn look_again(&self) {
        self.claims.ended.notify_waiters();
    }

    #[must_use]
    pub fn running(&self, may_return: u64, careful: bool) -> Share {
        self.share(PHONE, 0, may_return, careful)
    }

    #[must_use]
    pub fn clearing(&self, bytes: u64) -> Share {
        self.share(PHONE, bytes, 0, false)
    }

    fn share(&self, disk: &str, returns: u64, may_return: u64, careful: bool) -> Share {
        let share = Share {
            claims: Arc::clone(&self.claims),
            disk: disk.to_owned(),
            returns,
            may_return,
            careful,
        };
        share.taken()
    }

    pub async fn fits_beside_the_trash(&self, fd: BorrowedFd<'_>, need: u64) -> Result<()> {
        loop {
            let mut ended = pin!(self.claims.ended.notified());
            ended.as_mut().enable();
            let held = self.claims.on(PHONE);
            let all = need.saturating_add(held.borrowed).saturating_add(held.lasting);
            if held.returns == 0 || self.fits(self.space(fd)?, all) {
                return Ok(());
            }
            ended.await;
        }
    }

    pub fn space(&self, fd: BorrowedFd<'_>) -> Result<(u64, u64)> {
        let v = (self.probe)(fd)?;
        Ok((v.free, v.total))
    }

    pub async fn claim<S>(&self, disk: &str, need: Need, space: impl Fn() -> S) -> Result<Arc<Claim>>
    where
        S: Future<Output = Result<(u64, u64)>>,
    {
        loop {
            let mut ended = pin!(self.claims.ended.notified());
            ended.as_mut().enable();
            let patient = need.borrowed && self.claims.on(disk).running > 0;
            match self.try_claim(disk, need, &space).await {
                Ok(Some(claim)) => return Ok(claim),
                Err(e) if !(patient && e.kind == ErrorKind::NoSpace) => return Err(e),
                _ => {}
            }
            ended.await;
        }
    }

    pub async fn try_claim<S>(
        &self,
        disk: &str,
        need: Need,
        space: impl Fn() -> S,
    ) -> Result<Option<Arc<Claim>>>
    where
        S: Future<Output = Result<(u64, u64)>>,
    {
        let _turn = self.claims.turn.lock().await;
        let held = self.claims.on(disk);
        let space = space().await?;
        match self.fit(held, space, need) {
            Fit::Now => {}
            Fit::Later => return Ok(None),
            Fit::Never => return self.check(space.0, space.1, need.bytes).map(|()| None),
        }
        let (returns, may_return) = if need.borrowed {
            (need.bytes, 0)
        } else {
            (0, need.bytes)
        };
        let share = self.share(disk, returns, may_return, false);
        self.claims.change(disk, |held| {
            *held.unwritten(need.borrowed) = (*held.unwritten(need.borrowed)).saturating_add(need.bytes);
        });
        Ok(Some(Arc::new(Claim {
            share,
            borrowed: need.borrowed,
            left: Mutex::new(need.bytes),
        })))
    }

    pub fn may_fit(&self, disk: &str, fd: BorrowedFd<'_>, need: Need) -> Result<bool> {
        let held = self.claims.on(disk);
        Ok(self.fit(held, self.space(fd)?, need) != Fit::Never)
    }

    fn fit(&self, held: Held, (free, total): (u64, u64), need: Need) -> Fit {
        let may_return = if need.borrowed { held.may_return } else { 0 };
        let at_most = free.saturating_add(held.returns).saturating_add(may_return);
        if !self.fits((at_most, total), need.bytes) {
            return Fit::Never;
        }
        let beside_borrowed = need.bytes.saturating_add(held.borrowed);
        let beside_all = beside_borrowed.saturating_add(held.lasting);
        let may_use_the_reserve = need.borrowed && held.careful == 0;
        let fits = if may_use_the_reserve {
            let never_borrowed = self.reserve(total) / NEVER_BORROWED_SHARE;
            self.fits((free, total), beside_borrowed) && free >= beside_all.saturating_add(never_borrowed)
        } else {
            self.fits((free, total), beside_all)
        };
        if fits {
            Fit::Now
        } else {
            Fit::Later
        }
    }

    fn fits(&self, (free, total): (u64, u64), need: u64) -> bool {
        self.check(free, total, need).is_ok()
    }

    fn reserve(&self, total: u64) -> u64 {
        self.keep_free.min(total / KEEP_FREE_SHARE)
    }

    pub fn check(&self, free: u64, total: u64, need: u64) -> Result<()> {
        let keep = self.reserve(total);
        if free >= need.saturating_add(keep) {
            return Ok(());
        }
        Err(Error::new(
            ErrorKind::NoSpace,
            format!("{need} bytes do not fit: {free} free, {keep} must stay free"),
        ))
    }

    #[must_use]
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

crate::opaque_debug!(Meter);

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

#[derive(Debug)]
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
#[allow(clippy::arithmetic_side_effects)]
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
        let (f2, c2) = (Arc::clone(&free), Arc::clone(&calls));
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
        let c2 = Arc::clone(&calls);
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

    #[allow(clippy::unused_async)]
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
        let first = room
            .clone()
            .claim("a", Need::lasting(50), || space(200))
            .await
            .unwrap();
        let beside = room.claim("a", Need::lasting(50), || space(200)).await.unwrap();
        let asked = AtomicU64::new(0);
        let mut third = pin!(room.claim("a", Need::lasting(50), || {
            asked.fetch_add(1, Ordering::SeqCst);
            space(200)
        }));
        assert!(waits(third.as_mut()).await, "both others may still write 100");
        room.claim("b", Need::lasting(100), || space(200)).await.unwrap();
        drop(first);
        third.await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 2, "looks again once one ended");
        drop(beside);
    }

    #[tokio::test]
    async fn a_claim_covers_only_what_is_still_to_be_written() {
        let room = fixed(0, 10_000);
        let seen = Arc::new(AtomicU64::new(0));
        let told = Arc::clone(&seen);
        let first = room.claim("a", Need::lasting(60), || space(200)).await.unwrap();
        let progress = first.follow(80, Arc::new(move |done, _| told.store(done, Ordering::SeqCst)));
        progress(20, None);
        assert!(waits(pin!(room.claim("a", Need::lasting(41), || space(200)))).await);
        progress(21, None);
        assert_eq!(seen.load(Ordering::SeqCst), 21);
        let mut second = pin!(room.claim("a", Need::lasting(41), || space(200)));
        assert!(!waits(second.as_mut()).await, "59 are left of the first");
        progress(0, None);
        assert_eq!(room.claims.on("a").lasting, 59, "never grows back");
        drop(first);
        assert_eq!(room.claims.on("a").lasting, 59, "its writer is still there");
        drop(progress);
        assert_eq!(room.claims.on("a").lasting, 0);
    }

    #[tokio::test]
    async fn a_claim_that_never_fits_fails_at_once() {
        let room = fixed(0, 10_000);
        let _first = room.claim("a", Need::lasting(50), || space(200)).await.unwrap();
        let second = room.claim("a", Need::lasting(101), || space(200)).await;
        assert_eq!(second.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
    }

    #[tokio::test]
    async fn room_that_comes_back_is_waited_for_and_never_counted_as_free() {
        let room = fixed(0, 10_000);
        let need = Need::until_the_original_goes(100);
        let first = room.claim("a", need, || space(200)).await.unwrap();
        first.follow(100, crate::provider::no_progress())(100, None);
        let free = AtomicU64::new(100);
        let left = || space(free.load(Ordering::SeqCst));
        let mut second = pin!(room.claim("a", Need::lasting(100), left));
        assert!(waits(second.as_mut()).await, "the first has written all of it");
        let too_big = room.claim("a", Need::lasting(101), left).await;
        assert_eq!(too_big.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
        free.store(200, Ordering::SeqCst);
        drop(first);
        let _second = second.await.unwrap();
        let held = Held {
            lasting: 100,
            may_return: 100,
            running: 1,
            ..Held::default()
        };
        assert_eq!(room.claims.on("a"), held);
    }

    fn borrowed(bytes: u64) -> Need {
        Need::until_the_original_goes(bytes)
    }

    #[tokio::test]
    async fn a_borrowed_claim_may_use_the_reserve_beside_a_lasting_one_but_never_its_last_quarter() {
        let room = fixed(0, 10_000);
        let fit = |free, bytes| room.fit(room.claims.on(PHONE), (free, 10_000), borrowed(bytes));
        assert_eq!([fit(200, 100), fit(200, 101)], [Fit::Now, Fit::Never]);
        let _download = room.claim(PHONE, Need::lasting(150), || space(250)).await;
        assert_eq!(
            [fit(275, 100), fit(275, 101), fit(275, 325), fit(275, 326)],
            [Fit::Now, Fit::Later, Fit::Later, Fit::Never]
        );
        let lasting = room.fit(room.claims.on(PHONE), (300, 10_000), Need::lasting(51));
        assert_eq!(lasting, Fit::Later, "what stays leaves the reserve alone");
    }

    #[tokio::test]
    async fn beside_borrowed_claims_the_reserve_stays_and_no_more_than_they_took_comes_back() {
        let room = fixed(0, 10_000);
        let fit = |free, bytes| room.fit(room.claims.on(PHONE), (free, 10_000), borrowed(bytes));
        let first = room.claim(PHONE, borrowed(100), || space(250)).await.unwrap();
        assert_eq!(
            [fit(250, 50), fit(250, 51), fit(250, 250), fit(250, 251)],
            [Fit::Now, Fit::Later, Fit::Later, Fit::Never]
        );
        assert_eq!(fit(150, 50), Fit::Later, "100 are written but not told yet");
        first.follow(100, crate::provider::no_progress())(60, None);
        assert_eq!(
            [fit(190, 50), fit(190, 51), fit(190, 190), fit(190, 191)],
            [Fit::Now, Fit::Later, Fit::Later, Fit::Never]
        );
        drop(first);
        assert_eq!(room.claims.on(PHONE), Held::default());
    }

    #[tokio::test]
    async fn what_is_too_big_waits_while_a_canceled_copy_is_being_cleared_away() {
        let room = fixed(0, 10_000);
        let free = AtomicU64::new(100);
        let left = || space(free.load(Ordering::SeqCst));
        let clearing = room.clearing(50);
        let mut waiting = pin!(room.claim(PHONE, borrowed(50), left));
        assert!(waits(waiting.as_mut()).await);
        free.store(150, Ordering::SeqCst);
        drop(clearing);
        waiting.await.unwrap();
        free.store(149, Ordering::SeqCst);
        let too_big = room.claim(PHONE, borrowed(50), left).await;
        assert_eq!(too_big.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
    }

    #[tokio::test]
    async fn a_waiting_claim_looks_again_when_told() {
        let room = fixed(0, 10_000);
        let free = AtomicU64::new(150);
        let left = || space(free.load(Ordering::SeqCst));
        let _download = room.claim(PHONE, Need::lasting(50), left).await.unwrap();
        let mut waiting = pin!(room.claim(PHONE, Need::lasting(50), left));
        assert!(waits(waiting.as_mut()).await);
        free.store(200, Ordering::SeqCst);
        assert!(waits(waiting.as_mut()).await, "nobody told it");
        room.look_again();
        waiting.await.unwrap();
    }

    #[tokio::test]
    async fn a_borrowed_claim_gives_up_only_once_nothing_is_running() {
        let room = fixed(0, 10_000);
        let looks = AtomicU64::new(0);
        let full = || {
            looks.fetch_add(1, Ordering::SeqCst);
            space(100)
        };
        let (upload, copy) = (room.running(0, false), room.running(0, false));
        let lasting = room.claim(PHONE, Need::lasting(1), full).await;
        assert_eq!(lasting.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
        room.try_claim(PHONE, borrowed(1), full).await.unwrap_err();
        let mut waiting = pin!(room.claim(PHONE, borrowed(1), full));
        assert!(waits(waiting.as_mut()).await);
        drop(upload);
        assert!(waits(waiting.as_mut()).await);
        assert_eq!(looks.load(Ordering::SeqCst), 4, "looks again when one ends");
        drop(copy);
        assert_eq!(waiting.await.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
    }

    #[tokio::test]
    async fn what_checks_the_reserve_keeps_a_borrowed_claim_out_of_it() {
        let room = fixed(0, 10_000);
        let _download = room.claim(PHONE, Need::lasting(150), || space(250)).await;
        let fit = |free| room.fit(room.claims.on(PHONE), (free, 10_000), borrowed(100));
        let unpacking = room.running(0, true);
        assert_eq!([fit(349), fit(350)], [Fit::Later, Fit::Now]);
        drop(unpacking);
        assert_eq!([fit(274), fit(275)], [Fit::Later, Fit::Now]);
    }

    #[tokio::test]
    async fn packing_waits_for_the_trash_only_when_it_does_not_fit_beside_it() {
        let file = tempfile::tempfile().unwrap();
        let free = Arc::new(AtomicU64::new(0));
        let left = Arc::clone(&free);
        let room = Room::new(
            100,
            Arc::new(move |_| Ok(info(left.load(Ordering::SeqCst), 10_000))),
        );
        let _download = room.claim(PHONE, Need::lasting(150), || space(250)).await;
        room.fits_beside_the_trash(file.as_fd(), 50).await.unwrap();
        let trashing = room.claim(PHONE, borrowed(100), || space(275)).await.unwrap();
        free.store(400, Ordering::SeqCst);
        room.fits_beside_the_trash(file.as_fd(), 50).await.unwrap();
        let mut packing = pin!(room.fits_beside_the_trash(file.as_fd(), 51));
        assert!(waits(packing.as_mut()).await);
        drop(trashing);
        packing.await.unwrap();
    }

    #[tokio::test]
    async fn what_a_claim_writes_while_the_space_is_measured_is_not_missed() {
        let room = fixed(0, 10_000);
        let first = room.claim(PHONE, Need::lasting(50), || space(200)).await.unwrap();
        let progress = first.follow(50, crate::provider::no_progress());
        let measured = || {
            progress(50, None);
            space(200)
        };
        let second = room.try_claim(PHONE, Need::lasting(51), measured).await;
        assert!(second.unwrap().is_none(), "the 50 were not written when measured");
    }

    #[test]
    fn what_was_claimed_may_be_written_into_the_reserve() {
        let f = scratch();
        let ensure = |need| kind(fixed(50, 10_000).ensure_free(f.as_fd(), need));
        assert_eq!([ensure(50), ensure(51)], [None, Some(ErrorKind::NoSpace)]);
    }
}
