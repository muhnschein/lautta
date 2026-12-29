// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{
    check_one_by_one, no_progress, AttributeChanges, CopyOptions, Disposition, FolderCheck, KnownFolder,
    Lane, ProgressSink, Provider, ReadHandle, ReadOptions, RenameMode, SpaceInfo, WriteOptions,
};
use crate::bridge::convert::{capabilities_from_wire, entry_from_wire, finished_error};
use crate::bridge::link::{rpc, Link};
use crate::bridge::{bridge_id, location_id, BridgeClient, Level};
use crate::bridge::{FEATURE_CHECK, FEATURE_SEARCH};
use crate::entry::{cap, system_time_to_ms, Capabilities, Entry};
use crate::error::{Error, ErrorKind, Result};
use crate::uri::LocationId;
use crate::vpath::VPath;
use async_trait::async_trait;
use netvfs_bridge_proto::limits::{MAX_CALL_BODY, MAX_CHECK_ITEMS, MAX_READ};
use netvfs_bridge_proto::Fd;
use netvfs_bridge_proto::{Opts, OptsBuilder, WireCheckItem, WireCheckResult, WireWalkItem};
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, watch};

pub struct NetvfsProvider {
    client: BridgeClient,
    loc: String,
    caps: RwLock<Option<Capabilities>>,
}

crate::opaque_debug!(NetvfsProvider);

impl NetvfsProvider {
    #[must_use]
    pub fn new(client: BridgeClient, location: &str) -> Self {
        Self {
            client,
            loc: bridge_id(location).to_owned(),
            caps: RwLock::new(None),
        }
    }

    pub async fn connect(client: BridgeClient, location: &str) -> Result<Self> {
        let provider = Self::new(client, location);
        provider.refresh_capabilities().await?;
        Ok(provider)
    }

    pub fn location(&self) -> LocationId {
        location_id(&self.loc)
    }

    pub async fn refresh_capabilities(&self) -> Result<()> {
        let wire = rpc(self.link()?.proxy().capabilities(&self.loc).await)?;
        *self
            .caps
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(capabilities_from_wire(&wire));
        Ok(())
    }

