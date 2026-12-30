// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{
    AttributeChanges, CopyOptions, Disposition, FileId, Lane, ProgressSink, Provider, ReadHandle,
    ReadOptions, RenameMode, SpaceInfo, WriteOptions,
};
use crate::entry::{cap, Capabilities, Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::vpath::VPath;
use async_trait::async_trait;
use sha2::Digest;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
enum Node {
    File {
        data: Vec<u8>,
        mtime: SystemTime,
        mode: u32,
    },
    Dir {
        mtime: SystemTime,
        mode: u32,
    },
    Link {
        target: Vec<u8>,
    },
}

type Callback = Box<dyn FnOnce() + Send>;
type PathCallback = Box<dyn FnOnce(&str) + Send>;

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct State {
    nodes: BTreeMap<VPath, Node>,
    failures: HashMap<(String, VPath), Vec<Error>>,
    calls: Vec<String>,
    lanes: Vec<Lane>,
    checksums: HashMap<VPath, Vec<u8>>,
    holds: HashMap<(String, VPath), (oneshot::Sender<()>, oneshot::Receiver<()>)>,
    reports: HashMap<(String, VPath), u64>,
    callbacks: HashMap<(String, VPath), Callback>,
    any_path_callbacks: HashMap<String, PathCallback>,
    root_at: Vec<u8>,
    deep_etags: bool,
    hides_links: bool,
    untold_links: bool,
    empties_unsized: bool,
    mounts: Vec<VPath>,
    free: Option<u64>,
}

pub struct Hold {
    pub reached: oneshot::Receiver<()>,
    pub release: oneshot::Sender<()>,
}

crate::opaque_debug!(Hold);

#[derive(Clone)]
pub struct MemoryProvider {
    state: Arc<Mutex<State>>,
    caps: Capabilities,
    batch: usize,
}

crate::opaque_debug!(MemoryProvider);

impl Default for MemoryProvider {
    fn default() -> Self {
        Self::new(Capabilities::with(&[
            cap::WRITE,
            cap::SYMLINKS,
            cap::PERMISSIONS,
            cap::SET_MTIME,
            cap::SERVER_COPY,
            cap::RESUME_UPLOAD,
            cap::RANDOM_READ,
            cap::CHECKSUMS,
            cap::SPACE_INFO,
        ]))
    }
}

impl MemoryProvider {
    #[must_use]
    pub fn new(caps: Capabilities) -> Self {
        let mut state = State::default();
        state.nodes.insert(
            VPath::root(),
            Node::Dir {
                mtime: SystemTime::UNIX_EPOCH,
                mode: 0o755,
            },
        );
        Self {
            state: Arc::new(Mutex::new(state)),
            caps,
            batch: 64,
        }
    }

    #[must_use]
    pub fn rooted_at(self, dir: &str) -> Self {
        self.lock().root_at = dir.trim_end_matches('/').as_bytes().to_vec();
        self
    }

    #[must_use]
    pub fn with_deep_etags(mut self) -> Self {
        self.lock().deep_etags = true;
        self.caps.raw.insert(cap::DEEP_ETAGS.to_owned());
        self
    }

    #[must_use]
    pub fn hiding_links(mut self) -> Self {
        self.lock().hides_links = true;
        self.caps.raw.remove(cap::SYMLINKS);
        self
    }

    #[must_use]
    pub fn with_untold_links(mut self) -> Self {
        self.lock().untold_links = true;
        self.caps.raw.remove(cap::SYMLINKS);
        self
    }

    #[must_use]
    pub fn emptying_uploads_of_unknown_size(self) -> Self {
        self.lock().empties_unsized = true;
        self
    }

    #[must_use]
    pub fn with_mount(self, dir: &str) -> Self {
        self.lock().mounts.push(Self::vp(dir));
        self
    }

    fn device(st: &State, path: &VPath) -> u64 {
        st.mounts
            .iter()
            .enumerate()
            .filter(|(_, m)| path.starts_with(m))
            .max_by_key(|(_, m)| m.depth())
            .map_or(1, |(i, _)| (i as u64).saturating_add(2))
    }

    #[must_use]
    pub fn with_batch(mut self, batch: usize) -> Self {
        self.batch = batch.max(1);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn vp(path: &str) -> VPath {
        VPath::parse(path.as_bytes()).unwrap_or_default()
    }

    pub fn add_file(&self, path: &str, data: &[u8], mtime_ms: i64) {
        let p = Self::vp(path);
        let mut st = self.lock();
        ensure_parents(&mut st, &p);
        st.nodes.insert(
            p,
            Node::File {
                data: data.to_vec(),
                mtime: crate::entry::ms_to_system_time(mtime_ms),
                mode: 0o644,
            },
        );
    }

    pub fn add_dir(&self, path: &str) {
        let p = Self::vp(path);
        let mut st = self.lock();
        ensure_parents(&mut st, &p);
        st.nodes.entry(p).or_insert(Node::Dir {
            mtime: SystemTime::UNIX_EPOCH,
            mode: 0o755,
        });
    }

    pub fn set_mtime(&self, path: &str, mtime_ms: i64) {
        let p = Self::vp(path);
        let mut st = self.lock();
        if let Some(Node::Dir { mtime, .. } | Node::File { mtime, .. }) = st.nodes.get_mut(&p) {
            *mtime = crate::entry::ms_to_system_time(mtime_ms);
        }
    }

    pub fn add_symlink(&self, path: &str, target: &str) {
        let p = Self::vp(path);
        let mut st = self.lock();
        ensure_parents(&mut st, &p);
        st.nodes.insert(
            p,
            Node::Link {
                target: target.as_bytes().to_vec(),
            },
        );
    }

    #[must_use]
    pub fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        match self.lock().nodes.get(&Self::vp(path)) {
            Some(Node::File { data, .. }) => Some(data.clone()),
            _ => None,
        }
    }

    #[must_use]
    pub fn exists(&self, path: &str) -> bool {
        self.lock().nodes.contains_key(&Self::vp(path))
    }

    pub fn paths(&self) -> Vec<String> {
        self.lock()
            .nodes
            .keys()
            .filter(|p| !p.is_root())
            .map(VPath::display)
            .collect()
    }

    pub fn answer_checksum(&self, path: &str, digest: &[u8]) {
        self.lock().checksums.insert(Self::vp(path), digest.to_vec());
    }

    pub fn set_free(&self, free: u64) {
        self.lock().free = Some(free);
    }

    pub fn fail_next(&self, op: &str, path: &str, err: Error) {
        self.lock()
            .failures
            .entry((op.to_owned(), Self::vp(path)))
            .or_default()
            .push(err);
    }

    pub fn call_on_next(&self, op: &str, path: &str, f: impl FnOnce() + Send + 'static) {
        self.lock()
            .callbacks
            .insert((op.to_owned(), Self::vp(path)), Box::new(f));
    }

    pub fn call_on_next_of_any_path(&self, op: &str, f: impl FnOnce(&str) + Send + 'static) {
        self.lock().any_path_callbacks.insert(op.to_owned(), Box::new(f));
    }

    #[must_use]
    pub fn hold_next(&self, op: &str, path: &str) -> Hold {
        let (reached_tx, reached) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        self.lock()
            .holds
            .insert((op.to_owned(), Self::vp(path)), (reached_tx, release_rx));
        Hold { reached, release }
    }

    pub fn report_next(&self, op: &str, path: &str, done: u64) {
        self.lock().reports.insert((op.to_owned(), Self::vp(path)), done);
    }

    fn report(&self, op: &str, path: &VPath, progress: &ProgressSink) {
        let done = self.lock().reports.remove(&(op.to_owned(), path.clone()));
        if let Some(done) = done {
            progress(done, None);
        }
    }

    async fn held(&self, op: &str, path: &VPath) {
        let hold = self.lock().holds.remove(&(op.to_owned(), path.clone()));
        let Some((reached, mut release)) = hold else {
            return;
        };
        let mut reached = Some(reached);
        std::future::poll_fn(|cx| match std::pin::Pin::new(&mut release).poll(cx) {
            std::task::Poll::Ready(_) => std::task::Poll::Ready(()),
            std::task::Poll::Pending => {
                if let Some(r) = reached.take() {
                    r.send(()).ok();
                }
                std::task::Poll::Pending
            }
        })
        .await;
    }

    pub fn clear_calls(&self) {
        self.lock().calls.clear();
    }

    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }

    #[must_use]
    pub fn lanes(&self) -> Vec<Lane> {
        self.lock().lanes.clone()
    }

    fn enter(&self, op: &str, path: &VPath) -> Result<()> {
        let callback = self.lock().callbacks.remove(&(op.to_owned(), path.clone()));
        if let Some(f) = callback {
            f();
        }
        let any_path = self.lock().any_path_callbacks.remove(op);
        if let Some(f) = any_path {
            f(&path.display());
        }
        let mut st = self.lock();
        st.calls.push(format!("{op} {}", path.display()));
        if let Some(queue) = st.failures.get_mut(&(op.to_owned(), path.clone())) {
            if !queue.is_empty() {
                return Err(queue.remove(0));
            }
        }
        drop(st);
        Ok(())
    }

    fn require_write(&self) -> Result<()> {
        if self.caps.writable() {
            Ok(())
        } else {
            Err(Error::new(ErrorKind::ReadOnlyFilesystem, "read-only location"))
        }
    }

    fn deep_etag(st: &State, dir: &VPath) -> Vec<u8> {
        let mut hash = sha2::Sha256::new();
        for (path, node) in st.nodes.iter().filter(|(p, _)| *p != dir && p.starts_with(dir)) {
            hash.update(path.as_bytes());
            let (kind, size, mtime) = match node {
                Node::File { data, mtime, .. } => (1u8, data.len(), Some(*mtime)),
                Node::Dir { mtime, .. } => (2, 0, Some(*mtime)),
                Node::Link { target } => (3, target.len(), None),
            };
            hash.update([0, kind]);
            hash.update(size.to_le_bytes());
            hash.update(mtime.map_or(0, crate::entry::system_time_to_ms).to_le_bytes());
        }
        hash.finalize()
            .iter()
            .take(8)
            .flat_map(|b| format!("{b:02x}").into_bytes())
            .collect()
    }

    fn entry_for(path: &VPath, node: &Node, st: &State, follow: bool) -> Entry {
        let name = path.name().unwrap_or(b"");
        match node {
            Node::File { data, mtime, mode } => {
                let mut e = Entry::new(name, Kind::File);
                e.size = Some(data.len() as u64);
                e.modified = Some(*mtime);
                e.mode = Some(*mode);
                e
            }
            Node::Dir { mtime, mode } => {
                let mut e = Entry::new(name, Kind::Dir);
                e.modified = Some(*mtime);
                e.mode = Some(*mode);
                if st.deep_etags {
                    e.etag = Some(Self::deep_etag(st, path));
                }
                e
            }
            Node::Link { target } => {
                let resolved = resolve_link(path, target, &st.root_at);
                let target_node = resolved.as_ref().and_then(|t| st.nodes.get(t));
                match (follow, target_node, resolved) {
                    (true, Some(n), Some(t)) if !matches!(n, Node::Link { .. }) => {
                        let mut e = Self::entry_for(&t, n, st, false);
                        e.name = name.to_vec();
                        e
                    }
                    (_, tn, _) => {
                        let mut e = Entry::new(name, Kind::Symlink);
                        e.target_kind = match tn {
                            Some(Node::File { .. }) => Kind::File,
                            Some(Node::Dir { .. }) => Kind::Dir,
                            _ => Kind::Unknown,
                        };
                        e.size = Some(target.len() as u64);
                        e
                    }
                }
            }
        }
    }

    fn children(st: &State, dir: &VPath) -> Vec<Entry> {
        st.nodes
            .iter()
            .filter(|(p, _)| !p.is_root() && p.parent().as_ref() == Some(dir))
            .map(|(p, n)| Self::entry_for(p, n, st, st.hides_links))
            .collect()
    }

    fn get_dir(st: &State, path: &VPath) -> Result<()> {
        match st.nodes.get(path) {
            Some(Node::Dir { .. }) => Ok(()),
            Some(_) => Err(Error::kind(ErrorKind::NotADirectory)),
            None => Err(Error::kind(ErrorKind::NotFound)),
        }
    }

    fn check_parent(st: &State, path: &VPath) -> Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| Error::kind(ErrorKind::InvalidArgument))?;
        Self::get_dir(st, &parent)
    }
}

