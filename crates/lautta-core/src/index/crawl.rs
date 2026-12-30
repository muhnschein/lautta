// SPDX-License-Identifier: LGPL-2.1-or-later

use super::store::{Folder, IndexStore, RootInfo, RootState};
use crate::entry::{cap, Entry};
use crate::error::{Error, ErrorKind, Result};
use crate::provider::{FolderCheck, KnownFolder, Lane, Provider, RACY_MS};
use crate::vpath::VPath;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

const BATCH: usize = 64;
const NO_PASS: i64 = -1;
const ETAG: u8 = b'e';
const DATE: u8 = b'm';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrawlOutcome {
    Done,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrawlEvent {
    Folder { root: i64, path: VPath, listed: bool },
    Skipped { root: i64, path: VPath, folders: usize },
    Ready { root: i64 },
}

#[must_use]
pub fn version_of(entry: &Entry, now_ms: i64) -> Option<Vec<u8>> {
    if let Some(etag) = entry.etag.as_ref().filter(|e| !e.is_empty()) {
        return Some([&[ETAG][..], etag].concat());
    }
    let mtime = entry.modified_ms()?;
    if mtime < 0 || mtime > now_ms.saturating_sub(RACY_MS) {
        return None;
    }
    Some([&[DATE][..], &mtime.to_be_bytes()].concat())
}

pub fn known_folder(folder: &Folder) -> KnownFolder {
    let (etag, modified_ms) = match folder.version.as_deref() {
        Some([ETAG, etag @ ..]) if !etag.is_empty() => (Some(etag.to_vec()), None),
        Some([DATE, date @ ..]) => (None, <[u8; 8]>::try_from(date).ok().map(i64::from_be_bytes)),
        _ => (None, None),
    };
    KnownFolder {
        path: folder.path.clone(),
        etag,
        modified_ms,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Go,
    Empty,
    Stop,
}

#[derive(Clone, Copy)]
struct Step<'a> {
    pass: i64,
    deep: bool,
    now: i64,
    seen: (&'a str, u64),
}

pub struct Crawl<'a> {
    pub store: &'a IndexStore,
    pub provider: &'a dyn Provider,
    pub stop: &'a AtomicBool,
    pub now_ms: &'a (dyn Fn() -> i64 + Send + Sync),
    pub events: Option<&'a (dyn Fn(CrawlEvent) + Send + Sync)>,
}

crate::opaque_debug!(Crawl<'_>);

impl Crawl<'_> {
    fn emit(&self, event: CrawlEvent) {
        if let Some(events) = self.events {
            events(event);
        }
    }

    pub async fn run(&self, root: &RootInfo) -> Result<CrawlOutcome> {
        let topping_up = AtomicBool::new(false);
        let begun = AtomicI64::new(NO_PASS);
        let out = self.pass(root, &topping_up, &begun).await;
        let Err(e) = &out else {
            return out;
        };
        let pass = begun.load(Ordering::Relaxed);
        let failed = if pass == NO_PASS {
            self.store
                .set_state(root.id, RootState::Failed, Some(&e.to_string()))
                .map(|()| true)
        } else if topping_up.load(Ordering::Relaxed) {
            self.store.is_current(root.id, pass)
        } else {
            self.store.fail_pass(root.id, pass, &e.to_string())
        };
        match failed {
            Ok(false) => Ok(CrawlOutcome::Stopped),
            Ok(true) => out,
            Err(unsaved) => {
                log::info!("index state of {} not saved: {unsaved}", root.location);
                out
            }
        }
    }

    async fn pass(&self, root: &RootInfo, top_up: &AtomicBool, begun: &AtomicI64) -> Result<CrawlOutcome> {
        let (pass, topping_up) = self.store.begin_pass_or_top_up(root.id)?;
        top_up.store(topping_up, Ordering::Relaxed);
        begun.store(pass, Ordering::Relaxed);
        if !topping_up {
            self.store.set_state(root.id, RootState::Crawling, None)?;
        }
        let deep = self
            .provider
            .known_capabilities()
            .await
            .raw
            .contains(cap::DEEP_ETAGS);
        loop {
            if self.check_top(root, pass, deep).await? == Turn::Stop {
                return Ok(CrawlOutcome::Stopped);
            }
            loop {
                match self.check_batch(root, pass, deep).await? {
                    Turn::Go => {}
                    Turn::Empty => break,
                    Turn::Stop => return Ok(CrawlOutcome::Stopped),
                }
            }
            if self.store.root_folder(root.id)?.1 >= pass {
                break;
            }
        }
        if self.stop.load(Ordering::Relaxed) {
            return Ok(CrawlOutcome::Stopped);
        }
        let finished = if topping_up {
            self.store.finish_top_up(root.id, pass)?
        } else {
            self.store.finish_pass(root.id, pass, (self.now_ms)())?
        };
        if !finished {
            return Ok(CrawlOutcome::Stopped);
        }
        self.emit(CrawlEvent::Ready { root: root.id });
        Ok(CrawlOutcome::Done)
    }

    async fn check_top(&self, root: &RootInfo, pass: i64, deep: bool) -> Result<Turn> {
        let (top, checked) = self.store.root_folder(root.id)?;
        if checked >= pass {
            return Ok(Turn::Go);
        }
        let now = (self.now_ms)();
        let seen = (root.location.as_str(), self.store.changes(&root.location));
        let first = self
            .provider
            .check_folders(&[known_folder(&top)], now, Lane::Bulk)
            .await
            .map(|mut checks| checks.pop());
        if self.stop.load(Ordering::Relaxed) {
            return Ok(Turn::Stop);
        }
        let check = match first {
            Ok(Some(FolderCheck::Failed(e))) | Err(e) => return Err(e),
            Ok(Some(check)) => check,
            Ok(None) => {
                return Err(Error::new(
                    ErrorKind::ProtocolError,
                    "no answer for the top folder",
                ))
            }
        };
        let step = Step {
            pass,
            deep,
            now,
            seen,
        };
        let Some(mark) = self.apply(root, top, check, &step)? else {
            return Ok(Turn::Stop);
        };
        let marked = self
            .store
            .mark_checked_since(root.id, &root.path, pass, Some(seen), &[mark])?;
        Ok(if marked { Turn::Go } else { Turn::Stop })
    }

    async fn check_batch(&self, root: &RootInfo, pass: i64, deep: bool) -> Result<Turn> {
        let mut batch = self.store.pending_folders(root.id, pass, BATCH)?;
        let Some(level) = batch.iter().map(|f| f.path.depth()).min() else {
            return Ok(Turn::Empty);
        };
        batch.retain(|f| f.path.depth() == level);
        if self.stop.load(Ordering::Relaxed) {
            return Ok(Turn::Stop);
        }
        let known: Vec<KnownFolder> = batch.iter().map(known_folder).collect();
        let now = (self.now_ms)();
        let seen = (root.location.as_str(), self.store.changes(&root.location));
        let checks = self.provider.check_folders(&known, now, Lane::Bulk).await;
        if self.stop.load(Ordering::Relaxed) {
            return Ok(Turn::Stop);
        }
        let mut checks = checks?.into_iter();
        let step = Step {
            pass,
            deep,
            now,
            seen,
        };
        let mut marks = Vec::with_capacity(batch.len());
        for folder in batch {
            let check = checks.next().unwrap_or_else(|| {
                FolderCheck::Failed(Error::new(ErrorKind::ProtocolError, "no answer for a folder"))
            });
            match self.apply(root, folder, check, &step) {
                Ok(Some(mark)) => marks.push(mark),
                Ok(None) => return Ok(Turn::Stop),
                Err(e) => {
                    self.store
                        .mark_checked_since(root.id, &root.path, pass, Some(seen), &marks)
                        .ok();
                    return Err(e);
                }
            }
        }
        let marked = self
            .store
            .mark_checked_since(root.id, &root.path, pass, Some(seen), &marks)?;
        Ok(if marked { Turn::Go } else { Turn::Stop })
    }

    fn apply(
        &self,
        root: &RootInfo,
        folder: Folder,
        check: FolderCheck,
        step: &Step<'_>,
    ) -> Result<Option<(VPath, Option<Vec<u8>>)>> {
        let Step {
            pass,
            deep,
            now,
            seen,
        } = *step;
        let (entry, listed) = match check {
            FolderCheck::Failed(_) => return Ok(Some((folder.path, None))),
            FolderCheck::Unchanged(entry) => (entry, false),
            FolderCheck::Listed(entry, children) => {
                if !self
                    .store
                    .replace_listed(root.id, pass, &folder.path, &children)?
                {
                    return Ok(None);
                }
                (entry, true)
            }
        };
        let unchanged = self.store.changes(seen.0) == seen.1;
        if !listed && deep && unchanged && entry.etag.as_ref().is_some_and(|e| !e.is_empty()) {
            let folders = self.store.mark_subtree_checked(root.id, &folder.path, pass)?;
            self.emit(CrawlEvent::Skipped {
                root: root.id,
                path: folder.path.clone(),
                folders,
            });
        }
        self.emit(CrawlEvent::Folder {
            root: root.id,
            path: folder.path.clone(),
            listed,
        });
        Ok(Some((folder.path, version_of(&entry, now))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Capabilities;
    use crate::provider::memory::MemoryProvider;
    use std::sync::Mutex;

    const NOW: i64 = 1_800_000_000_000;
    const OLD: i64 = 1_700_000_000_000;

    struct Rig {
        _dir: tempfile::TempDir,
        store: IndexStore,
        mem: MemoryProvider,
        root: RootInfo,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexStore::open(&dir.path().join("names.db")).unwrap();
        let mem = MemoryProvider::new(Capabilities::with(&[]));
        mem.add_file("a/note-a.txt", b"x", OLD);
        mem.add_file("a/deep/note-deep.txt", b"x", OLD);
        mem.add_file("b/note-b.txt", b"x", OLD);
        mem.add_file("note-top.txt", b"x", OLD);
        for d in ["", "a", "a/deep", "b"] {
            mem.set_mtime(d, OLD);
        }
        let root = store.root("l", &VPath::root()).unwrap();
        Rig {
            _dir: dir,
            store,
            mem,
            root,
        }
    }

    async fn crawl(r: &Rig, stop: &AtomicBool) -> (Result<CrawlOutcome>, Vec<String>) {
        crawl_at(r, stop, &|| NOW, &|_| {}).await
    }

    async fn crawl_at(
        r: &Rig,
        stop: &AtomicBool,
        now: &(dyn Fn() -> i64 + Send + Sync),
        seen: &(dyn Fn(&VPath) + Send + Sync),
    ) -> (Result<CrawlOutcome>, Vec<String>) {
        let lists = Mutex::new(Vec::new());
        let events = |e: CrawlEvent| {
            if let CrawlEvent::Folder { path, listed, .. } = e {
                seen(&path);
                if listed {
                    lists.lock().unwrap().push(path.display());
                }
            }
        };
        let out = Crawl {
            store: &r.store,
            provider: &r.mem,
            stop,
            now_ms: now,
            events: Some(&events),
        }
        .run(&r.root)
        .await;
        let mut listed = lists.into_inner().unwrap();
        listed.sort();
        (out, listed)
    }

    fn names(r: &Rig, text: &str) -> Vec<String> {
        let mut out = crate::index::store::names_containing(&r.store, r.root.id, text);
        out.sort();
        out
    }

    fn list_calls(r: &Rig) -> usize {
        r.mem.calls().iter().filter(|c| c.starts_with("list ")).count()
    }

    #[tokio::test]
    async fn a_first_crawl_lists_every_folder_once() {
        let r = rig();
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(listed, vec!["", "a", "a/deep", "b"]);
        assert_eq!(list_calls(&r), 4);
        assert_eq!(
            names(&r, "note"),
            vec![
                "a/deep/note-deep.txt",
                "a/note-a.txt",
                "b/note-b.txt",
                "note-top.txt"
            ]
        );
        assert_eq!(
            r.store.root_info(r.root.id).unwrap().unwrap().state,
            RootState::Ready
        );
    }

    #[tokio::test]
    async fn an_unchanged_tree_is_only_stat_ed_and_a_changed_folder_listed_again() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        let before = list_calls(&r);
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert!(listed.is_empty(), "nothing changed, nothing listed: {listed:?}");
        assert_eq!(list_calls(&r), before);
        r.mem.add_file("a/deep/new-note.txt", b"x", OLD);
        r.mem.set_mtime("a/deep", OLD + 5_000);
        let (_, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(listed, vec!["a/deep"], "only the changed folder");
        assert!(names(&r, "new-note").contains(&"a/deep/new-note.txt".to_owned()));
    }

    #[tokio::test]
    async fn a_folder_changed_just_now_is_listed_again_next_time() {
        let r = rig();
        r.mem.set_mtime("b", NOW - RACY_MS / 2);
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        let (_, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(listed, vec!["b"], "a racy date is never trusted");
    }

    #[tokio::test]
    async fn a_folder_racy_at_check_time_is_listed_again_however_long_the_batch_took() {
        let r = rig();
        r.mem.set_mtime("b", NOW - RACY_MS / 2);
        let late = AtomicBool::new(false);
        let now = || {
            if late.load(Ordering::Relaxed) {
                NOW + 60_000
            } else {
                NOW
            }
        };
        let seen = |path: &VPath| {
            if path.display() == "a" {
                late.store(true, Ordering::Relaxed);
            }
        };
        crawl_at(&r, &AtomicBool::new(false), &now, &seen)
            .await
            .0
            .unwrap();
        let (_, listed) = crawl_at(&r, &AtomicBool::new(false), &now, &|_| {}).await;
        assert_eq!(listed, vec!["b"], "b was racy when it was checked");
    }

    #[tokio::test]
    async fn a_stored_folder_no_path_can_hold_does_not_stop_later_passes() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.store.add_stored_folder(r.root.id, b"", b"x\0y");
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("a/deep/new-note.txt", b"x", OLD);
        r.mem.set_mtime("a/deep", OLD + 5_000);
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(listed, vec!["a/deep"]);
    }

    #[tokio::test]
    async fn folders_marked_changed_are_listed_again_and_keep_the_check_time() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("b/quiet-note.txt", b"x", OLD);
        r.mem.set_mtime("b", OLD);
        assert!(r.store.mark_changed("l", &[VPath::parse(b"b").unwrap()]).unwrap());
        let later = || NOW + 60_000;
        let (out, listed) = crawl_at(&r, &AtomicBool::new(false), &later, &|_| {}).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(listed, vec!["b"], "only the marked folder");
        assert_eq!(names(&r, "quiet-note"), vec!["b/quiet-note.txt"]);
        let ready = r.store.ready_root("l", &VPath::root()).unwrap();
        assert_eq!(
            ready.checked_ms,
            Some(NOW),
            "a top-up does not put off the next full check"
        );
        r.mem.add_file("top-quiet.txt", b"x", OLD);
        r.mem.set_mtime("", OLD);
        assert!(r.store.mark_changed("l", &[VPath::root()]).unwrap());
        let (_, listed) = crawl_at(&r, &AtomicBool::new(false), &later, &|_| {}).await;
        assert_eq!(listed, vec![""]);
        assert_eq!(names(&r, "top-quiet"), vec!["top-quiet.txt"]);
        let (_, listed) = crawl_at(&r, &AtomicBool::new(false), &later, &|_| {}).await;
        assert!(listed.is_empty(), "a full pass again: {listed:?}");
        assert_eq!(
            r.store.ready_root("l", &VPath::root()).unwrap().checked_ms,
            Some(NOW + 60_000)
        );
        assert!(!r.store.mark_changed("other", &[VPath::root()]).unwrap());
    }

    #[tokio::test]
    async fn a_stopped_or_failed_top_up_still_keeps_the_check_time() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("b/quiet-note.txt", b"x", OLD);
        r.mem.set_mtime("b", OLD);
        r.store
            .mark_changed("l", &[VPath::root(), VPath::parse(b"b").unwrap()])
            .unwrap();
        let later = || NOW + 60_000;
        r.mem
            .fail_next("stat", "", Error::kind(ErrorKind::ConnectionLost));
        let (out, _) = crawl_at(&r, &AtomicBool::new(false), &later, &|_| {}).await;
        assert_eq!(out.unwrap_err().kind, ErrorKind::ConnectionLost);
        assert_eq!(
            r.store.root_info(r.root.id).unwrap().unwrap().state,
            RootState::Ready,
            "search keeps answering from the place"
        );
        let stop = AtomicBool::new(false);
        let seen = |path: &VPath| {
            if path.is_root() {
                stop.store(true, Ordering::Relaxed);
            }
        };
        let (out, _) = crawl_at(&r, &stop, &later, &seen).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
        let (out, listed) = crawl_at(&r, &AtomicBool::new(false), &later, &|_| {}).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert!(listed.contains(&"b".to_owned()), "{listed:?}");
        assert_eq!(names(&r, "quiet-note"), vec!["b/quiet-note.txt"]);
        assert_eq!(
            r.store.ready_root("l", &VPath::root()).unwrap().checked_ms,
            Some(NOW),
            "no full check happened"
        );
    }

    #[tokio::test]
    async fn a_crawl_stopped_while_folders_are_checked_writes_nothing_for_them() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("b/late-note.txt", b"x", OLD);
        r.mem.set_mtime("b", OLD + 5_000);
        let hold = r.mem.hold_next("stat", "b");
        let stop = AtomicBool::new(false);
        let control = async {
            hold.reached.await.unwrap();
            stop.store(true, Ordering::Relaxed);
            hold.release.send(()).ok();
        };
        let ((out, listed), ()) = tokio::join!(crawl(&r, &stop), control);
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
        assert!(listed.is_empty(), "{listed:?}");
        let (_, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(listed, vec!["b"]);
        r.mem.add_file("late-top.txt", b"x", OLD);
        r.mem.set_mtime("", OLD + 5_000);
        let hold = r.mem.hold_next("stat", "");
        let stop = AtomicBool::new(false);
        let control = async {
            hold.reached.await.unwrap();
            stop.store(true, Ordering::Relaxed);
            hold.release.send(()).ok();
        };
        let ((out, listed), ()) = tokio::join!(crawl(&r, &stop), control);
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
        assert!(listed.is_empty(), "the top folder too: {listed:?}");
        let (_, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(listed, vec![""]);
    }

    #[tokio::test]
    async fn a_crawl_overtaken_by_a_newer_pass_stops_and_writes_nothing() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("b/new/new-note.txt", b"x", OLD);
        r.mem.set_mtime("b/new", OLD);
        r.mem.set_mtime("b", OLD + 5_000);
        let hold = r.mem.hold_next("stat", "b");
        let control = async {
            hold.reached.await.unwrap();
            let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
            assert_eq!(
                (out.unwrap(), listed),
                (CrawlOutcome::Done, vec!["b".into(), "b/new".into()])
            );
            r.store.begin_pass(r.root.id).unwrap();
            r.mem.add_file("b/newer/newer-note.txt", b"x", OLD);
            r.mem.set_mtime("b/newer", OLD);
            r.mem.set_mtime("b", OLD + 9_000);
            hold.release.send(()).ok();
        };
        let newer = r.mem.hold_next("stat", "b/newer");
        let (newer_reached, newer_release) = (newer.reached, newer.release);
        let stop = AtomicBool::new(false);
        let overtaken = async {
            tokio::select! {
                out = crawl(&r, &stop) => out,
                _ = newer_reached => panic!("the overtaken crawl went on to folders of the newer pass"),
            }
        };
        let ((out, listed), ()) = tokio::join!(overtaken, control);
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
        assert!(listed.is_empty(), "{listed:?}");
        let names: Vec<Vec<u8>> = r
            .store
            .children(r.root.id, &VPath::parse(b"b").unwrap())
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(!names.contains(&b"newer".to_vec()), "{names:?}");
        newer_release.send(()).ok();
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(
            (out.unwrap(), listed),
            (CrawlOutcome::Done, vec!["b".into(), "b/newer".into()])
        );
    }

    #[tokio::test]
    async fn a_crawl_from_before_a_rebuild_stops_at_its_next_folders() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        let hold = r.mem.hold_next("stat", "a");
        let gone = r.mem.hold_next("stat", "gone");
        let control = async {
            hold.reached.await.unwrap();
            r.store.rebuild().unwrap();
            r.store
                .replace_folder(
                    r.root.id,
                    &VPath::root(),
                    &[Entry::new(b"gone", crate::entry::Kind::Dir)],
                )
                .unwrap();
            hold.release.send(()).ok();
        };
        let stop = AtomicBool::new(false);
        let old = async {
            tokio::select! {
                (out, _) = crawl(&r, &stop) => Some(out),
                _ = gone.reached => None,
            }
        };
        let (out, ()) = tokio::join!(old, control);
        let out = out.expect("the old crawl went on to the new store's folders");
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
        assert_eq!(r.store.ready_root("l", &VPath::root()), None);
    }

    #[tokio::test]
    async fn a_change_marked_while_its_folder_is_crawled_is_listed_again() {
        let r = rig();
        let top_done = AtomicBool::new(false);
        let b_done = AtomicBool::new(false);
        let seen = |path: &VPath| {
            let (done, file, folder) = match path.display().as_str() {
                "" => (&top_done, "late-top.txt", VPath::root()),
                "b" => (&b_done, "b/late-b.txt", VPath::parse(b"b").unwrap()),
                _ => return,
            };
            if !done.swap(true, Ordering::Relaxed) {
                r.mem.add_file(file, b"x", OLD);
                assert!(r.store.mark_changed("l", &[folder]).unwrap());
            }
        };
        let (out, _) = crawl_at(&r, &AtomicBool::new(false), &|| NOW, &seen).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(names(&r, "late-top"), vec!["late-top.txt"]);
        assert_eq!(names(&r, "late-b"), vec!["b/late-b.txt"]);
    }

    #[tokio::test]
    async fn with_deep_etags_a_change_marked_mid_batch_is_not_skipped() {
        let r = deep_rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("a/x/new.txt", b"x", NOW);
        let once = AtomicBool::new(false);
        let seen = |path: &VPath| {
            if path.display() == "a" && !once.swap(true, Ordering::Relaxed) {
                r.mem.add_file("b/z/late.txt", b"x", NOW);
                assert!(r
                    .store
                    .mark_changed("l", &[VPath::parse(b"b/z").unwrap()])
                    .unwrap());
            }
        };
        let (out, _) = crawl_at(&r, &AtomicBool::new(false), &|| NOW, &seen).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(names(&r, "late.txt"), vec!["b/z/late.txt"]);
    }

    #[tokio::test]
    async fn a_failure_after_a_rebuild_or_a_stop_leaves_the_place_alone() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        for step in ["rebuild", "stop"] {
            r.mem.add_file(&format!("{step}.txt"), b"x", OLD);
            r.mem
                .set_mtime("", OLD + if step == "stop" { 9_000 } else { 5_000 });
            let hold = r.mem.hold_next("stat", "");
            let stop = AtomicBool::new(false);
            let control = async {
                hold.reached.await.unwrap();
                if step == "rebuild" {
                    r.store.rebuild().unwrap();
                } else {
                    stop.store(true, Ordering::Relaxed);
                }
                r.mem
                    .fail_next("list", "", Error::kind(ErrorKind::ConnectionLost));
                hold.release.send(()).ok();
            };
            let ((out, _), ()) = tokio::join!(crawl(&r, &stop), control);
            assert_eq!(out.unwrap(), CrawlOutcome::Stopped, "{step}");
            assert_ne!(
                r.store.root_info(r.root.id).unwrap().unwrap().state,
                RootState::Failed,
                "{step}"
            );
        }
        r.mem
            .fail_next("stat", "", Error::kind(ErrorKind::ConnectionLost));
        let (out, _) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap_err().kind, ErrorKind::ConnectionLost);
        assert_eq!(
            r.store.root_info(r.root.id).unwrap().unwrap().state,
            RootState::Failed
        );
    }

    #[tokio::test]
    async fn a_top_up_failing_after_a_rebuild_stops() {
        let r = rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        assert!(r.store.mark_changed("l", &[VPath::root()]).unwrap());
        r.mem.add_file("late.txt", b"x", OLD);
        r.mem.set_mtime("", OLD + 5_000);
        let hold = r.mem.hold_next("stat", "");
        let control = async {
            hold.reached.await.unwrap();
            r.store.rebuild().unwrap();
            r.mem
                .fail_next("list", "", Error::kind(ErrorKind::ConnectionLost));
            hold.release.send(()).ok();
        };
        let stop = AtomicBool::new(false);
        let ((out, _), ()) = tokio::join!(crawl(&r, &stop), control);
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
    }

    #[tokio::test]
    async fn a_crawl_stopped_at_its_last_folder_is_left_unfinished() {
        let r = rig();
        let stop = AtomicBool::new(false);
        let seen = |path: &VPath| {
            if path.display() == "a/deep" {
                stop.store(true, Ordering::Relaxed);
            }
        };
        let (out, listed) = crawl_at(&r, &stop, &|| NOW, &seen).await;
        assert_eq!(listed, vec!["", "a", "a/deep", "b"]);
        assert_eq!(out.unwrap(), CrawlOutcome::Stopped);
        assert_eq!(r.store.ready_root("l", &VPath::root()), None);
    }

    #[tokio::test]
    async fn a_stopped_crawl_resumes_where_it_stopped() {
        let r = rig();
        let stop = AtomicBool::new(false);
        let lists = Mutex::new(Vec::new());
        let events = |e: CrawlEvent| {
            if let CrawlEvent::Folder { path, .. } = e {
                lists.lock().unwrap().push(path.display());
                if path.display() == "a" {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        };
        let now = || NOW;
        let out = Crawl {
            store: &r.store,
            provider: &r.mem,
            stop: &stop,
            now_ms: &now,
            events: Some(&events),
        }
        .run(&r.root)
        .await
        .unwrap();
        assert_eq!(out, CrawlOutcome::Stopped);
        assert_ne!(
            r.store.root_info(r.root.id).unwrap().unwrap().state,
            RootState::Ready
        );
        let first = lists.into_inner().unwrap();
        let (out, second) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        let mut all = first.clone();
        all.extend(second.clone());
        all.sort();
        assert_eq!(
            all,
            vec!["", "a", "a/deep", "b"],
            "every folder once over both runs: {first:?} then {second:?}"
        );
    }

    fn deep_rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexStore::open(&dir.path().join("names.db")).unwrap();
        let mem = MemoryProvider::new(Capabilities::with(&[])).with_deep_etags();
        for path in ["a/x/1.txt", "a/y/deep/2.txt", "b/3.txt", "b/z/4.txt", "top.txt"] {
            mem.add_file(path, b"x", NOW);
        }
        let root = store.root("l", &VPath::root()).unwrap();
        Rig {
            _dir: dir,
            store,
            mem,
            root,
        }
    }

    fn stats(r: &Rig) -> Vec<String> {
        let mut calls: Vec<String> = r
            .mem
            .calls()
            .iter()
            .filter_map(|c| c.strip_prefix("stat ").map(str::to_owned))
            .collect();
        calls.sort();
        calls
    }

    #[tokio::test]
    async fn with_deep_etags_an_unchanged_tree_costs_one_request() {
        let r = deep_rig();
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(listed.len(), 7, "every folder once: {listed:?}");
        r.mem.clear_calls();
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert!(listed.is_empty());
        assert_eq!(stats(&r), vec![""], "the top folder's etag covers everything");
        assert_eq!(names(&r, "2.txt"), vec!["a/y/deep/2.txt"], "the index is kept");
    }

    #[tokio::test]
    async fn with_deep_etags_only_the_changed_branch_is_walked() {
        let r = deep_rig();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.add_file("a/y/deep/new.txt", b"x", NOW);
        r.mem.clear_calls();
        let skipped = Mutex::new(Vec::new());
        let events = |e: CrawlEvent| {
            if let CrawlEvent::Skipped { path, folders, .. } = e {
                skipped.lock().unwrap().push((path.display(), folders));
            }
        };
        let now = || NOW;
        let stop = AtomicBool::new(false);
        Crawl {
            store: &r.store,
            provider: &r.mem,
            stop: &stop,
            now_ms: &now,
            events: Some(&events),
        }
        .run(&r.root)
        .await
        .unwrap();
        assert_eq!(
            stats(&r),
            vec!["", "a", "a/x", "a/y", "a/y/deep", "b"],
            "b/z is never asked"
        );
        let lists: Vec<String> = r
            .mem
            .calls()
            .iter()
            .filter_map(|c| c.strip_prefix("list ").map(str::to_owned))
            .collect();
        assert_eq!(
            lists,
            vec!["", "a", "a/y", "a/y/deep"],
            "the path to the change, nothing else"
        );
        let mut skipped = skipped.into_inner().unwrap();
        skipped.sort();
        assert_eq!(skipped, vec![("a/x".to_owned(), 0), ("b".to_owned(), 1)]);
        assert_eq!(names(&r, "new.txt"), vec!["a/y/deep/new.txt"]);
        assert_eq!(names(&r, "4.txt"), vec!["b/z/4.txt"]);
    }

    #[tokio::test]
    async fn without_deep_etags_an_etag_covers_its_own_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexStore::open(&dir.path().join("names.db")).unwrap();
        let mem = MemoryProvider::new(Capabilities::with(&[]));
        for path in ["a/x/1.txt", "b/2.txt"] {
            mem.add_file(path, b"x", OLD);
        }
        for d in ["", "a", "a/x", "b"] {
            mem.set_mtime(d, OLD);
        }
        let root = store.root("l", &VPath::root()).unwrap();
        let r = Rig {
            _dir: dir,
            store,
            mem,
            root,
        };
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        r.mem.clear_calls();
        crawl(&r, &AtomicBool::new(false)).await.0.unwrap();
        assert_eq!(stats(&r), vec!["", "a", "a/x", "b"], "every folder is asked");
    }

    #[tokio::test]
    async fn links_to_folders_are_not_followed() {
        let r = rig();
        r.mem.add_symlink("a/loop", "..");
        let (out, listed) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert_eq!(listed, vec!["", "a", "a/deep", "b"]);
    }

    #[tokio::test]
    async fn an_unreadable_root_fails_and_an_unreadable_folder_is_skipped() {
        let r = rig();
        r.mem
            .fail_next("list", "b", Error::kind(ErrorKind::PermissionDenied));
        let (out, _) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap(), CrawlOutcome::Done);
        assert!(names(&r, "note-b").is_empty());
        assert_eq!(names(&r, "note-a"), vec!["a/note-a.txt"]);
        let r = rig();
        r.mem
            .fail_next("stat", "", Error::kind(ErrorKind::ConnectionLost));
        let (out, _) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap_err().kind, ErrorKind::ConnectionLost);
        assert_eq!(
            r.store.root_info(r.root.id).unwrap().unwrap().state,
            RootState::Failed
        );
    }

    #[tokio::test]
    async fn a_full_index_ends_the_crawl_as_failed_with_the_reason() {
        let r = rig();
        for i in 0..2000 {
            r.mem.add_file(&format!("b/many-{i:05}.txt"), b"x", OLD);
        }
        r.store.stop_growing();
        let (out, _) = crawl(&r, &AtomicBool::new(false)).await;
        assert_eq!(out.unwrap_err().kind, ErrorKind::NoSpace);
        assert_eq!(
            r.store.root_info(r.root.id).unwrap().unwrap().state,
            RootState::Failed,
            "never left as crawling"
        );
    }

    #[test]
    fn versions_prefer_etags_and_distrust_fresh_dates() {
        let mut e = Entry::new(b"x", crate::entry::Kind::Dir);
        e.modified = Some(crate::entry::ms_to_system_time(OLD));
        let dated = version_of(&e, NOW).unwrap();
        assert_eq!(dated, [&b"m"[..], &OLD.to_be_bytes()].concat());
        let folder = |version: Option<Vec<u8>>| Folder {
            path: VPath::root(),
            version,
        };
        assert_eq!(known_folder(&folder(Some(dated))).modified_ms, Some(OLD));
        e.modified = Some(crate::entry::ms_to_system_time(NOW - 10));
        assert_eq!(version_of(&e, NOW), None);
        e.modified = Some(crate::entry::ms_to_system_time(NOW - RACY_MS));
        assert!(
            version_of(&e, NOW).is_some(),
            "exactly two seconds old is settled"
        );
        e.modified = Some(crate::entry::ms_to_system_time(0));
        assert!(
            version_of(&e, NOW).is_some(),
            "the first moment of 1970 is a date"
        );
        e.modified = Some(crate::entry::ms_to_system_time(-5_000));
        assert_eq!(version_of(&e, NOW), None, "dates before 1970 are not trusted");
        e.etag = Some(b"abc".to_vec());
        assert_eq!(version_of(&e, NOW), Some(b"eabc".to_vec()));
        let known = known_folder(&folder(Some(b"eabc".to_vec())));
        assert_eq!(
            (known.etag.as_deref(), known.modified_ms),
            (Some(&b"abc"[..]), None)
        );
        e.etag = Some(Vec::new());
        e.modified = None;
        assert_eq!(version_of(&e, NOW), None);
        for odd in [
            None,
            Some(Vec::new()),
            Some(b"e".to_vec()),
            Some(b"m123".to_vec()),
            Some(b"x".to_vec()),
        ] {
            let known = known_folder(&folder(odd.clone()));
            assert_eq!((known.etag, known.modified_ms), (None, None), "{odd:?}");
        }
    }
}