    pub fn has_capabilities(&self) -> bool {
        self.caps
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn link(&self) -> Result<Arc<Link>> {
        self.client.files_link()
    }

    fn wire(&self, path: &VPath) -> Vec<u8> {
        let absolute = self.client.location(&self.loc).is_some_and(|l| l.absolute_paths);
        if absolute {
            [b"/", path.as_bytes()].concat()
        } else {
            path.as_bytes().to_vec()
        }
    }
}

fn counted_from(offset: u64, progress: ProgressSink) -> ProgressSink {
    Arc::new(move |done, total| {
        progress(
            offset.saturating_add(done),
            total.map(|t| offset.saturating_add(t)),
        );
    })
}

impl BridgeClient {
    #[must_use]
    pub fn provider(&self, location: &str) -> NetvfsProvider {
        NetvfsProvider::new(self.clone(), location)
    }
}

const CHECK_CALL_BYTES: usize = 32;
const CHECK_ITEM_BYTES: usize = 26;

fn check_parts(loc: &str, items: &[WireCheckItem]) -> Vec<std::ops::Range<usize>> {
    let room = MAX_CALL_BODY
        .saturating_sub(CHECK_CALL_BYTES)
        .saturating_sub(loc.len());
    let mut parts = Vec::new();
    let (mut start, mut used) = (0_usize, 0_usize);
    for (i, item) in items.iter().enumerate() {
        let size = item
            .path
            .len()
            .saturating_add(item.etag.len())
            .saturating_add(CHECK_ITEM_BYTES);
        if i > start && (i.saturating_sub(start) == MAX_CHECK_ITEMS || used.saturating_add(size) > room) {
            parts.push(start..i);
            start = i;
            used = 0;
        }
        used = used.saturating_add(size);
    }
    if start < items.len() {
        parts.push(start..items.len());
    }
    parts
}

fn upload_opts(opts: &WriteOptions) -> Opts {
    let resume = opts.disposition == Disposition::Resume && opts.offset > 0;
    let disposition = match opts.disposition {
        Disposition::Create => "create",
        Disposition::Resume if resume => "resume",
        Disposition::Truncate | Disposition::Resume => "truncate",
    };
    let mut b = OptsBuilder::new()
        .str("lane", opts.lane.wire())
        .str("disposition", disposition);
    if resume {
        b = b.int("offset", to_i64(opts.offset));
    }
    if let Some(total) = opts.size {
        let length = if resume {
            total.saturating_sub(opts.offset)
        } else {
            total
        };
        b = b.int("size", to_i64(length));
    }
    if let Some(mode) = opts.mode {
        b = b.int("createMode", i64::from(mode & 0o7777));
    }
    if let Some(t) = opts.modified {
        b = b.int("mtimeMs", system_time_to_ms(t));
    }
    b.build()
}

fn download_opts(opts: &ReadOptions) -> Opts {
    let mut b = OptsBuilder::new().str("lane", Lane::Bulk.wire());
    if opts.offset > 0 {
        b = b.int("offset", to_i64(opts.offset));
    }
    b.build()
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(crate) fn folder_checks(count: usize, results: Vec<WireCheckResult>) -> Vec<FolderCheck> {
    let mut out: Vec<Option<FolderCheck>> = (0..count).map(|_| None).collect();
    for r in results {
        let Some(slot) = usize::try_from(r.index).ok().and_then(|i| out.get_mut(i)) else {
            continue;
        };
        if let Some(e) = finished_error(&r.error, "", &HashMap::new()) {
            *slot = Some(FolderCheck::Failed(e));
            continue;
        }
        let children = r.children.iter().map(entry_from_wire);
        match slot {
            Some(FolderCheck::Listed(_, all)) if r.listed => all.extend(children),
            _ if r.listed => *slot = Some(FolderCheck::Listed(entry_from_wire(&r.entry), children.collect())),
            _ => *slot = Some(FolderCheck::Unchanged(entry_from_wire(&r.entry))),
        }
    }
    out.into_iter()
        .map(|slot| {
            slot.unwrap_or_else(|| {
                FolderCheck::Failed(Error::new(
                    ErrorKind::ProtocolError,
                    "the bridge left a folder out",
                ))
            })
        })
        .collect()
}

pub(crate) fn found_below(root: &VPath, items: &[WireWalkItem]) -> Vec<(VPath, Entry)> {
    items
        .iter()
        .filter_map(|item| {
            let mut path = root.clone();
            for part in item.path.split(|b| *b == b'/') {
                path = path.join(part).ok()?;
            }
            (path.name() == Some(item.entry.name.as_slice())).then(|| (path, entry_from_wire(&item.entry)))
        })
        .collect()
}

fn with_access(mut caps: Capabilities, level: Option<Level>) -> Capabilities {
    let flags: &[&str] = match level {
        None | Some(Level::Full) => &[],
        Some(Level::ReadAdd) => &[cap::NO_CHANGE],
        Some(Level::Read) => &[cap::READ_ONLY],
        Some(Level::Add) => &[cap::NO_CHANGE, cap::NO_READ],
    };
    caps.raw.extend(flags.iter().map(|f| (*f).to_owned()));
    caps
}

#[async_trait]
impl Provider for NetvfsProvider {
    fn capabilities(&self) -> Capabilities {
        let caps = self
            .caps
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| Capabilities::with(&[cap::WRITE]));
        with_access(caps, self.client.access(&self.loc))
    }

    async fn known_capabilities(&self) -> Capabilities {
        if !self.has_capabilities() {
            if let Err(e) = self.refresh_capabilities().await {
                log::debug!("capabilities of {}: {e}", self.loc);
            }
        }
        self.capabilities()
    }

    async fn reach(&self) -> Result<()> {
        if self.has_capabilities() {
            return Ok(());
        }
        match self.refresh_capabilities().await {
            Err(e) if e.kind.is_unreachable() => Err(e),
            _ => Ok(()),
        }
    }

    async fn check_folders(
        &self,
        folders: &[KnownFolder],
        now_ms: i64,
        lane: Lane,
    ) -> Result<Vec<FolderCheck>> {
        if !self.client.offers(FEATURE_CHECK) {
            return Ok(check_one_by_one(self, folders, now_ms, lane).await);
        }
        let link = self.link()?;
        let items: Vec<WireCheckItem> = folders
            .iter()
            .map(|f| WireCheckItem {
                path: self.wire(&f.path),
                etag: f.etag.clone().unwrap_or_default(),
                mtime_ms: f.modified_ms.unwrap_or(-1),
            })
            .collect();
        let mut out = Vec::with_capacity(folders.len());
        for part in check_parts(&self.loc, &items) {
            let results = link
                .check(&self.loc, items.get(part.clone()).unwrap_or_default(), lane)
                .await?;
            out.extend(folder_checks(part.len(), results));
        }
        Ok(out)
    }

    async fn search_names(&self, root: &VPath, text: &str, limit: u32) -> Result<Vec<(VPath, Entry)>> {
        if !self.client.offers(FEATURE_SEARCH) || !self.capabilities().raw.contains(cap::SEARCH) {
            return Err(Error::new(ErrorKind::Unsupported, "this server cannot search"));
        }
        let found = self
            .link()?
            .search(&self.loc, &self.wire(root), text, limit)
            .await?;
        Ok(found_below(root, &found))
    }

    async fn list(&self, dir: &VPath, lane: Lane, out: mpsc::Sender<Vec<Entry>>) -> Result<()> {
        self.link()?.list(&self.loc, &self.wire(dir), lane, &out).await
    }

    async fn stat(&self, path: &VPath, follow: bool, lane: Lane) -> Result<Entry> {
        let wire = rpc(self
            .link()?
            .proxy()
            .stat(&self.loc, &self.wire(path), follow, lane.wire())
            .await)?;
        Ok(entry_from_wire(&wire))
    }

    async fn read_link(&self, path: &VPath) -> Result<Vec<u8>> {
        rpc(self.link()?.proxy().read_link(&self.loc, &self.wire(path)).await)
    }

    async fn make_dir(&self, path: &VPath, exclusive: bool) -> Result<()> {
        rpc(self
            .link()?
            .proxy()
            .make_dir(&self.loc, &self.wire(path), exclusive)
            .await)
    }

    async fn make_file(&self, path: &VPath) -> Result<()> {
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        drop(writer);
        let opts = WriteOptions {
            disposition: Disposition::Create,
            size: Some(0),
            ..WriteOptions::default()
        };
        self.upload_from(reader, path, opts, no_progress()).await
    }

    async fn remove_file(&self, path: &VPath) -> Result<()> {
        rpc(self
            .link()?
            .proxy()
            .remove_file(&self.loc, &self.wire(path))
            .await)
    }

    async fn remove_dir(&self, path: &VPath) -> Result<()> {
        rpc(self.link()?.proxy().remove_dir(&self.loc, &self.wire(path)).await)
    }

    async fn rename(&self, from: &VPath, to: &VPath, mode: RenameMode) -> Result<()> {
        let replace = mode == RenameMode::Replace;
        rpc(self
            .link()?
            .proxy()
            .rename(&self.loc, &self.wire(from), &self.wire(to), replace)
            .await)
    }

    async fn set_attributes(&self, path: &VPath, changes: AttributeChanges) -> Result<()> {
        let mut b = OptsBuilder::new();
        if let Some(mode) = changes.mode {
            b = b.int("mode", i64::from(mode & 0o7777));
        }
        if let Some(t) = changes.modified {
            b = b.int("mtimeMs", system_time_to_ms(t));
        }
        let wire = b.build();
        if wire.is_empty() {
            return Ok(());
        }
        rpc(self
            .link()?
            .proxy()
            .set_attributes(&self.loc, &self.wire(path), &wire)
            .await)
    }

    async fn make_symlink(&self, target: &[u8], link: &VPath) -> Result<()> {
        rpc(self
            .link()?
            .proxy()
            .make_symlink(&self.loc, target, &self.wire(link))
            .await)
    }

    async fn make_hardlink(&self, existing: &VPath, new_path: &VPath) -> Result<()> {
        rpc(self
            .link()?
            .proxy()
            .make_hardlink(&self.loc, &self.wire(existing), &self.wire(new_path))
            .await)
    }

    async fn open_read(&self, path: &VPath, lane: Lane) -> Result<Box<dyn ReadHandle>> {
        if !self.known_capabilities().await.has(cap::RANDOM_READ) {
            return self.open_ranged(path, lane).await;
        }
        let link = self.link()?;
        let wire = self.wire(path);
        let opened = match link.open_read(&self.loc, &wire, lane).await {
            Ok(opened) => opened,
            Err(e) => return Err(self.special_is_not_a_file(path, lane, e).await),
        };
        let size = opened.size();
        let rt = tokio::runtime::Handle::current();
        let stamping = {
            let (link, loc, wire) = (Arc::clone(&link), self.loc.clone(), wire.clone());
            rt.spawn(async move { stamp_of(&link, &loc, &wire, lane).await })
        };
        Ok(Box::new(NetvfsReadHandle {
            link,
            loc: self.loc.clone(),
            path: wire,
            lane,
            handle: AtomicU32::new(opened.keep()),
            reopening: tokio::sync::Mutex::new(()),
            size: u64::try_from(size).ok(),
            stamp: tokio::sync::OnceCell::new(),
            stamping: tokio::sync::Mutex::new(Some(stamping)),
            rt,
        }))
    }

    async fn upload_from(
        &self,
        src: OwnedFd,
        dst: &VPath,
        opts: WriteOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        let link = self.link()?;
        let wire = upload_opts(&opts);
        let (proxy, loc, dst) = (link.proxy().clone(), self.loc.clone(), self.wire(dst));
        let start = async move {
            let started = proxy.upload(&loc, &dst, Fd::from(&src), &wire).await;
            drop(src);
            started
        };
        link.run_job(start, &progress).await.map(|_| ())
    }

    async fn download_into(
        &self,
        src: &VPath,
        dst: OwnedFd,
        opts: ReadOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        let link = self.link()?;
        let wire = download_opts(&opts);
        let progress = counted_from(opts.offset, progress);
        let (proxy, loc, path) = (link.proxy().clone(), self.loc.clone(), self.wire(src));
        let start = async move {
            let started = proxy.download(&loc, &path, Fd::from(&dst), &wire).await;
            drop(dst);
            started
        };
        match link.run_job(start, &progress).await {
            Ok(_) => Ok(()),
            Err(e) => Err(self.special_is_not_a_file(src, Lane::Bulk, e).await),
        }
    }

    async fn server_copy(
        &self,
        from: &VPath,
        to: &VPath,
        opts: CopyOptions,
        _progress: ProgressSink,
    ) -> Result<()> {
        let wire = OptsBuilder::new().bool("replace", opts.replace).build();
        rpc(self
            .link()?
            .proxy()
            .server_copy(&self.loc, &self.wire(from), &self.wire(to), &wire)
            .await)
    }

    async fn checksum(&self, path: &VPath, algorithm: &str) -> Result<Vec<u8>> {
        let sum = rpc(self
            .link()?
            .proxy()
            .checksum(&self.loc, &self.wire(path), algorithm)
            .await);
        match sum {
            Ok(sum) => Ok(sum),
            Err(e) => Err(self.special_is_not_a_file(path, Lane::Interactive, e).await),
        }
    }

    async fn remove_tree(&self, path: &VPath) -> Result<()> {
        let link = self.link()?;
        let (proxy, loc, path) = (link.proxy().clone(), self.loc.clone(), self.wire(path));
        let uncounted: ProgressSink = Arc::new(|_, _| {});
        link.run_job(async move { proxy.remove_tree(&loc, &path).await }, &uncounted)
            .await?;
        Ok(())
    }

    async fn space(&self, dir: &VPath) -> Result<SpaceInfo> {
        let (free, total, used) = rpc(self.link()?.proxy().space_info(&self.loc, &self.wire(dir)).await)?;
        space_told(free, total, used)
    }
}

fn space_told(free: i64, total: i64, used: i64) -> Result<SpaceInfo> {
    let known = |v: i64| u64::try_from(v).unwrap_or(0);
    Ok(SpaceInfo {
        free: u64::try_from(free).map_err(|_cause| {
            Error::new(ErrorKind::Unsupported, "the server does not say how much is free")
        })?,
        total: known(total),
        used: known(used),
    })
}

impl NetvfsProvider {
    async fn special_is_not_a_file(&self, path: &VPath, lane: Lane, e: Error) -> Error {
        if e.kind != ErrorKind::Unsupported {
            return e;
        }
        match self.stat(path, true, lane).await {
            Ok(entry) if entry.is_special() => Error {
                kind: ErrorKind::NotAFile,
                ..e
            },
            _ => e,
        }
    }