fn ensure_parents(st: &mut State, p: &VPath) {
    let mut cur = p.parent();
    while let Some(dir) = cur {
        st.nodes.entry(dir.clone()).or_insert(Node::Dir {
            mtime: SystemTime::UNIX_EPOCH,
            mode: 0o755,
        });
        cur = dir.parent();
    }
}

const MAX_HOPS: usize = 40;
const SERVER_SIDE_HOPS: usize = 8;

fn canonical(st: &State, path: &VPath, follow_last: bool) -> VPath {
    let names: Vec<&[u8]> = path.components().collect();
    let mut cur = VPath::root();
    let mut hops = 0_usize;
    let max_hops = if st.hides_links {
        SERVER_SIDE_HOPS
    } else {
        MAX_HOPS
    };
    for (i, name) in names.iter().enumerate() {
        let Ok(mut next) = cur.join(name) else {
            return path.clone();
        };
        let follow = follow_last || i.saturating_add(1) < names.len();
        while let (true, Some(Node::Link { target })) = (follow, st.nodes.get(&next)) {
            hops = hops.saturating_add(1);
            match resolve_link(&next, target, &st.root_at) {
                Some(t) if hops <= max_hops => next = t,
                _ => return path.clone(),
            }
        }
        cur = next;
    }
    cur
}

