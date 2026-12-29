// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::{Error, ErrorKind, Result};
use rustix::event::{poll, PollFd, PollFlags};
use rustix::fd::OwnedFd;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;
use rustix::pipe::{pipe_with, PipeFlags};
use std::collections::HashMap;
use std::hash::Hash;
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

pub const DIR_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Changed(PathBuf),
}

pub(crate) const MAX_WAIT_DELAYS: u32 = 4;

pub(crate) struct Debouncer<K> {
    delay: Duration,
    pending: HashMap<K, (Instant, Instant)>,
}

impl<K: Eq + Hash + Clone> Debouncer<K> {
    pub(crate) fn new(delay: Duration) -> Self {
        Self {
            delay,
            pending: HashMap::new(),
        }
    }

    pub(crate) fn push(&mut self, key: K, now: Instant) {
        self.pending.entry(key).or_insert((now, now)).1 = now;
    }

    fn due_at(&self, (first, last): (Instant, Instant)) -> Instant {
        crate::sys::later(last, self.delay).min(crate::sys::later(
            first,
            self.delay.saturating_mul(MAX_WAIT_DELAYS),
        ))
    }

    pub(crate) fn take_due(&mut self, now: Instant) -> Vec<K> {
        let due: Vec<K> = self
            .pending
            .iter()
            .filter(|(_, times)| self.due_at(**times) <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for k in &due {
            self.pending.remove(k);
        }
        due
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|times| self.due_at(*times)).min()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RawEvent {
    Changed(PathBuf),
    Overflow,
}

const WATCH_MASK: WatchFlags = WatchFlags::ATTRIB
    .union(WatchFlags::CREATE)
    .union(WatchFlags::DELETE)
    .union(WatchFlags::CLOSE_WRITE)
    .union(WatchFlags::MODIFY)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF);

fn watch_error(e: Errno) -> Error {
    match e {
        Errno::NOENT => Error::new(ErrorKind::NotFound, "path to watch does not exist"),
        Errno::NOSPC => Error::new(ErrorKind::Io, "inotify watch limit reached"),
        Errno::MFILE => Error::new(ErrorKind::Io, "inotify instance limit reached"),
        other => Error::from(other),
    }
}

type Watched = Arc<Mutex<HashMap<i32, Vec<PathBuf>>>>;

pub(crate) struct Inotify {
    fd: Arc<OwnedFd>,
    watched: Watched,
    _stop: OwnedFd,
}

impl Inotify {
    pub(crate) fn start() -> Result<(Self, mpsc::Receiver<RawEvent>)> {
        let fd = Arc::new(inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).map_err(watch_error)?);
        let (stop_read, stop_write) = pipe_with(PipeFlags::CLOEXEC)?;
        let watched: Watched = Arc::default();
        let (tx, rx) = mpsc::channel();
        let (reader_fd, reader_watched) = (Arc::clone(&fd), Arc::clone(&watched));
        std::thread::Builder::new()
            .name("lautta-inotify".into())
            .spawn(move || read_events(&reader_fd, &stop_read, &reader_watched, &tx))
            .map_err(|e| {
                Error::new(
                    ErrorKind::Internal,
                    format!("cannot start the inotify thread: {e}"),
                )
            })?;
        Ok((
            Self {
                fd,
                watched,
                _stop: stop_write,
            },
            rx,
        ))
    }

    #[allow(clippy::significant_drop_tightening)]
    pub(crate) fn watch(&self, dir: &Path) -> Result<()> {
        let mut watched = lock(&self.watched);
        let wd = inotify::add_watch(&*self.fd, dir, WATCH_MASK).map_err(watch_error)?;
        let dirs = watched.entry(wd).or_default();
        if !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.to_path_buf());
        }
        Ok(())
    }

    pub(crate) fn unwatch(&self, dir: &Path) {
        let mut watched = lock(&self.watched);
        for dirs in watched.values_mut() {
            dirs.retain(|d| d != dir);
        }
        let unused: Vec<i32> = watched
            .iter()
            .filter(|(_, dirs)| dirs.is_empty())
            .map(|(wd, _)| *wd)
            .collect();
        for wd in unused {
            watched.remove(&wd);
            inotify::remove_watch(&*self.fd, wd).ok();
        }
        drop(watched);
    }
}