    async fn open_ranged(&self, path: &VPath, lane: Lane) -> Result<Box<dyn ReadHandle>> {
        let entry = self.stat(path, true, lane).await?;
        if entry.is_dir() {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        if entry.is_special() {
            return Err(Error::new(ErrorKind::NotAFile, "not a regular file"));
        }
        Ok(Box::new(RangedReadHandle {
            link: self.link()?,
            loc: self.loc.clone(),
            path: self.wire(path),
            lane,
            size: entry.size,
            last: tokio::sync::Mutex::new(None),
        }))
    }
}

const FIRST_RANGE_BYTES: u64 = 1 << 20;
const MAX_RANGE_BYTES: u64 = 16 << 20;

#[derive(Default)]
struct Arrived {
    bytes: Vec<u8>,
    end: Option<Result<()>>,
}

struct Piece {
    offset: u64,
    length: u64,
    arrived: watch::Sender<Arrived>,
    task: tokio::task::JoinHandle<()>,
}

impl Piece {
    fn arrived_bytes(&self) -> u64 {
        self.arrived.borrow().bytes.len() as u64
    }

    fn soon_has(&self, offset: u64) -> bool {
        let reach = self
            .arrived_bytes()
            .saturating_add(FIRST_RANGE_BYTES)
            .min(self.length);
        offset >= self.offset && offset < self.offset.saturating_add(reach)
    }