fn resolve_link(link: &VPath, target: &[u8], root_at: &[u8]) -> Option<VPath> {
    let from = if target.first() == Some(&b'/') {
        Vec::new()
    } else {
        [root_at, b"/", link.parent()?.as_bytes()].concat()
    };
    let mut parts: Vec<&[u8]> = Vec::new();
    for comp in from.split(|b| *b == b'/').chain(target.split(|b| *b == b'/')) {
        match comp {
            b"" | b"." => {}
            b".." => {
                parts.pop()?;
            }
            c => parts.push(c),
        }
    }
    let root: Vec<&[u8]> = root_at.split(|b| *b == b'/').filter(|c| !c.is_empty()).collect();
    let inside = parts.strip_prefix(root.as_slice())?;
    VPath::parse(&inside.join(&b'/')).ok()
}

struct MemoryReader {
    data: Vec<u8>,
    lost: Mutex<Vec<Error>>,
}

#[async_trait]
impl ReadHandle for MemoryReader {
    fn size(&self) -> Option<u64> {
        Some(self.data.len() as u64)
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        if let Some(e) = self.lost.lock().ok().and_then(|mut lost| lost.pop()) {
            return Err(e);
        }
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.data.len());
        let end = start.saturating_add(max).min(self.data.len());
        Ok(self.data[start..end].to_vec())
    }
}

#[async_trait]
impl Provider for MemoryProvider {
    fn capabilities(&self) -> Capabilities {
        self.caps.clone()
    }