fn raw_events(flags: ReadFlags, wd: i32, watched: &HashMap<i32, Vec<PathBuf>>) -> Vec<RawEvent> {
    if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
        vec![RawEvent::Overflow]
    } else if flags.contains(ReadFlags::IGNORED) {
        Vec::new()
    } else {
        let dirs = watched.get(&wd).cloned().unwrap_or_default();
        dirs.into_iter().map(RawEvent::Changed).collect()
    }
}

fn read_events(fd: &OwnedFd, stop: &OwnedFd, watched: &Watched, tx: &mpsc::Sender<RawEvent>) {
    let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
    loop {
        let mut fds = [PollFd::new(fd, PollFlags::IN), PollFd::new(stop, PollFlags::IN)];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(e) => {
                log::warn!("file watch error: {e}");
                return;
            }
        }
        if !fds[1].revents().is_empty() {
            return;
        }
        let mut reader = inotify::Reader::new(fd, &mut buf);
        loop {
            let event = match reader.next() {
                Ok(event) => event,
                Err(Errno::AGAIN) => break,
                Err(Errno::INTR) => continue,
                Err(e) => {
                    log::warn!("file watch error: {e}");
                    return;
                }
            };
            let raws = raw_events(event.events(), event.wd(), &lock(watched));
            if raws.into_iter().any(|raw| tx.send(raw).is_err()) {
                return;
            }
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

pub(crate) fn spawn_worker<K, C, E>(raw: mpsc::Receiver<RawEvent>, delay: Duration, classify: C, mut emit: E)
where
    K: Eq + Hash + Clone + Send + 'static,
    C: Fn(&RawEvent) -> Vec<K> + Send + 'static,
    E: FnMut(K) -> bool + Send + 'static,
{
    let spawned = std::thread::Builder::new()
        .name("lautta-watch".into())
        .spawn(move || {
            let mut debounce = Debouncer::new(delay);
            loop {
                let got = match debounce.next_deadline() {
                    None => raw.recv().map_err(|_cause| RecvTimeoutError::Disconnected),
                    Some(d) => raw.recv_timeout(d.saturating_duration_since(Instant::now())),
                };
                match got {
                    Ok(event) => {
                        let now = Instant::now();
                        for key in classify(&event) {
                            debounce.push(key, now);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                for key in debounce.take_due(Instant::now()) {
                    if !emit(key) {
                        return;
                    }
                }
            }
        });
    if let Err(e) = spawned {
        log::error!("cannot start the watch thread: {e}");
    }
}

type Subscribers = HashMap<PathBuf, Vec<(u64, UnboundedSender<WatchEvent>)>>;

#[derive(Clone)]
pub struct DirWatcher {
    shared: Arc<Shared>,
}

crate::opaque_debug!(DirWatcher);

struct Shared {
    watcher: Inotify,
    subs: Arc<Mutex<Subscribers>>,
    next_id: AtomicU64,
}

pub struct DirWatch {
    shared: Arc<Shared>,
    dir: PathBuf,
    id: u64,
}

crate::opaque_debug!(DirWatch);

impl DirWatcher {
    pub fn new(debounce: Duration) -> Result<Self> {
        let (watcher, raw) = Inotify::start()?;
        let subs: Arc<Mutex<Subscribers>> = Arc::default();
        let classify_subs = Arc::clone(&subs);
        let emit_subs = Arc::clone(&subs);
        spawn_worker(
            raw,
            debounce,
            move |ev| dirs_touched(&lock(&classify_subs), ev),
            move |dir: PathBuf| {
                if let Some(list) = lock(&emit_subs).get(&dir) {
                    for (_, tx) in list {
                        tx.send(WatchEvent::Changed(dir.clone())).ok();
                    }
                }
                true
            },
        );
        Ok(Self {
            shared: Arc::new(Shared {
                watcher,
                subs,
                next_id: AtomicU64::new(0),
            }),
        })
    }

    pub fn watch(&self, dir: &Path) -> Result<(DirWatch, UnboundedReceiver<WatchEvent>)> {
        let mut subs = lock(&self.shared.subs);
        if !subs.contains_key(dir) {
            self.shared.watcher.watch(dir)?;
        }
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = unbounded_channel();
        subs.entry(dir.to_path_buf()).or_default().push((id, tx));
        drop(subs);
        let watch = DirWatch {
            shared: Arc::clone(&self.shared),
            dir: dir.to_path_buf(),
            id,
        };
        Ok((watch, rx))
    }

    #[must_use]
    pub fn watched(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = lock(&self.shared.subs).keys().cloned().collect();
        v.sort();
        v
    }
}

impl Drop for DirWatch {
    #[allow(clippy::significant_drop_tightening)]
    fn drop(&mut self) {
        let mut subs = lock(&self.shared.subs);
        let Some(list) = subs.get_mut(&self.dir) else {
            return;
        };
        list.retain(|(id, _)| *id != self.id);
        if !list.is_empty() {
            return;
        }
        subs.remove(&self.dir);
        self.shared.watcher.unwatch(&self.dir);
    }
}

fn dirs_touched<V>(watched: &HashMap<PathBuf, V>, ev: &RawEvent) -> Vec<PathBuf> {
    match ev {
        RawEvent::Overflow => watched.keys().cloned().collect(),
        RawEvent::Changed(dir) if watched.contains_key(dir) => vec![dir.clone()],
        RawEvent::Changed(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const SHORT: Duration = Duration::from_millis(80);

    async fn next<T>(rx: &mut UnboundedReceiver<T>, secs: u64) -> Option<T> {
        tokio::time::timeout(Duration::from_secs(secs), rx.recv())
            .await
            .ok()
            .flatten()
    }

    async fn closed<T>(rx: &mut UnboundedReceiver<T>) -> bool {
        let got = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await;
        matches!(got, Ok(None))
    }

    async fn silent<T>(rx: &mut UnboundedReceiver<T>, ms: u64) -> bool {
        tokio::time::timeout(Duration::from_millis(ms), rx.recv())
            .await
            .is_err()
    }

    #[test]
    fn debouncer_waits_for_quiet_and_restarts_on_new_events() {
        let t0 = Instant::now();
        let mut d = Debouncer::new(Duration::from_millis(100));
        assert!(d.is_empty() && d.next_deadline().is_none());
        d.push("a", t0);
        assert!(d.take_due(t0 + Duration::from_millis(99)).is_empty());
        d.push("a", t0 + Duration::from_millis(90));
        assert!(
            d.take_due(t0 + Duration::from_millis(150)).is_empty(),
            "burst extends the wait"
        );
        assert_eq!(d.next_deadline(), Some(t0 + Duration::from_millis(190)));
        assert_eq!(d.take_due(t0 + Duration::from_millis(190)), ["a"]);
        assert!(d.is_empty());
        assert!(
            d.take_due(t0 + Duration::from_secs(5)).is_empty(),
            "reported once"
        );
    }

    #[test]
    fn a_steady_stream_of_events_still_fires_once_the_longest_wait_has_passed() {
        let t0 = Instant::now();
        let delay = Duration::from_millis(100);
        let mut d = Debouncer::new(delay);
        let longest = delay * MAX_WAIT_DELAYS;
        let mut fired = Vec::new();
        for step in 0..12 {
            let now = t0 + Duration::from_millis(50) * step;
            d.push("a", now);
            if !d.take_due(now).is_empty() {
                fired.push(now - t0);
            }
        }
        assert_eq!(fired, [longest], "events every 50 ms, quiet never comes");
        assert_eq!(
            d.next_deadline(),
            Some(t0 + longest + Duration::from_millis(50) * 3 + delay),
            "the next round waits for quiet again"
        );
    }

    #[test]
    fn debouncer_keys_are_independent() {
        let t0 = Instant::now();
        let mut d = Debouncer::new(Duration::from_millis(100));
        d.push(1, t0);
        d.push(2, t0 + Duration::from_millis(60));
        assert_eq!(d.take_due(t0 + Duration::from_millis(110)), [1]);
        assert_eq!(d.next_deadline(), Some(t0 + Duration::from_millis(160)));
        assert_eq!(d.take_due(t0 + Duration::from_millis(160)), [2]);
    }

    #[test]
    fn raw_events_map_to_their_watched_folder() {
        let watched: HashMap<PathBuf, u8> = [(PathBuf::from("/w/a"), 1), (PathBuf::from("/w/b"), 2)].into();
        let touched = |e: RawEvent| dirs_touched(&watched, &e);
        assert_eq!(
            touched(RawEvent::Changed(PathBuf::from("/w/a"))),
            [PathBuf::from("/w/a")]
        );
        assert_eq!(
            touched(RawEvent::Changed(PathBuf::from("/w/b"))),
            [PathBuf::from("/w/b")]
        );
        assert!(touched(RawEvent::Changed(PathBuf::from("/w/c"))).is_empty());
        assert!(touched(RawEvent::Changed(PathBuf::from("/w/a/sub"))).is_empty());
    }

    #[test]
    fn overflow_marks_every_folder_changed() {
        let watched: HashMap<PathBuf, u8> = [(PathBuf::from("/w/a"), 1), (PathBuf::from("/w/b"), 2)].into();
        let mut got = dirs_touched(&watched, &RawEvent::Overflow);
        got.sort();
        assert_eq!(got, [PathBuf::from("/w/a"), PathBuf::from("/w/b")]);
    }

    #[test]
    fn kernel_events_name_every_path_of_their_folder() {
        let a = PathBuf::from("/w/a");
        let link = PathBuf::from("/w/link-to-a");
        let watched: HashMap<i32, Vec<PathBuf>> = [(1, vec![a.clone(), link.clone()]), (2, vec![])].into();
        assert_eq!(
            raw_events(ReadFlags::CREATE, 1, &watched),
            [RawEvent::Changed(a), RawEvent::Changed(link)]
        );
        assert!(
            raw_events(ReadFlags::CREATE, 3, &watched).is_empty(),
            "unknown watch"
        );
        assert!(
            raw_events(ReadFlags::IGNORED, 1, &watched).is_empty(),
            "watch went away"
        );
        assert_eq!(
            raw_events(ReadFlags::QUEUE_OVERFLOW, -1, &watched),
            [RawEvent::Overflow]
        );
    }

    #[test]
    fn watch_failures_say_what_ran_out() {
        assert_eq!(watch_error(Errno::NOENT).kind, ErrorKind::NotFound);
        let full = watch_error(Errno::NOSPC);
        assert_eq!(
            (full.kind, full.message.as_str()),
            (ErrorKind::Io, "inotify watch limit reached")
        );
        let instances = watch_error(Errno::MFILE);
        assert_eq!(
            (instances.kind, instances.message.as_str()),
            (ErrorKind::Io, "inotify instance limit reached")
        );
        assert_eq!(watch_error(Errno::ACCESS).kind, ErrorKind::PermissionDenied);
    }

    #[test]
    fn the_inotify_thread_ends_once_its_handle_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let (inotify, raw) = Inotify::start().unwrap();
        inotify.watch(d.path()).unwrap();
        one_change(&d.path().join("sub"));
        assert_eq!(
            raw.recv_timeout(Duration::from_secs(30)),
            Ok(RawEvent::Changed(d.path().to_path_buf())),
            "the thread has read a batch of events"
        );
        drop(inotify);
        assert_eq!(
            raw.recv_timeout(Duration::from_secs(30)),
            Err(RecvTimeoutError::Disconnected),
            "the reader thread closes its channel"
        );
    }

    #[test]
    fn an_unwatched_folder_reports_nothing_more() {
        let d = tempfile::tempdir().unwrap();
        let (gone, kept) = (d.path().join("gone"), d.path().join("kept"));
        std::fs::create_dir(&gone).unwrap();
        std::fs::create_dir(&kept).unwrap();
        let (inotify, raw) = Inotify::start().unwrap();
        inotify.watch(&gone).unwrap();
        inotify.watch(&kept).unwrap();
        inotify.unwatch(&gone);
        one_change(&gone.join("sub"));
        one_change(&kept.join("sub"));
        assert_eq!(
            raw.recv_timeout(Duration::from_secs(30)),
            Ok(RawEvent::Changed(kept)),
            "the change in the unwatched folder came first but is not reported"
        );
    }

    #[tokio::test]
    async fn a_folder_seen_through_a_link_keeps_its_other_watch() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real");
        let link = d.path().join("link");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (through_link, _rx_link) = w.watch(&link).unwrap();
        let (_direct, mut rx) = w.watch(&real).unwrap();
        drop(through_link);
        std::fs::write(real.join("x"), "x").unwrap();
        assert_eq!(next(&mut rx, 30).await, Some(WatchEvent::Changed(real.clone())));
    }

    fn one_change(path: &Path) {
        std::fs::create_dir(path).unwrap();
    }

    #[allow(clippy::unnecessary_wraps)]
    fn changed(dir: &tempfile::TempDir) -> Option<WatchEvent> {
        Some(WatchEvent::Changed(dir.path().to_path_buf()))
    }

    #[tokio::test]
    async fn dir_watcher_reports_a_burst_once() {
        let d = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(Duration::from_secs(2)).unwrap();
        let (_watch, mut rx) = w.watch(d.path()).unwrap();
        for i in 0..10 {
            std::fs::write(d.path().join(format!("f{i}")), "x").unwrap();
        }
        assert_eq!(next(&mut rx, 30).await, changed(&d));
        assert!(silent(&mut rx, 500).await, "the burst must collapse to one event");
    }

    async fn sees(act: impl FnOnce(&Path)) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("old"), "x").unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (_watch, mut rx) = w.watch(d.path()).unwrap();
        act(d.path());
        assert_eq!(next(&mut rx, 30).await, changed(&d));
    }

    #[tokio::test]
    async fn dir_watcher_sees_create_remove_rename_and_write() {
        sees(|d| std::fs::write(d.join("new"), "x").unwrap()).await;
        sees(|d| std::fs::rename(d.join("old"), d.join("renamed")).unwrap()).await;
        sees(|d| std::fs::remove_file(d.join("old")).unwrap()).await;
        sees(|d| {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(d.join("old"))
                .unwrap();
            f.write_all(b"more").unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn dir_watcher_keeps_folders_apart_and_is_not_recursive() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::create_dir(a.path().join("sub")).unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (_wa, mut rx_a) = w.watch(a.path()).unwrap();
        let (_wb, mut rx_b) = w.watch(b.path()).unwrap();
        let mut both = vec![a.path().to_path_buf(), b.path().to_path_buf()];
        both.sort();
        assert_eq!(w.watched(), both);
        std::fs::write(b.path().join("x"), "x").unwrap();
        assert_eq!(next(&mut rx_b, 30).await, changed(&b));
        assert!(silent(&mut rx_a, 300).await, "only the changed folder hears it");
        std::fs::write(a.path().join("sub/deep"), "x").unwrap();
        assert!(silent(&mut rx_a, 400).await, "grandchildren are not watched");
    }

    #[tokio::test]
    async fn watches_of_one_folder_share_it_until_the_last_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (first, mut rx1) = w.watch(d.path()).unwrap();
        let (second, mut rx2) = w.watch(d.path()).unwrap();
        assert_eq!(w.watched(), [d.path().to_path_buf()]);
        one_change(&d.path().join("x"));
        assert_eq!(next(&mut rx1, 30).await, changed(&d));
        assert_eq!(next(&mut rx2, 30).await, changed(&d));
        drop(first);
        assert!(closed(&mut rx1).await, "dropped watch closes its channel");
        assert_eq!(w.watched(), [d.path().to_path_buf()]);
        one_change(&d.path().join("y"));
        assert_eq!(next(&mut rx2, 30).await, changed(&d));
        drop(second);
        assert!(w.watched().is_empty());
        assert!(closed(&mut rx2).await);
    }

    #[tokio::test]
    async fn folder_can_be_watched_again_after_its_last_watch_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        drop(w.watch(d.path()).unwrap());
        let (_watch, mut rx) = w.watch(d.path()).unwrap();
        std::fs::write(d.path().join("x"), "x").unwrap();
        assert_eq!(next(&mut rx, 30).await, changed(&d));
    }

    #[tokio::test]
    async fn dropped_receiver_does_not_stop_other_watches() {
        let a = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (_gone, rx_gone) = w.watch(a.path()).unwrap();
        drop(rx_gone);
        let (_kept, mut rx) = w.watch(a.path()).unwrap();
        one_change(&a.path().join("x"));
        assert_eq!(next(&mut rx, 30).await, changed(&a));
        one_change(&a.path().join("y"));
        assert_eq!(next(&mut rx, 30).await, changed(&a));
    }

    #[tokio::test]
    async fn watch_outlives_its_watcher_handle() {
        let d = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (_watch, mut rx) = w.watch(d.path()).unwrap();
        drop(w);
        std::fs::write(d.path().join("x"), "x").unwrap();
        assert_eq!(next(&mut rx, 30).await, changed(&d));
    }

    #[tokio::test]
    async fn removed_folder_reports_and_drops_cleanly() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("gone");
        std::fs::create_dir(&dir).unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (watch, mut rx) = w.watch(&dir).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(next(&mut rx, 30).await, Some(WatchEvent::Changed(dir.clone())));
        drop(watch);
        assert!(w.watched().is_empty());
    }

    #[tokio::test]
    async fn watching_a_missing_folder_is_not_found() {
        let d = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let err = w.watch(&d.path().join("missing")).err().unwrap();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert!(w.watched().is_empty());
    }

    #[tokio::test]
    async fn dir_watcher_handles_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let w = DirWatcher::new(SHORT).unwrap();
        let (_watch, mut rx) = w.watch(d.path()).unwrap();
        std::fs::write(d.path().join(std::ffi::OsStr::from_bytes(b"\xff\xfe")), "x").unwrap();
        assert!(next(&mut rx, 30).await.is_some());
    }

    #[test]
    fn the_worker_ends_once_its_consumer_is_gone() {
        struct Ended(mpsc::Sender<()>);
        impl Drop for Ended {
            fn drop(&mut self) {
                self.0.send(()).ok();
            }
        }
        let (raw_tx, raw) = mpsc::channel();
        let (ended_tx, ended) = mpsc::channel();
        let guard = Ended(ended_tx);
        spawn_worker(
            raw,
            Duration::ZERO,
            |_: &RawEvent| vec![()],
            move |()| {
                let _ = &guard;
                false
            },
        );
        raw_tx.send(RawEvent::Overflow).unwrap();
        ended
            .recv_timeout(Duration::from_secs(30))
            .expect("worker thread returns once emit reports no consumer");
        drop(raw_tx);
    }

    #[test]
    fn the_worker_ends_once_its_watcher_is_gone() {
        let (ended_tx, ended) = mpsc::channel::<()>();
        let (raw_tx, raw) = mpsc::channel::<RawEvent>();
        spawn_worker(
            raw,
            Duration::ZERO,
            |_: &RawEvent| Vec::<()>::new(),
            move |()| {
                let _ = &ended_tx;
                true
            },
        );
        drop(raw_tx);
        assert_eq!(
            ended.recv_timeout(Duration::from_secs(30)),
            Err(RecvTimeoutError::Disconnected),
            "worker thread returns once the raw channel closes"
        );
    }
}