    async fn read(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let start = usize::try_from(offset.saturating_sub(self.offset)).unwrap_or(usize::MAX);
        let whole = usize::try_from(self.length).unwrap_or(usize::MAX);
        let want = start.saturating_add(max).min(whole);
        let mut arrived = self.arrived.subscribe();
        let ready = arrived
            .wait_for(|a| a.end.is_some() || a.bytes.len() >= want)
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, format!("range reader stopped: {e}")))?;
        if let Some(bytes) = ready.bytes.get(start..want.min(ready.bytes.len())) {
            if !bytes.is_empty() {
                return Ok(bytes.to_vec());
            }
        }
        ready.end.clone().unwrap_or(Ok(())).map(|()| Vec::new())
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        if self.length.saturating_sub(self.arrived_bytes()) > FIRST_RANGE_BYTES {
            self.task.abort();
        }
    }
}

fn drain(mut reader: std::io::Take<std::fs::File>, arrived: &watch::Sender<Arrived>) -> std::io::Result<()> {
    let mut chunk = vec![0; 64 << 10];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        arrived.send_modify(|a| a.bytes.extend_from_slice(chunk.get(..n).unwrap_or_default()));
    }
}

fn length_after(left: Option<Piece>, offset: u64) -> u64 {
    match left {
        Some(piece) if piece.offset.saturating_add(piece.arrived_bytes()) == offset => {
            piece.length.saturating_mul(2).min(MAX_RANGE_BYTES)
        }
        _ => FIRST_RANGE_BYTES,
    }
}