    async fn search_names(&self, root: &VPath, text: &str, limit: u32) -> Result<Vec<(VPath, Entry)>> {
        self.enter("search", root)?;
        if !self.caps.raw.contains(cap::SEARCH) {
            return Err(Error::new(ErrorKind::Unsupported, "this location cannot search"));
        }
        let needle = text.to_lowercase();
        let st = self.lock();
        let root = canonical(&st, root, true);
        Self::get_dir(&st, &root)?;
        Ok(st
            .nodes
            .iter()
            .filter(|(p, _)| **p != root && p.starts_with(&root))
            .filter(|(p, _)| {
                p.name()
                    .is_some_and(|n| String::from_utf8_lossy(n).to_lowercase().contains(&needle))
            })
            .take(limit as usize)
            .map(|(p, n)| (p.clone(), Self::entry_for(p, n, &st, false)))
            .collect())
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn list(&self, dir: &VPath, lane: Lane, out: mpsc::Sender<Vec<Entry>>) -> Result<()> {
        self.lock().lanes.push(lane);
        self.enter("list", dir)?;
        self.held("list", dir).await;
        let entries = {
            let st = self.lock();
            let dir = canonical(&st, dir, true);
            Self::get_dir(&st, &dir)?;
            Self::children(&st, &dir)
        };
        for chunk in entries.chunks(self.batch) {
            if out.send(chunk.to_vec()).await.is_err() {
                return Err(Error::kind(ErrorKind::Canceled));
            }
        }
        Ok(())
    }

    async fn stat(&self, path: &VPath, follow: bool, lane: Lane) -> Result<Entry> {
        self.lock().lanes.push(lane);
        self.enter("stat", path)?;
        self.held("stat", path).await;
        let st = self.lock();
        let real = canonical(&st, path, false);
        let node = st
            .nodes
            .get(&real)
            .ok_or_else(|| Error::kind(ErrorKind::NotFound))?;
        let mut entry = Self::entry_for(&real, node, &st, follow || st.hides_links);
        drop(st);
        entry.name = path.name().unwrap_or(b"").to_vec();
        Ok(entry)
    }

    async fn read_link(&self, path: &VPath) -> Result<Vec<u8>> {
        self.enter("read_link", path)?;
        let st = self.lock();
        match st.nodes.get(&canonical(&st, path, false)) {
            Some(Node::Link { .. }) if st.untold_links => Err(Error::kind(ErrorKind::Unsupported)),
            Some(Node::Link { target }) => Ok(target.clone()),
            Some(_) => Err(Error::kind(ErrorKind::InvalidArgument)),
            None => Err(Error::kind(ErrorKind::NotFound)),
        }
    }

    async fn make_dir(&self, path: &VPath, exclusive: bool) -> Result<()> {
        self.enter("make_dir", path)?;
        self.require_write()?;
        {
            let mut st = self.lock();
            Self::check_parent(&st, path)?;
            match st.nodes.get(path) {
                Some(Node::Dir { .. }) if !exclusive => return Ok(()),
                Some(_) => return Err(Error::kind(ErrorKind::AlreadyExists)),
                None => {}
            }
            st.nodes.insert(
                path.clone(),
                Node::Dir {
                    mtime: SystemTime::now(),
                    mode: 0o755,
                },
            );
        }
        self.held("make_dir", path).await;
        Ok(())
    }

    async fn make_file(&self, path: &VPath) -> Result<()> {
        self.enter("make_file", path)?;
        self.require_write()?;
        let mut st = self.lock();
        Self::check_parent(&st, path)?;
        if st.nodes.contains_key(path) {
            return Err(Error::kind(ErrorKind::AlreadyExists));
        }
        st.nodes.insert(
            path.clone(),
            Node::File {
                data: Vec::new(),
                mtime: SystemTime::now(),
                mode: 0o644,
            },
        );
        drop(st);
        Ok(())
    }

    async fn remove_file(&self, path: &VPath) -> Result<()> {
        self.enter("remove_file", path)?;
        self.require_write()?;
        {
            let mut st = self.lock();
            match st.nodes.get(path) {
                Some(Node::Dir { .. }) => return Err(Error::kind(ErrorKind::IsADirectory)),
                Some(_) => st.nodes.remove(path),
                None => return Err(Error::kind(ErrorKind::NotFound)),
            };
        }
        self.held("remove_file", path).await;
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn remove_dir(&self, path: &VPath) -> Result<()> {
        self.enter("remove_dir", path)?;
        self.require_write()?;
        let mut st = self.lock();
        Self::get_dir(&st, path)?;
        if path.is_root() {
            return Err(Error::kind(ErrorKind::PermissionDenied));
        }
        if !Self::children(&st, path).is_empty() {
            return Err(Error::kind(ErrorKind::DirectoryNotEmpty));
        }
        st.nodes.remove(path);
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn remove_tree(&self, path: &VPath) -> Result<()> {
        self.enter("remove_tree", path)?;
        self.require_write()?;
        let mut st = self.lock();
        Self::get_dir(&st, path)?;
        st.nodes.retain(|p, _| !p.starts_with(path));
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn file_id(&self, path: &VPath) -> Option<FileId> {
        let st = self.lock();
        if st.mounts.is_empty() || !st.nodes.contains_key(path) {
            return None;
        }
        let inode = st.nodes.keys().position(|p| p == path)? as u64;
        Some(FileId {
            device: Self::device(&st, path),
            inode,
        })
    }

    async fn rename(&self, from: &VPath, to: &VPath, mode: RenameMode) -> Result<()> {
        self.enter("rename", from)?;
        self.require_write()?;
        {
            let mut st = self.lock();
            if Self::device(&st, from) != Self::device(&st, to) {
                return Err(Error::kind(ErrorKind::CrossesDevice));
            }
            if !st.nodes.contains_key(from) {
                return Err(Error::kind(ErrorKind::NotFound));
            }
            Self::check_parent(&st, to)?;
            if to.starts_with(from) && to != from {
                return Err(Error::kind(ErrorKind::InvalidArgument));
            }
            if st.nodes.contains_key(to) && from != to {
                if mode == RenameMode::NoReplace {
                    return Err(Error::kind(ErrorKind::AlreadyExists));
                }
                st.nodes.retain(|p, _| !p.starts_with(to));
            }
            let moved: Vec<(VPath, Node)> = st
                .nodes
                .iter()
                .filter(|(p, _)| p.starts_with(from))
                .map(|(p, n)| (p.clone(), n.clone()))
                .collect();
            for (p, _) in &moved {
                st.nodes.remove(p);
            }
            for (p, n) in moved {
                let rel = p.strip_prefix(from).unwrap_or_default();
                st.nodes.insert(to.join_path(&rel), n);
            }
        }
        self.held("rename", from).await;
        Ok(())
    }

    async fn set_attributes(&self, path: &VPath, changes: AttributeChanges) -> Result<()> {
        self.enter("set_attributes", path)?;
        self.require_write()?;
        if changes.mode.is_some() && !self.caps.has(cap::PERMISSIONS) {
            return Err(Error::kind(ErrorKind::Unsupported));
        }
        let mut st = self.lock();
        match st.nodes.get_mut(path) {
            Some(Node::File { mtime, mode, .. } | Node::Dir { mtime, mode }) => {
                if let Some(m) = changes.mode {
                    *mode = m;
                }
                if let Some(t) = changes.modified {
                    *mtime = t;
                }
                Ok(())
            }
            Some(Node::Link { .. }) => Err(Error::kind(ErrorKind::Unsupported)),
            None => Err(Error::kind(ErrorKind::NotFound)),
        }
    }

    async fn make_symlink(&self, target: &[u8], link: &VPath) -> Result<()> {
        self.enter("make_symlink", link)?;
        self.require_write()?;
        if !self.caps.has(cap::SYMLINKS) {
            return Err(Error::kind(ErrorKind::Unsupported));
        }
        let mut st = self.lock();
        Self::check_parent(&st, link)?;
        if st.nodes.contains_key(link) {
            return Err(Error::kind(ErrorKind::AlreadyExists));
        }
        st.nodes.insert(
            link.clone(),
            Node::Link {
                target: target.to_vec(),
            },
        );
        drop(st);
        Ok(())
    }

    async fn make_hardlink(&self, existing: &VPath, new_path: &VPath) -> Result<()> {
        self.enter("make_hardlink", new_path)?;
        self.require_write()?;
        if !self.caps.has(cap::HARDLINKS) {
            return Err(Error::kind(ErrorKind::Unsupported));
        }
        let mut st = self.lock();
        let node = st
            .nodes
            .get(existing)
            .cloned()
            .ok_or_else(|| Error::kind(ErrorKind::NotFound))?;
        if st.nodes.contains_key(new_path) {
            return Err(Error::kind(ErrorKind::AlreadyExists));
        }
        st.nodes.insert(new_path.clone(), node);
        drop(st);
        Ok(())
    }

    async fn open_read(&self, path: &VPath, _lane: Lane) -> Result<Box<dyn ReadHandle>> {
        self.enter("open_read", path)?;
        let mut st = self.lock();
        let lost = st.failures.remove(&("read_at".to_owned(), path.clone()));
        match st.nodes.get(&canonical(&st, path, true)) {
            Some(Node::File { data, .. }) => Ok(Box::new(MemoryReader {
                data: data.clone(),
                lost: Mutex::new(lost.unwrap_or_default()),
            })),
            Some(_) => Err(Error::kind(ErrorKind::IsADirectory)),
            None => Err(Error::kind(ErrorKind::NotFound)),
        }
    }

    #[allow(clippy::verbose_file_reads)]
    async fn upload_from(
        &self,
        src: OwnedFd,
        dst: &VPath,
        opts: WriteOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.enter("upload_from", dst)?;
        self.require_write()?;
        self.report("upload_from", dst, &progress);
        self.held("upload_from", dst).await;
        let offset = opts.offset;
        let data = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let mut file = std::fs::File::from(src);
            match file.seek(SeekFrom::Start(offset)) {
                Err(e) if offset == 0 && e.kind() == std::io::ErrorKind::NotSeekable => {}
                other => {
                    other?;
                }
            }
            let mut data = Vec::new();
            file.read_to_end(&mut data)?;
            Ok(data)
        })
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))??;
        let mut st = self.lock();
        Self::check_parent(&st, dst)?;
        let existing = match st.nodes.get(dst) {
            Some(Node::File { data, .. }) => Some(data.clone()),
            Some(_) => return Err(Error::kind(ErrorKind::IsADirectory)),
            None => None,
        };
        let content = match (opts.disposition, existing) {
            (Disposition::Create, Some(_)) => return Err(Error::kind(ErrorKind::AlreadyExists)),
            (Disposition::Resume, Some(mut old)) => {
                if !self.caps.has(cap::RESUME_UPLOAD) {
                    return Err(Error::kind(ErrorKind::Unsupported));
                }
                old.truncate(usize::try_from(opts.offset).unwrap_or(usize::MAX));
                old.extend_from_slice(&data);
                old
            }
            _ if st.empties_unsized && opts.size.is_none() => Vec::new(),
            _ => data,
        };
        let total = content.len() as u64;
        st.nodes.insert(
            dst.clone(),
            Node::File {
                data: content,
                mtime: opts.modified.unwrap_or_else(SystemTime::now),
                mode: opts.mode.unwrap_or(0o644),
            },
        );
        drop(st);
        progress(total, Some(total));
        Ok(())
    }

    async fn download_into(
        &self,
        src: &VPath,
        dst: OwnedFd,
        opts: ReadOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.enter("download_into", src)?;
        self.held("download_into", src).await;
        let data = {
            let st = self.lock();
            match st.nodes.get(&canonical(&st, src, true)) {
                Some(Node::File { data, .. }) => data.clone(),
                Some(_) => return Err(Error::kind(ErrorKind::IsADirectory)),
                None => return Err(Error::kind(ErrorKind::NotFound)),
            }
        };
        let start = usize::try_from(opts.offset).unwrap_or(usize::MAX).min(data.len());
        let len = data.len() as u64;
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut file = std::fs::File::from(dst);
            file.seek(SeekFrom::Start(start as u64))?;
            file.write_all(data.get(start..).unwrap_or_default())?;
            Ok(())
        })
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))??;
        progress(len, Some(len));
        Ok(())
    }

    async fn server_copy(
        &self,
        from: &VPath,
        to: &VPath,
        opts: CopyOptions,
        _progress: ProgressSink,
    ) -> Result<()> {
        self.enter("server_copy", from)?;
        self.require_write()?;
        if !self.caps.has(cap::SERVER_COPY) {
            return Err(Error::kind(ErrorKind::Unsupported));
        }
        self.held("server_copy", from).await;
        let mut st = self.lock();
        let node = st
            .nodes
            .get(from)
            .cloned()
            .ok_or_else(|| Error::kind(ErrorKind::NotFound))?;
        if matches!(node, Node::Dir { .. }) {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        Self::check_parent(&st, to)?;
        if st.nodes.contains_key(to) && !opts.replace {
            return Err(Error::kind(ErrorKind::AlreadyExists));
        }
        st.nodes.insert(to.clone(), node);
        drop(st);
        Ok(())
    }

    async fn checksum(&self, path: &VPath, algorithm: &str) -> Result<Vec<u8>> {
        self.enter("checksum", path)?;
        if !self.caps.has(cap::CHECKSUMS) {
            return Err(Error::kind(ErrorKind::Unsupported));
        }
        let data = {
            let st = self.lock();
            if let Some(d) = st.checksums.get(path) {
                return Ok(d.clone());
            }
            match st.nodes.get(&canonical(&st, path, true)) {
                Some(Node::File { data, .. }) => data.clone(),
                _ => return Err(Error::kind(ErrorKind::NotFound)),
            }
        };
        match algorithm {
            "sha256" => Ok(sha2::Sha256::digest(data).to_vec()),
            _ => Err(Error::kind(ErrorKind::Unsupported)),
        }
    }

    async fn space(&self, dir: &VPath) -> Result<SpaceInfo> {
        self.enter("space", dir)?;
        let st = self.lock();
        let free = st.free.unwrap_or(1 << 30);
        let used: u64 = st
            .nodes
            .values()
            .map(|n| match n {
                Node::File { data, .. } => data.len() as u64,
                _ => 0,
            })
            .sum();
        drop(st);
        Ok(SpaceInfo {
            free,
            total: free.saturating_add(used),
            used,
        })
    }

    async fn sync(&self, path: &VPath) -> Result<()> {
        self.enter("sync", path)?;
        self.held("sync", path).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{list_all, no_progress, read_all};

    fn vp(s: &str) -> VPath {
        VPath::parse(s.as_bytes()).unwrap()
    }

    #[tokio::test]
    async fn tree_and_listing() {
        let m = MemoryProvider::default().with_batch(1);
        m.add_file("a/b.txt", b"hello", 1000);
        m.add_dir("a/c");
        let mut names: Vec<String> = list_all(&m, &vp("a"), Lane::Interactive)
            .await
            .unwrap()
            .iter()
            .map(Entry::display_name)
            .collect();
        names.sort();
        assert_eq!(names, vec!["b.txt", "c"]);
        let e = m.stat(&vp("a/b.txt"), true, Lane::Interactive).await.unwrap();
        assert_eq!(e.size, Some(5));
        assert_eq!(e.modified_ms(), Some(1000));
        assert_eq!(
            m.list(&vp("a/b.txt"), Lane::Interactive, mpsc::channel(1).0)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::NotADirectory
        );
    }

    #[tokio::test]
    async fn paths_through_linked_folders_are_followed() {
        let m = MemoryProvider::default().rooted_at("/home/alice/");
        m.add_file("real/f", b"data", 1);
        m.add_symlink("abs", "/home/alice/real");
        m.add_symlink("rel", "real");
        m.add_symlink("outside", "/etc");
        m.add_symlink("hop", "rel");
        for dir in ["abs", "rel", "hop"] {
            let names: Vec<String> = list_all(&m, &vp(dir), Lane::Interactive)
                .await
                .unwrap()
                .iter()
                .map(Entry::display_name)
                .collect();
            assert_eq!(names, vec!["f"], "{dir}");
            let f = vp(&format!("{dir}/f"));
            let handle = m.open_read(&f, Lane::Interactive).await.unwrap();
            assert_eq!(read_all(&*handle, 100).await.unwrap(), b"data");
            assert_eq!(m.stat(&f, false, Lane::Interactive).await.unwrap().name, b"f");
            assert_eq!(m.checksum(&f, "sha256").await.unwrap().len(), 32);
        }
        let link = m.stat(&vp("abs"), false, Lane::Interactive).await.unwrap();
        assert_eq!((link.kind, link.target_kind), (Kind::Symlink, Kind::Dir));
        assert_eq!(m.read_link(&vp("hop")).await.unwrap(), b"rel");
        let err = m
            .stat(&vp("outside/passwd"), true, Lane::Interactive)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "outside the location");
        m.add_symlink("loop", "loop");
        m.stat(&vp("loop/x"), true, Lane::Interactive).await.unwrap_err();
    }

    #[tokio::test]
    async fn rename_semantics() {
        let m = MemoryProvider::default();
        m.add_file("x/1", b"1", 0);
        m.add_file("y", b"y", 0);
        let err = m
            .rename(&vp("x/1"), &vp("y"), RenameMode::NoReplace)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::AlreadyExists);
        m.rename(&vp("x"), &vp("z"), RenameMode::NoReplace).await.unwrap();
        assert_eq!(m.read_file("z/1").unwrap(), b"1");
        assert!(!m.exists("x"));
        m.rename(&vp("z/1"), &vp("y"), RenameMode::Replace).await.unwrap();
        assert_eq!(m.read_file("y").unwrap(), b"1");
        assert!(m
            .rename(&vp("z"), &vp("z/q"), RenameMode::NoReplace)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn remove_and_create() {
        let m = MemoryProvider::default();
        m.add_file("d/f", b"", 0);
        assert_eq!(
            m.remove_dir(&vp("d")).await.unwrap_err().kind,
            ErrorKind::DirectoryNotEmpty
        );
        assert_eq!(
            m.remove_file(&vp("d")).await.unwrap_err().kind,
            ErrorKind::IsADirectory
        );
        m.remove_file(&vp("d/f")).await.unwrap();
        m.remove_dir(&vp("d")).await.unwrap();
        m.make_dir(&vp("n"), true).await.unwrap();
        assert_eq!(
            m.make_dir(&vp("n"), true).await.unwrap_err().kind,
            ErrorKind::AlreadyExists
        );
        m.make_dir(&vp("n"), false).await.unwrap();
        m.make_file(&vp("n/e")).await.unwrap();
        assert_eq!(
            m.make_file(&vp("n/e")).await.unwrap_err().kind,
            ErrorKind::AlreadyExists
        );
        assert_eq!(
            m.make_file(&vp("missing/e")).await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn read_only_and_injected_failures() {
        let m = MemoryProvider::new(Capabilities::with(&[cap::READ_ONLY]));
        assert_eq!(
            m.make_dir(&vp("x"), true).await.unwrap_err().kind,
            ErrorKind::ReadOnlyFilesystem
        );
        let m = MemoryProvider::default();
        m.add_file("f", b"abc", 0);
        m.fail_next("stat", "f", Error::kind(ErrorKind::ConnectionLost));
        assert_eq!(
            m.stat(&vp("f"), false, Lane::Bulk).await.unwrap_err().kind,
            ErrorKind::ConnectionLost
        );
        m.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
        assert_eq!(m.calls(), vec!["stat f", "stat f"]);
    }

    #[tokio::test]
    async fn symlinks() {
        let m = MemoryProvider::default();
        m.add_dir("dir");
        m.add_symlink("l", "dir");
        m.add_symlink("dangling", "nope");
        let e = m.stat(&vp("l"), false, Lane::Interactive).await.unwrap();
        assert!(e.is_symlink() && e.is_dir());
        let e = m.stat(&vp("l"), true, Lane::Interactive).await.unwrap();
        assert_eq!(e.kind, Kind::Dir);
        assert_eq!(e.name, b"l");
        let e = m.stat(&vp("dangling"), true, Lane::Interactive).await.unwrap();
        assert_eq!(e.target_kind, Kind::Unknown);
        assert_eq!(m.read_link(&vp("l")).await.unwrap(), b"dir");
    }

    #[tokio::test]
    #[allow(clippy::verbose_file_reads)]
    async fn byte_movement() {
        let m = MemoryProvider::default();
        m.add_file("src", b"0123456789", 0);
        let h = m.open_read(&vp("src"), Lane::Stream).await.unwrap();
        assert_eq!(h.read_at(3, 4).await.unwrap(), b"3456");
        assert_eq!(read_all(h.as_ref(), 100).await.unwrap(), b"0123456789");

        let tmp = tempfile::tempfile().unwrap();
        m.download_into(
            &vp("src"),
            OwnedFd::from(tmp.try_clone().unwrap()),
            ReadOptions::default(),
            no_progress(),
        )
        .await
        .unwrap();
        let mut local = tmp;
        local.seek(SeekFrom::Start(0)).unwrap();
        let mut got = Vec::new();
        local.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"0123456789");

        m.add_file("partial", b"0123", 0);
        let opts = WriteOptions {
            disposition: Disposition::Resume,
            offset: 4,
            ..WriteOptions::default()
        };
        m.upload_from(
            OwnedFd::from(local.try_clone().unwrap()),
            &vp("partial"),
            opts,
            no_progress(),
        )
        .await
        .unwrap();
        assert_eq!(m.read_file("partial").unwrap(), b"0123456789");
        let err = m
            .upload_from(
                OwnedFd::from(local),
                &vp("partial"),
                WriteOptions::default(),
                no_progress(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::AlreadyExists);
    }

    #[tokio::test]
    async fn an_upload_from_a_pipe_cannot_start_part_way() {
        let m = MemoryProvider::default();
        m.add_file("partial", b"0123", 0);
        let (r, w) = rustix::pipe::pipe().unwrap();
        Write::write_all(&mut std::fs::File::from(w), b"0123456789").unwrap();
        let opts = WriteOptions {
            disposition: Disposition::Resume,
            offset: 4,
            ..WriteOptions::default()
        };
        m.upload_from(r, &vp("partial"), opts, no_progress())
            .await
            .unwrap_err();
        assert_eq!(m.read_file("partial").unwrap(), b"0123");
    }

    #[tokio::test]
    async fn server_copy_checksum_space() {
        let m = MemoryProvider::default();
        m.add_file("a", b"abc", 0);
        m.server_copy(&vp("a"), &vp("b"), CopyOptions::default(), no_progress())
            .await
            .unwrap();
        assert_eq!(m.read_file("b").unwrap(), b"abc");
        assert!(m
            .server_copy(&vp("a"), &vp("b"), CopyOptions::default(), no_progress())
            .await
            .is_err());
        let sum = m.checksum(&vp("a"), "sha256").await.unwrap();
        assert_eq!(
            hex::encode(sum),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(m.space(&VPath::root()).await.unwrap().used, 6);
        let noserver = MemoryProvider::new(Capabilities::with(&[cap::WRITE]));
        noserver.add_file("a", b"abc", 0);
        assert_eq!(
            noserver
                .server_copy(&vp("a"), &vp("b"), CopyOptions::default(), no_progress())
                .await
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
    }

    async fn batch_sizes(m: &MemoryProvider) -> Vec<usize> {
        let (tx, mut rx) = mpsc::channel(64);
        m.list(&VPath::root(), Lane::Interactive, tx).await.unwrap();
        let mut sizes = Vec::new();
        while let Some(b) = rx.recv().await {
            sizes.push(b.len());
        }
        sizes
    }

    #[tokio::test]
    async fn listings_come_in_batches_of_the_set_size() {
        let m = MemoryProvider::default();
        for n in 0..5 {
            m.add_file(&format!("f{n}"), b"x", 0);
        }
        let m = m.with_batch(2);
        assert_eq!(batch_sizes(&m).await, [2, 2, 1]);
    }

    #[tokio::test]
    async fn each_mount_is_its_own_device() {
        let m = MemoryProvider::default().with_mount("a").with_mount("b");
        for f in ["top", "a/x", "a/y", "b/x"] {
            m.add_file(f, b"x", 0);
        }
        let id = |p: &'static str| {
            let m = &m;
            async move { m.file_id(&vp(p)).await.unwrap() }
        };
        assert_eq!(id("top").await.device, 1);
        assert_eq!(id("a/x").await.device, 2);
        assert_eq!(id("b/x").await.device, 3);
        assert_ne!(id("a/x").await, id("a/y").await);
        assert_eq!(id("a/y").await, id("a/y").await);
    }

    #[tokio::test]
    async fn a_link_to_a_link_is_reported_as_the_first_link() {
        let m = MemoryProvider::default();
        m.add_file("f", b"data", 0);
        m.add_symlink("inner", "f");
        m.add_symlink("outer", "inner");
        let e = m.stat(&vp("outer"), true, Lane::Interactive).await.unwrap();
        assert_eq!(e.kind, Kind::Symlink);
        assert_eq!(e.target_kind, Kind::Unknown);
        assert_eq!(e.size, Some(5));
    }

    #[tokio::test]
    async fn a_link_names_its_target_kind() {
        let m = MemoryProvider::default();
        m.add_dir("dir");
        m.add_file("f", b"data", 0);
        m.add_symlink("l", "dir");
        m.add_symlink("lf", "f");
        let e = m.stat(&vp("l"), false, Lane::Interactive).await.unwrap();
        assert_eq!((e.kind, e.target_kind), (Kind::Symlink, Kind::Dir));
        let e = m.stat(&vp("lf"), false, Lane::Interactive).await.unwrap();
        assert_eq!((e.kind, e.target_kind), (Kind::Symlink, Kind::File));
    }

    #[tokio::test]
    async fn hardlinks_only_where_the_server_has_them() {
        let m = MemoryProvider::default();
        m.add_file("f", b"data", 0);
        assert_eq!(
            m.make_hardlink(&vp("f"), &vp("h")).await.unwrap_err().kind,
            ErrorKind::Unsupported
        );
        assert!(!m.exists("h"));
        let linked = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::HARDLINKS]));
        linked.add_file("f", b"data", 0);
        linked.make_hardlink(&vp("f"), &vp("h")).await.unwrap();
        assert_eq!(linked.read_file("h").unwrap(), b"data");
    }

    #[tokio::test]
    async fn space_counts_stored_bytes_on_a_one_gib_disk() {
        let m = MemoryProvider::default();
        m.add_file("a", b"abcde", 0);
        let s = m.space(&VPath::root()).await.unwrap();
        assert_eq!((s.free, s.total, s.used), (1_073_741_824, 1_073_741_829, 5));
    }
}