struct RangedReadHandle {
    link: Arc<Link>,
    loc: String,
    path: Vec<u8>,
    lane: Lane,
    size: Option<u64>,
    last: tokio::sync::Mutex<Option<Piece>>,
}

impl RangedReadHandle {
    fn fetch(&self, offset: u64, length: u64) -> Result<Piece> {
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        let arrived = watch::Sender::new(Arrived::default());
        let filled = arrived.clone();
        let drained =
            tokio::task::spawn_blocking(move || drain(std::fs::File::from(reader).take(length), &filled));
        let opts = OptsBuilder::new()
            .str("lane", self.lane.wire())
            .int("offset", to_i64(offset))
            .int("size", to_i64(length))
            .build();
        let (proxy, loc, path) = (self.link.proxy().clone(), self.loc.clone(), self.path.clone());
        let start = async move {
            let started = proxy.download(&loc, &path, Fd::from(&writer), &opts).await;
            drop(writer);
            started
        };
        let (link, ended) = (Arc::clone(&self.link), arrived.clone());
        let task = tokio::spawn(async move {
            let job = link.run_job(start, &no_progress()).await;
            let end = match drained.await {
                Ok(Ok(())) => job.map(|_| ()),
                Ok(Err(e)) => Err(e.into()),
                Err(e) => Err(Error::new(
                    ErrorKind::Internal,
                    format!("range reader failed: {e}"),
                )),
            };
            ended.send_modify(|a| a.end = Some(end));
        });
        Ok(Piece {
            offset,
            length,
            arrived,
            task,
        })
    }
}

#[async_trait]
impl ReadHandle for RangedReadHandle {
    fn size(&self) -> Option<u64> {
        self.size
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        if max == 0 || self.size.is_some_and(|s| offset >= s) {
            return Ok(Vec::new());
        }
        let max = max.min(MAX_READ as usize);
        let mut last = self.last.lock().await;
        let piece = match last.take() {
            Some(piece) if piece.soon_has(offset) => piece,
            left => self.fetch(offset, length_after(left, offset).max(max as u64))?,
        };
        let piece = last.insert(piece);
        let read = piece.read(offset, max).await;
        if read.is_err() {
            *last = None;
        }
        read
    }
}

struct NetvfsReadHandle {
    link: Arc<Link>,
    loc: String,
    path: Vec<u8>,
    lane: Lane,
    handle: AtomicU32,
    reopening: tokio::sync::Mutex<()>,
    size: Option<u64>,
    stamp: tokio::sync::OnceCell<Option<Stamp>>,
    stamping: tokio::sync::Mutex<Option<tokio::task::JoinHandle<Option<Stamp>>>>,
    rt: tokio::runtime::Handle,
}

type Stamp = (Option<std::time::SystemTime>, Option<Vec<u8>>);

async fn stamp_of(link: &Link, loc: &str, path: &[u8], lane: Lane) -> Option<Stamp> {
    let wire = link.proxy().stat(loc, path, true, lane.wire()).await.ok()?;
    let entry = entry_from_wire(&wire);
    (entry.modified.is_some() || entry.etag.is_some()).then_some((entry.modified, entry.etag))
}

fn changed_while_lost() -> Error {
    Error::new(
        ErrorKind::ConnectionLost,
        "the file changed while the connection was lost",
    )
}

impl NetvfsReadHandle {
    async fn stamp(&self) -> Option<&Stamp> {
        self.stamp
            .get_or_init(|| async {
                let mut job = self.stamping.lock().await;
                let stamp = match job.as_mut() {
                    Some(running) => running.await.ok().flatten(),
                    None => None,
                };
                *job = None;
                stamp
            })
            .await
            .as_ref()
    }

    async fn read_from(&self, handle: u32, offset: i64, want: u32) -> Result<Vec<u8>> {
        rpc(self.link.proxy().read(handle, offset, want).await.map(|b| b.0))
    }

    async fn reopen(&self, lost: u32) -> Result<u32> {
        let _turn = self.reopening.lock().await;
        let current = self.handle.load(Ordering::Acquire);
        if current != lost {
            return Ok(current);
        }
        let Some(before) = self.stamp().await else {
            return Err(changed_while_lost());
        };
        let opened = self.link.open_read(&self.loc, &self.path, self.lane).await?;
        let now = stamp_of(&self.link, &self.loc, &self.path, self.lane).await;
        if u64::try_from(opened.size()).ok() != self.size || now.as_ref() != Some(before) {
            return Err(changed_while_lost());
        }
        let handle = opened.keep();
        self.handle.store(handle, Ordering::Release);
        self.close_later(lost);
        Ok(handle)
    }

    fn close_later(&self, handle: u32) {
        let link = Arc::clone(&self.link);
        self.rt.spawn(async move {
            link.proxy().close(handle).await.ok();
        });
    }
}

#[async_trait]
impl ReadHandle for NetvfsReadHandle {
    fn size(&self) -> Option<u64> {
        self.size
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        if max == 0 {
            return Ok(Vec::new());
        }
        let offset = i64::try_from(offset)
            .map_err(|_cause| Error::new(ErrorKind::InvalidArgument, "offset too large"))?;
        let want = u32::try_from(max).unwrap_or(u32::MAX).min(MAX_READ);
        self.stamp().await;
        let handle = self.handle.load(Ordering::Acquire);
        match self.read_from(handle, offset, want).await {
            Err(e) if e.kind == ErrorKind::ConnectionLost => {
                let handle = self.reopen(handle).await?;
                self.read_from(handle, offset, want).await
            }
            read => read,
        }
    }

    async fn read_ahead(&self, offset: u64, bytes: u64) -> Result<()> {
        let offset = i64::try_from(offset)
            .map_err(|_cause| Error::new(ErrorKind::InvalidArgument, "offset too large"))?;
        rpc(self
            .link
            .proxy()
            .read_ahead(self.handle.load(Ordering::Acquire), offset, to_i64(bytes))
            .await)
    }
}

impl Drop for NetvfsReadHandle {
    fn drop(&mut self) {
        if let Some(stamping) = self.stamping.get_mut().take() {
            stamping.abort();
        }
        let handle = *self.handle.get_mut();
        self.close_later(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netvfs_bridge_proto::{value_bool, value_i64, value_str, WireEntry};
    use std::time::{Duration, UNIX_EPOCH};

    fn check_body(loc: &str, items: &[WireCheckItem]) -> usize {
        zbus::Message::method_call("/org/netvfs/Bridge", "Check")
            .build(&(loc, items, "interactive"))
            .unwrap()
            .body()
            .len()
    }

    #[test]
    fn a_server_without_a_quota_has_no_free_space_figure() {
        assert_eq!(space_told(-1, -1, 7).unwrap_err().kind, ErrorKind::Unsupported);
        let full = space_told(0, -1, 7).unwrap();
        assert_eq!((full.free, full.total, full.used), (0, 0, 7));
    }

    #[test]
    fn check_parts_cover_every_item_in_order_and_stay_under_the_call_body_limit() {
        let long_loc = "l".repeat(64);
        for loc in ["account:1", long_loc.as_str()] {
            for path in [0, 1, 3, 7, 200, 1021, 4096] {
                for etag in [0, 1, 5, 1001, 1024] {
                    let item = WireCheckItem {
                        path: vec![b'p'; path],
                        etag: vec![b'e'; etag],
                        mtime_ms: -1,
                    };
                    let items = vec![item; MAX_CHECK_ITEMS + 1];
                    let parts = check_parts(loc, &items);
                    let mut next = 0;
                    for part in &parts {
                        assert_eq!(part.start, next);
                        assert!(!part.is_empty() && part.len() <= MAX_CHECK_ITEMS);
                        assert!(
                            check_body(loc, &items[part.clone()]) <= MAX_CALL_BODY,
                            "{loc} {path} {etag}"
                        );
                        next = part.end;
                    }
                    assert_eq!(next, items.len());
                }
            }
        }
    }

    #[test]
    fn check_parts_of_long_items_are_as_full_as_the_call_body_limit_allows() {
        for (path, etag) in [(4096, 1024), (4093, 1021)] {
            let item = WireCheckItem {
                path: vec![b'p'; path],
                etag: vec![b'e'; etag],
                mtime_ms: -1,
            };
            let items = vec![item; MAX_CHECK_ITEMS];
            let parts = check_parts("account:1", &items);
            assert!(parts.len() > 2);
            for full in &parts[..parts.len() - 1] {
                let one_more = &items[full.start..=full.end];
                assert!(check_body("account:1", one_more) > MAX_CALL_BODY, "{path} {etag}");
            }
        }
    }

    #[test]
    fn small_checks_go_in_parts_of_up_to_1024_items() {
        let item = WireCheckItem {
            path: b"a".to_vec(),
            etag: Vec::new(),
            mtime_ms: -1,
        };
        assert!(check_parts("account:1", &[]).is_empty());
        assert_eq!(check_parts("account:1", &vec![item.clone(); 1024]), vec![0..1024]);
        assert_eq!(
            check_parts("account:1", &vec![item; 1025]),
            vec![0..1024, 1024..1025]
        );
        let huge = WireCheckItem {
            path: vec![b'p'; MAX_CALL_BODY],
            etag: Vec::new(),
            mtime_ms: -1,
        };
        assert_eq!(check_parts("account:1", &[huge]), vec![0..1]);
    }

    fn int(o: &Opts, k: &str) -> Option<i64> {
        o.get(k).and_then(value_i64)
    }

    #[test]
    fn levels_narrow_the_capabilities() {
        let server = Capabilities::with(&[cap::WRITE, cap::SERVER_COPY]);
        let at = |level| with_access(server.clone(), level);
        assert_eq!(at(None), server);
        assert_eq!(at(Some(Level::Full)), server);
        let read = at(Some(Level::Read));
        assert!(!read.writable() && read.readable() && read.has(cap::SERVER_COPY));
        let read_add = at(Some(Level::ReadAdd));
        assert!(read_add.writable() && !read_add.changeable() && read_add.readable());
        let add = at(Some(Level::Add));
        assert!(add.writable() && !add.changeable() && !add.readable());
    }

    #[test]
    fn upload_options_for_a_fresh_write() {
        let o = upload_opts(&WriteOptions {
            disposition: Disposition::Truncate,
            size: Some(10),
            mode: Some(0o100_600),
            modified: Some(UNIX_EPOCH + Duration::from_millis(1234)),
            ..WriteOptions::default()
        });
        assert_eq!(
            o.get("disposition").and_then(value_str).as_deref(),
            Some("truncate")
        );
        assert_eq!(o.get("lane").and_then(value_str).as_deref(), Some("bulk"));
        assert_eq!(
            (int(&o, "size"), int(&o, "createMode"), int(&o, "mtimeMs")),
            (Some(10), Some(0o600), Some(1234))
        );
        assert!(!o.contains_key("offset"));
    }

    #[test]
    fn an_upload_asks_for_the_lane_it_is_given() {
        let o = upload_opts(&WriteOptions {
            lane: Lane::Stream,
            ..WriteOptions::default()
        });
        assert_eq!(o.get("lane").and_then(value_str).as_deref(), Some("stream"));
    }

    #[test]
    fn a_resume_counts_the_length_from_the_offset() {
        let o = upload_opts(&WriteOptions {
            disposition: Disposition::Resume,
            offset: 4,
            size: Some(10),
            ..WriteOptions::default()
        });
        assert_eq!(
            o.get("disposition").and_then(value_str).as_deref(),
            Some("resume")
        );
        assert_eq!((int(&o, "offset"), int(&o, "size")), (Some(4), Some(6)));
    }

    #[test]
    fn resuming_at_zero_is_a_fresh_write() {
        let o = upload_opts(&WriteOptions {
            disposition: Disposition::Resume,
            ..WriteOptions::default()
        });
        assert_eq!(
            o.get("disposition").and_then(value_str).as_deref(),
            Some("truncate")
        );
        assert!(!o.contains_key("offset"));
        let c = upload_opts(&WriteOptions::default());
        assert_eq!(
            c.get("disposition").and_then(value_str).as_deref(),
            Some("create")
        );
    }

    #[test]
    fn download_options_carry_the_offset_only_when_resuming() {
        assert!(!download_opts(&ReadOptions::default()).contains_key("offset"));
        let o = download_opts(&ReadOptions { offset: 7 });
        assert_eq!(int(&o, "offset"), Some(7));
        assert!(o.get("lane").and_then(value_str).is_some());
        assert!(o.get("nothing").and_then(value_bool).is_none());
    }

    fn named(name: &str) -> WireEntry {
        WireEntry {
            name: name.as_bytes().to_vec(),
            kind: 2,
            ..WireEntry::default()
        }
    }

    fn result(index: u32, listed: bool, children: &[&str]) -> WireCheckResult {
        WireCheckResult {
            index,
            error: String::new(),
            entry: named("d"),
            listed,
            children: children.iter().map(|c| named(c)).collect(),
        }
    }

    fn names(check: &FolderCheck) -> Option<Vec<Vec<u8>>> {
        match check {
            FolderCheck::Listed(_, all) => Some(all.iter().map(|e| e.name.clone()).collect()),
            _ => None,
        }
    }

    #[test]
    fn a_folder_listed_over_several_results_keeps_every_entry() {
        let checks = folder_checks(1, vec![result(0, true, &["a"]), result(0, true, &["b", "c"])]);
        assert_eq!(
            names(&checks[0]),
            Some(vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()])
        );
    }

    #[test]
    fn a_later_unchanged_result_for_a_listed_folder_wins() {
        let checks = folder_checks(1, vec![result(0, true, &["a"]), result(0, false, &[])]);
        assert!(matches!(checks[0], FolderCheck::Unchanged(_)));
    }
}
