// SPDX-License-Identifier: LGPL-2.1-or-later

mod blocks;
mod sevenz;
mod tarfmt;
#[cfg(test)]
mod tests;
mod zipdir;
mod zstdfmt;

use crate::entry::{cap, Capabilities, Entry, EntryFlags, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::num::At as _;
use crate::num::Num as _;
use crate::password::Password;
use crate::provider::{
    AttributeChanges, CopyOptions, Lane, ProgressSink, Provider, ReadHandle, ReadOptions, RenameMode,
    SpaceInfo, WriteOptions,
};
use crate::room::{Meter, Room};
use crate::uri::Uri;
use crate::vpath::VPath;
use async_trait::async_trait;
use blocks::{from_io, BlockSource, BLOCK};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::mpsc;
#[cfg(test)]
pub(crate) use zipdir::{dos_to_time, dos_to_time_in};

pub const MEMORY_LIMIT: u64 = 16 * 1024 * 1024;
const LIST_BATCH: usize = 256;
const MAX_HOPS: usize = 8;
const MAX_LINK: u64 = 4096;
const IMPLICIT_DIR_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_SKIPPED_NAMES: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar(Compression),
    Single(Compression),
    SevenZ,
}

#[derive(Debug, Clone)]
enum Loc {
    Implicit,
    Zip(zipdir::ZipLoc),
    TarAt(u64),
    TarStream(u64),
    TarSparse,
    SevenZ(String),
}

struct RawEntry {
    name: Vec<u8>,
    kind: Kind,
    size: u64,
    mtime: Option<SystemTime>,
    mode: Option<u32>,
    link: Option<Vec<u8>>,
    loc: Loc,
}

#[derive(Debug, Clone)]
struct Node {
    kind: Kind,
    size: u64,
    mtime: Option<SystemTime>,
    mode: Option<u32>,
    link: Option<Vec<u8>>,
    loc: Loc,
}

impl Node {
    fn implicit_dir() -> Self {
        Self {
            kind: Kind::Dir,
            size: 0,
            mtime: None,
            mode: Some(0o755),
            link: None,
            loc: Loc::Implicit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: VPath,
    pub kind: Kind,
    pub size: u64,
}

pub const ARCHIVE_PREFIX: &str = "arc-";

#[must_use]
pub fn archive_location_id_str(source_uri: &str) -> String {
    let digest = Sha256::digest(source_uri.as_bytes());
    format!(
        "{ARCHIVE_PREFIX}{}",
        hex::encode(digest.get(..8).unwrap_or_default())
    )
}

#[must_use]
pub fn is_archive_location(id: &str) -> bool {
    id.starts_with(ARCHIVE_PREFIX)
}

#[must_use]
pub fn archive_location_id(source_uri: &Uri) -> String {
    archive_location_id_str(&source_uri.to_string())
}

fn has_tar_extension(name: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(name).to_lowercase();
    [
        ".tar",
        ".tar.gz",
        ".tgz",
        ".tar.bz2",
        ".tbz2",
        ".tbz",
        ".tar.xz",
        ".txz",
        ".tar.zst",
        ".tzst",
        ".tar.zstd",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn compression_magic(head: &[u8]) -> Option<Compression> {
    if head.starts_with(&[0x1f, 0x8b]) {
        Some(Compression::Gzip)
    } else if head.starts_with(b"BZh") {
        Some(Compression::Bzip2)
    } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        Some(Compression::Xz)
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Some(Compression::Zstd)
    } else {
        None
    }
}

fn has_ustar(block: &[u8]) -> bool {
    block.get(257..262) == Some(b"ustar")
}

#[must_use]
pub fn detect_format(head: &[u8], name: &[u8]) -> Option<ArchiveFormat> {
    if let Some(comp) = compression_magic(head) {
        let is_tar = has_tar_extension(name) || has_ustar(&tarfmt::decompressed_head(comp, head, 512));
        return Some(if is_tar {
            ArchiveFormat::Tar(comp)
        } else {
            ArchiveFormat::Single(comp)
        });
    }
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Some(ArchiveFormat::Zip);
    }
    if head.starts_with(&[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c]) {
        return Some(ArchiveFormat::SevenZ);
    }
    if has_ustar(head) || (head.len() >= 512 && has_tar_extension(name)) {
        return Some(ArchiveFormat::Tar(Compression::None));
    }
    None
}

fn single_name(archive: &[u8]) -> Vec<u8> {
    let lower = archive.to_ascii_lowercase();
    [".gz", ".gzip", ".bz2", ".xz", ".zst", ".zstd"]
        .iter()
        .find(|ext| lower.len() > ext.len() && lower.ends_with(ext.as_bytes()))
        .map_or_else(
            || archive.to_vec(),
            |ext| {
                archive
                    .get(..archive.len().saturating_sub(ext.len()))
                    .unwrap_or_default()
                    .to_vec()
            },
        )
}

#[must_use]
pub fn is_archive(head: &[u8], name: &[u8]) -> bool {
    detect_format(head, name).is_some()
}

fn sanitize(raw: &[u8]) -> Option<VPath> {
    if raw.first() == Some(&b'/') || raw.contains(&0) {
        return None;
    }
    let mut comps = raw.split(|b| *b == b'/' || *b == b'\\');
    if comps.clone().any(|c| c == b"..") {
        return None;
    }
    let drive = comps
        .next()
        .is_some_and(|c| c.len() == 2 && c.at(0).is_ascii_alphabetic() && c.at(1) == b':');
    if drive {
        return None;
    }
    VPath::parse(raw).ok()
}

fn resolve_link(parent: &VPath, target: &[u8]) -> Option<VPath> {
    let mut parts: Vec<&[u8]> = if target.first() == Some(&b'/') {
        Vec::new()
    } else {
        parent.components().collect()
    };
    for c in target.split(|b| *b == b'/') {
        match c {
            b"" | b"." => {}
            b".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    VPath::parse(&parts.join(&b'/')).ok()
}

struct Index {
    nodes: BTreeMap<VPath, Node>,
    children: HashMap<VPath, Vec<Vec<u8>>>,
    skipped: usize,
    skipped_names: Vec<Vec<u8>>,
    implicit_left: usize,
}

impl Index {
    fn build(entries: Vec<RawEntry>) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(VPath::root(), Node::implicit_dir());
        let mut index = Self {
            nodes,
            children: HashMap::new(),
            skipped: 0,
            skipped_names: Vec::new(),
            implicit_left: IMPLICIT_DIR_BYTES,
        };
        let mut first = HashMap::new();
        for (at, raw) in entries.into_iter().enumerate() {
            if raw.kind != Kind::Dir {
                note_first(&mut first, &raw.name, at);
            }
            index.add_raw(raw);
        }
        for (dir, names) in &mut index.children {
            names.sort_by_cached_key(|name| {
                let at = dir.join(name).ok().and_then(|path| first.get(&path).copied());
                (at.unwrap_or(usize::MAX), name.clone())
            });
        }
        index
    }

    fn add_raw(&mut self, raw: RawEntry) {
        let Some(path) = sanitize(&raw.name) else {
            self.skip(raw.name);
            return;
        };
        if path.is_root() {
            return;
        }
        let mut node = Node {
            kind: raw.kind,
            size: raw.size,
            mtime: raw.mtime,
            mode: raw.mode,
            link: raw.link,
            loc: raw.loc,
        };
        if node.kind == Kind::File && node.link.is_some() {
            let Some(target) = self.hard_link_target(node.link.as_deref().unwrap_or_default()) else {
                self.skip(raw.name);
                return;
            };
            node.size = target.size;
            node.loc = target.loc.clone();
            node.link = None;
        }
        if !self.insert(path, node) {
            self.skip(raw.name);
        }
    }

    fn skip(&mut self, name: Vec<u8>) {
        self.skipped = self.skipped.saturating_add(1);
        if self.skipped_names.len() < MAX_SKIPPED_NAMES {
            self.skipped_names.push(name);
        }
    }

    fn hard_link_target(&self, name: &[u8]) -> Option<&Node> {
        let path = sanitize(name)?;
        self.nodes
            .get(&path)
            .filter(|n| n.kind == Kind::File && n.link.is_none())
    }

    fn insert(&mut self, path: VPath, node: Node) -> bool {
        let mut missing = Vec::new();
        let mut cost = 0_usize;
        let mut up = path.parent().filter(|p| !p.is_root());
        while let Some(dir) = up {
            match self.nodes.get(&dir) {
                Some(n) if n.kind != Kind::Dir => return false,
                Some(_) => break,
                None => {
                    cost = cost.saturating_add(dir.as_bytes().len());
                    if cost > self.implicit_left {
                        return false;
                    }
                    up = dir.parent().filter(|p| !p.is_root());
                    missing.push(dir);
                }
            }
        }
        self.implicit_left = self.implicit_left.saturating_sub(cost);
        for dir in missing.into_iter().rev() {
            self.link_child(&dir, Node::implicit_dir());
        }
        if let Some(existing) = self.nodes.get(&path) {
            if existing.kind == Kind::Dir && node.kind != Kind::Dir {
                return false;
            }
            self.nodes.insert(path, node);
            return true;
        }
        self.link_child(&path, node);
        true
    }

    fn link_child(&mut self, path: &VPath, node: Node) {
        let parent = path.parent().unwrap_or_default();
        let name = path.name().unwrap_or_default().to_vec();
        self.children.entry(parent).or_default().push(name);
        self.nodes.insert(path.clone(), node);
    }
}

fn note_first(first: &mut HashMap<VPath, usize>, name: &[u8], at: usize) {
    let mut up = sanitize(name);
    while let Some(path) = up.filter(|p| !p.is_root() && !first.contains_key(p)) {
        up = path.parent();
        first.insert(path, at);
    }
}

struct CacheFile {
    path: PathBuf,
    file: Arc<File>,
}

impl Drop for CacheFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

struct Whole {
    file: Arc<File>,
    _copy: Option<CacheFile>,
}

impl Whole {
    fn reader(&self) -> FileReader {
        FileReader {
            file: Arc::clone(&self.file),
            at: 0,
        }
    }
}

struct FileReader {
    file: Arc<File>,
    at: u64,
}

impl Read for FileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_at(buf, self.at)?;
        self.at = self.at.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for FileReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let next = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.file.metadata()?.len().checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = next.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}

const CACHE_PREFIX: &[u8] = b"archive-";

static CACHE_TURN: Mutex<()> = Mutex::new(());

pub(crate) fn cache_turn() -> std::sync::MutexGuard<'static, ()> {
    CACHE_TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn is_held(path: &Path) -> bool {
    File::open(path).is_ok_and(|f| f.try_lock().is_err())
}

fn sweep_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().as_encoded_bytes().starts_with(CACHE_PREFIX) {
            continue;
        }
        let path = entry.path();
        if !is_held(&path) {
            std::fs::remove_file(&path).ok();
        }
    }
}

fn claim_cache_file(dir: &Path) -> Result<CacheFile> {
    let _turn = cache_turn();
    let name = unique_name("archive");
    let staging = dir.join(format!(".{name}"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&staging)?;
    let claimed = file
        .try_lock()
        .map_err(io::Error::from)
        .and_then(|()| std::fs::rename(&staging, dir.join(&name)));
    if let Err(e) = claimed {
        std::fs::remove_file(&staging).ok();
        return Err(e.into());
    }
    Ok(CacheFile {
        path: dir.join(name),
        file: Arc::new(file),
    })
}

struct Inner {
    format: ArchiveFormat,
    password: Option<Password>,
    index: Index,
    blocks: Option<Arc<BlockSource>>,
    whole: Option<Whole>,
    cache_dir: PathBuf,
    room: Room,
    spill: Mutex<Option<tarfmt::Spill>>,
    solid: Mutex<Option<sevenz::Solid>>,
}

#[allow(clippy::needless_pass_by_value)]
fn join_err(err: tokio::task::JoinError) -> Error {
    Error::new(ErrorKind::Internal, format!("archive worker failed: {err}"))
}

fn read_only<T>() -> Result<T> {
    Err(Error::new(
        ErrorKind::ReadOnlyFilesystem,
        "archives are read-only",
    ))
}

static UNIQUE: AtomicU64 = AtomicU64::new(0);

fn unique_name(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    )
}

impl Inner {
    fn whole_file(&self) -> Result<FileReader> {
        self.whole
            .as_ref()
            .map(Whole::reader)
            .ok_or_else(|| Error::new(ErrorKind::Internal, "archive has no file"))
    }

    fn block_source(&self) -> Result<&Arc<BlockSource>> {
        self.blocks
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Internal, "archive has no block source"))
    }

    #[allow(clippy::significant_drop_tightening)]
    fn copy_node(&self, node: &Node, out: &mut dyn Write, stop: &AtomicBool) -> Result<()> {
        let out = &mut StopWriter::new(out, stop);
        match &node.loc {
            Loc::Implicit => Err(Error::kind(ErrorKind::IsADirectory)),
            Loc::Zip(z) => {
                let mut r = zipdir::open_entry(self.block_source()?, z, self.password.as_ref())?;
                io::copy(&mut r, out).map_err(from_io)?;
                Ok(())
            }
            Loc::TarAt(offset) => {
                let mut r = self.block_source()?.reader();
                r.seek(SeekFrom::Start(*offset)).map_err(from_io)?;
                r.take_out(node.size);
                let copied = io::copy(&mut r.take(node.size), out).map_err(from_io)?;
                if copied == node.size {
                    Ok(())
                } else {
                    Err(Error::new(ErrorKind::ProtocolError, "tar entry is truncated"))
                }
            }
            Loc::TarStream(offset) => {
                if self.copy_streamed(*offset, node.size, out, stop)? == node.size {
                    Ok(())
                } else {
                    Err(Error::new(ErrorKind::ProtocolError, "tar entry is truncated"))
                }
            }
            Loc::TarSparse => Err(Error::new(ErrorKind::UnknownPacking, "sparse file in a tar")),
            Loc::SevenZ(name) => {
                let mut solid = self
                    .solid
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let solid = match solid.as_mut() {
                    Some(open) => open,
                    None => solid.insert(sevenz::Solid::open(self.whole_file()?, self.password.as_ref())?),
                };
                let how = sevenz::Unpacking {
                    dir: &self.cache_dir,
                    room: &self.room,
                    password: self.password.as_ref(),
                    stop,
                };
                solid.copy(name, out, || self.whole_file(), &how)
            }
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn copy_streamed(&self, offset: u64, size: u64, out: &mut dyn Write, stop: &AtomicBool) -> Result<u64> {
        let open = || -> Result<Box<dyn Read + Send>> {
            let comp = match self.format {
                ArchiveFormat::Tar(c) | ArchiveFormat::Single(c) => c,
                _ => Compression::None,
            };
            tarfmt::decoder(comp, io::BufReader::new(self.whole_file()?)).map_err(from_io)
        };
        let (file, at) = {
            let mut spill = self
                .spill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let spill = match spill.as_mut() {
                Some(open) => open,
                None => spill.insert(tarfmt::Spill::new(
                    open()?,
                    &self.cache_dir,
                    &self.room,
                    tarfmt::SPILL_CAP,
                )?),
            };
            match spill.keep(offset, size, open, stop)? {
                Some(kept) => kept,
                None => return spill.copy(offset, size, out, open, stop),
            }
        };
        io::copy(&mut FileRange::new(file, at, size), out).map_err(from_io)
    }

    fn node(&self, path: &VPath) -> Result<&Node> {
        self.index
            .nodes
            .get(path)
            .ok_or_else(|| Error::kind(ErrorKind::NotFound))
    }

    fn resolve(&self, path: &VPath, follow: bool, stop: &AtomicBool) -> Result<(VPath, &Node)> {
        let mut rest: VecDeque<Vec<u8>> = path.components().map(<[u8]>::to_vec).collect();
        let mut cur = VPath::root();
        let mut hops = 0_usize;
        while let Some(name) = rest.pop_front() {
            let next = cur.join(&name)?;
            let node = self.node(&next)?;
            if node.kind != Kind::Symlink || (rest.is_empty() && !follow) {
                cur = next;
                continue;
            }
            hops = hops.saturating_add(1);
            if hops > MAX_HOPS {
                return Err(Error::new(
                    ErrorKind::InvalidArgument,
                    "too many levels of symbolic links",
                ));
            }
            let target = self.link_bytes(node, stop)?;
            let resolved = resolve_link(&cur, &target).ok_or_else(|| Error::kind(ErrorKind::NotFound))?;
            let mut next_rest: VecDeque<Vec<u8>> = resolved.components().map(<[u8]>::to_vec).collect();
            next_rest.append(&mut rest);
            rest = next_rest;
            cur = VPath::root();
        }
        let node = self.node(&cur)?;
        Ok((cur, node))
    }

    fn link_bytes(&self, node: &Node, stop: &AtomicBool) -> Result<Vec<u8>> {
        if let Some(l) = &node.link {
            return Ok(l.clone());
        }
        if node.size > MAX_LINK {
            return Err(Error::new(ErrorKind::ProtocolError, "symlink target too long"));
        }
        let mut buf = Vec::new();
        self.copy_node(node, &mut buf, stop)?;
        Ok(buf)
    }

    fn link_target(&self, node: &Node, stop: &AtomicBool) -> Option<Vec<u8>> {
        match (&node.link, &node.loc) {
            (Some(link), _) => Some(link.clone()),
            (None, Loc::Zip(_)) => self.link_bytes(node, stop).ok(),
            (None, _) => None,
        }
    }

    fn make_entry(&self, path: &VPath, node: &Node, stop: &AtomicBool) -> Entry {
        let mut e = Entry::new(path.name().unwrap_or_default(), node.kind);
        e.size = (node.kind != Kind::Dir).then_some(node.size);
        e.modified = node.mtime;
        e.mode = node.mode;
        if node.kind == Kind::Symlink {
            let target = self
                .link_target(node, stop)
                .and_then(|l| resolve_link(&path.parent().unwrap_or_default(), &l))
                .and_then(|t| self.index.nodes.get(&t));
            if let Some(t) = target {
                e.target_kind = t.kind;
            } else {
                e.target_kind = Kind::Unknown;
                e.flags |= EntryFlags::TARGET_UNKNOWN;
            }
        }
        e
    }
}

pub struct ArchiveProvider {
    inner: Arc<Inner>,
    inside_locked: bool,
}

crate::opaque_debug!(ArchiveProvider);

impl ArchiveProvider {
    pub async fn open(
        source: Arc<dyn Provider>,
        path: VPath,
        cache_dir: PathBuf,
        room: Room,
        password: Option<Password>,
    ) -> Result<Self> {
        let handle: Arc<dyn ReadHandle> = Arc::from(source.open_read(&path, Lane::Interactive).await?);
        let head = read_block(handle.as_ref(), 0, BLOCK.to_usize()).await?;
        let format = detect_format(&head, path.name().unwrap_or_default())
            .ok_or_else(|| Error::new(ErrorKind::Unsupported, "not a supported archive"))?;
        let inner = match format {
            ArchiveFormat::Zip | ArchiveFormat::Tar(Compression::None) => {
                let size = match handle.size() {
                    Some(s) => s,
                    None => source
                        .stat(&path, true, Lane::Interactive)
                        .await?
                        .size
                        .unwrap_or(0),
                };
                let src = BlockSource::new(handle, tokio::runtime::Handle::current(), size, Some(head));
                index_ranged(format, src, cache_dir, room, password).await?
            }
            _ => {
                let whole = if let Some(fd) = source.open_local(&path).await? {
                    Whole {
                        file: Arc::new(File::from(fd)),
                        _copy: None,
                    }
                } else {
                    if format == ArchiveFormat::SevenZ {
                        unlock_remote(handle, head, password.clone()).await?;
                    }
                    let copy = download_to_cache(source.as_ref(), &path, &cache_dir, &room).await?;
                    Whole {
                        file: Arc::clone(&copy.file),
                        _copy: Some(copy),
                    }
                };
                let name = path.name().unwrap_or_default().to_vec();
                index_whole(format, whole, cache_dir, room, password, name).await?
            }
        };
        Ok(Self {
            inner: Arc::new(inner),
            inside_locked: source.opened_with_password(),
        })
    }

    #[must_use]
    pub fn format(&self) -> ArchiveFormat {
        self.inner.format
    }

    #[must_use]
    pub fn locked(&self) -> bool {
        self.inner.password.is_some()
    }

    #[must_use]
    pub fn skipped_entries(&self) -> usize {
        self.inner.index.skipped
    }

    #[must_use]
    pub fn skipped_names(&self) -> &[Vec<u8>] {
        &self.inner.index.skipped_names
    }

    #[must_use]
    pub fn source_reads(&self) -> u64 {
        self.inner.blocks.as_ref().map_or(0, |b| b.read_count())
    }

    #[must_use]
    pub fn entries(&self) -> Vec<ArchiveEntry> {
        self.inner
            .index
            .nodes
            .iter()
            .filter(|(p, _)| !p.is_root())
            .map(|(p, n)| ArchiveEntry {
                path: p.clone(),
                kind: n.kind,
                size: n.size,
            })
            .collect()
    }

    async fn resolve(&self, path: &VPath, follow: bool) -> Result<(VPath, Node)> {
        let path = path.clone();
        self.run(move |inner, stop| {
            inner
                .resolve(&path, follow, stop)
                .map(|(resolved, node)| (resolved, node.clone()))
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Inner, &AtomicBool) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let inner = Arc::clone(&self.inner);
        let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
        let flag = Arc::clone(&stop.0);
        let res = tokio::task::spawn_blocking(move || f(&inner, &flag)).await;
        drop(stop);
        res.map_err(join_err)?
    }
}

async fn read_block(handle: &dyn ReadHandle, offset: u64, want: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    while data.len() < want {
        let chunk = handle
            .read_at(
                offset.saturating_add(data.len() as u64),
                want.saturating_sub(data.len()),
            )
            .await?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

async fn unlock_remote(handle: Arc<dyn ReadHandle>, head: Vec<u8>, password: Option<Password>) -> Result<()> {
    let Some(size) = handle.size() else {
        return Ok(());
    };
    let src = BlockSource::new(handle, tokio::runtime::Handle::current(), size, Some(head));
    tokio::task::spawn_blocking(move || {
        sevenz::unlock(src.reader(), password.as_ref(), tarfmt::MAX_ENTRIES).map(drop)
    })
    .await
    .map_err(join_err)?
}

async fn index_ranged(
    format: ArchiveFormat,
    src: Arc<BlockSource>,
    cache_dir: PathBuf,
    room: Room,
    password: Option<Password>,
) -> Result<Inner> {
    let reader_src = Arc::clone(&src);
    let (raw, password) = tokio::task::spawn_blocking(move || -> Result<_> {
        match format {
            ArchiveFormat::Zip => {
                let raw = zipdir::read_entries(&mut reader_src.reader(), tarfmt::MAX_ENTRIES)?;
                let locked = zipdir::check_password(&reader_src, &raw, password.as_ref())?;
                Ok((raw, password.filter(|_| locked)))
            }
            _ => Ok((
                tarfmt::index_seek(reader_src.reader(), tarfmt::MAX_ENTRIES)?,
                None,
            )),
        }
    })
    .await
    .map_err(join_err)??;
    Ok(Inner {
        format,
        password,
        index: Index::build(raw),
        blocks: Some(src),
        whole: None,
        cache_dir,
        room,
        spill: Mutex::new(None),
        solid: Mutex::new(None),
    })
}

fn index_file(
    format: ArchiveFormat,
    file: impl Read + Seek + Send,
    name: &[u8],
    password: Option<Password>,
    stop: &Arc<AtomicBool>,
) -> Result<(Vec<RawEntry>, Option<Password>)> {
    let decoded = |comp, file| -> Result<_> {
        let inner = tarfmt::decoder(comp, io::BufReader::new(file))?;
        Ok(tarfmt::Stoppable::new(inner, Arc::clone(stop)))
    };
    match format {
        ArchiveFormat::Tar(comp) => Ok((
            tarfmt::index_stream(decoded(comp, file)?, tarfmt::MAX_ENTRIES)?,
            None,
        )),
        ArchiveFormat::Single(comp) => Ok((
            vec![tarfmt::index_single(decoded(comp, file)?, single_name(name))?],
            None,
        )),
        _ => {
            let (raw, locked) = sevenz::index(file, password.as_ref(), tarfmt::MAX_ENTRIES, stop)?;
            Ok((raw, password.filter(|_| locked)))
        }
    }
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

async fn index_whole(
    format: ArchiveFormat,
    whole: Whole,
    cache_dir: PathBuf,
    room: Room,
    password: Option<Password>,
    name: Vec<u8>,
) -> Result<Inner> {
    let file = whole.reader();
    let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
    let flag = Arc::clone(&stop.0);
    let (raw, password) = tokio::task::spawn_blocking(move || -> Result<_> {
        index_file(format, file, &name, password, &flag)
    })
    .await
    .map_err(join_err)??;
    Ok(Inner {
        format,
        password,
        index: Index::build(raw),
        blocks: None,
        whole: Some(whole),
        cache_dir,
        room,
        spill: Mutex::new(None),
        solid: Mutex::new(None),
    })
}

async fn download_to_cache(
    source: &dyn Provider,
    path: &VPath,
    dir: &Path,
    room: &Room,
) -> Result<CacheFile> {
    tokio::fs::create_dir_all(dir).await?;
    let handle = source.open_read(path, Lane::Bulk).await?;
    let owned = dir.to_path_buf();
    let guard = tokio::task::spawn_blocking(move || {
        sweep_stale(&owned);
        claim_cache_file(&owned)
    })
    .await
    .map_err(join_err)??;
    let file = Arc::clone(&guard.file);
    let need = handle.size().unwrap_or(0);
    let (f, r) = (Arc::clone(&file), room.clone());
    let mut meter = tokio::task::spawn_blocking(move || r.ensure(f.as_fd(), need).map(|()| r.meter()))
        .await
        .map_err(join_err)??;
    let mut offset = 0u64;
    loop {
        let chunk = handle.read_at(offset, 1 << 20).await?;
        if chunk.is_empty() {
            return Ok(guard);
        }
        offset = offset.saturating_add(chunk.len() as u64);
        let f = Arc::clone(&file);
        let at = offset.saturating_sub(chunk.len() as u64);
        meter = tokio::task::spawn_blocking(move || -> Result<Meter> {
            meter.before_write(f.as_fd(), chunk.len() as u64)?;
            f.write_all_at(&chunk, at)?;
            Ok(meter)
        })
        .await
        .map_err(join_err)??;
    }
}

struct SinkWriter<W: Write> {
    inner: W,
    skip: u64,
    written: u64,
    reported: u64,
    total: u64,
    progress: ProgressSink,
}

impl<W: Write> SinkWriter<W> {
    fn new(inner: W, skip: u64, total: u64, progress: ProgressSink) -> Self {
        Self {
            inner,
            skip,
            written: skip,
            reported: skip,
            total,
            progress,
        }
    }

    fn finish(mut self) -> io::Result<()> {
        self.inner.flush()?;
        (self.progress)(self.written, Some(self.total));
        Ok(())
    }
}

impl<W: Write> Write for SinkWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let drop_now = usize::try_from(self.skip).unwrap_or(usize::MAX).min(buf.len());
        self.skip = self.skip.saturating_sub(drop_now as u64);
        let keep = buf.get(drop_now..).unwrap_or_default();
        if !keep.is_empty() {
            self.inner.write_all(keep)?;
            self.written = self.written.saturating_add(keep.len() as u64);
            if self.written.saturating_sub(self.reported) >= 64 * 1024 {
                self.reported = self.written;
                (self.progress)(self.written, Some(self.total));
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn canceled() -> io::Error {
    io::Error::other(Error::kind(ErrorKind::Canceled))
}

pub(crate) struct StopWriter<'a, W: Write + ?Sized> {
    out: &'a mut W,
    stop: &'a AtomicBool,
}

impl<'a, W: Write + ?Sized> StopWriter<'a, W> {
    pub(crate) fn new(out: &'a mut W, stop: &'a AtomicBool) -> Self {
        StopWriter { out, stop }
    }
}

impl<W: Write + ?Sized> Write for StopWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(canceled());
        }
        self.out.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

struct CapWriter {
    buf: Vec<u8>,
    cap: u64,
}

impl Write for CapWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if (self.buf.len() as u64).saturating_add(data.len() as u64) > self.cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "entry larger than its declared size",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct DigestWriter(Sha256);

impl Write for DigestWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.update(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct MemoryHandle(Vec<u8>);

#[async_trait]
impl ReadHandle for MemoryHandle {
    fn size(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.0.len());
        let end = start.saturating_add(max).min(self.0.len());
        Ok(self.0[start..end].to_vec())
    }
}

struct TempFileHandle {
    file: Arc<File>,
    size: u64,
}

#[async_trait]
impl ReadHandle for TempFileHandle {
    fn size(&self) -> Option<u64> {
        Some(self.size)
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let file = Arc::clone(&self.file);
        let want = max.min(1 << 20);
        tokio::task::spawn_blocking(move || {
            let mut buf = vec![0u8; want];
            let n = file.read_at(&mut buf, offset)?;
            buf.truncate(n);
            Ok(buf)
        })
        .await
        .map_err(join_err)?
    }
}

struct FileRange {
    file: Arc<File>,
    at: u64,
    left: u64,
}

impl FileRange {
    fn new(file: Arc<File>, at: u64, len: u64) -> Self {
        Self { file, at, left: len }
    }
}

impl Read for FileRange {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = usize::try_from(self.left).unwrap_or(usize::MAX).min(buf.len());
        if want == 0 {
            return Ok(0);
        }
        let n = self
            .file
            .read_at(buf.get_mut(..want).unwrap_or_default(), self.at)?;
        self.at = self.at.saturating_add(n as u64);
        self.left = self.left.saturating_sub(n as u64);
        Ok(n)
    }
}

fn extract_to_temp(inner: &Inner, node: &Node, stop: &AtomicBool) -> Result<File> {
    std::fs::create_dir_all(&inner.cache_dir)?;
    let file = {
        let _turn = cache_turn();
        let path = inner.cache_dir.join(unique_name("entry"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        std::fs::remove_file(&path)?;
        file
    };
    let mut writer = io::BufWriter::new(inner.room.guard(&file, node.size)?);
    inner.copy_node(node, &mut writer, stop)?;
    writer.flush().map_err(from_io)?;
    drop(writer);
    Ok(file)
}

#[async_trait]
impl Provider for ArchiveProvider {
    fn capabilities(&self) -> Capabilities {
        Capabilities::with(&[cap::READ_ONLY, cap::RANDOM_READ])
    }

    fn left_out(&self) -> Vec<Vec<u8>> {
        self.skipped_names().to_vec()
    }

    fn lists_in_reading_order(&self) -> bool {
        true
    }

    fn opened_with_password(&self) -> bool {
        self.locked() || self.inside_locked
    }

    async fn list(&self, dir: &VPath, _lane: Lane, out: mpsc::Sender<Vec<Entry>>) -> Result<()> {
        let dir = dir.clone();
        self.run(move |inner, stop| {
            let (resolved, node) = inner.resolve(&dir, true, stop)?;
            if node.kind != Kind::Dir {
                return Err(Error::kind(ErrorKind::NotADirectory));
            }
            let names = inner.index.children.get(&resolved).cloned().unwrap_or_default();
            for chunk in names.chunks(LIST_BATCH) {
                let mut batch = Vec::with_capacity(chunk.len());
                for name in chunk {
                    let path = resolved.join(name)?;
                    batch.push(inner.make_entry(&path, inner.node(&path)?, stop));
                }
                out.blocking_send(batch)
                    .map_err(|_cause| Error::kind(ErrorKind::Canceled))?;
            }
            Ok(())
        })
        .await
    }

    async fn stat(&self, path: &VPath, follow: bool, _lane: Lane) -> Result<Entry> {
        let path = path.clone();
        self.run(move |inner, stop| {
            let (resolved, node) = inner.resolve(&path, follow, stop)?;
            let mut entry = inner.make_entry(&resolved, node, stop);
            if follow {
                entry.name = path.name().unwrap_or_default().to_vec();
            }
            Ok(entry)
        })
        .await
    }

    async fn read_link(&self, path: &VPath) -> Result<Vec<u8>> {
        let (_, node) = self.resolve(path, false).await?;
        if node.kind != Kind::Symlink {
            return Err(Error::new(ErrorKind::InvalidArgument, "not a symbolic link"));
        }
        self.run(move |inner, stop| inner.link_bytes(&node, stop)).await
    }

    async fn make_dir(&self, _path: &VPath, _exclusive: bool) -> Result<()> {
        read_only()
    }

    async fn make_file(&self, _path: &VPath) -> Result<()> {
        read_only()
    }

    async fn remove_file(&self, _path: &VPath) -> Result<()> {
        read_only()
    }

    async fn remove_dir(&self, _path: &VPath) -> Result<()> {
        read_only()
    }

    async fn rename(&self, _from: &VPath, _to: &VPath, _mode: RenameMode) -> Result<()> {
        read_only()
    }

    async fn set_attributes(&self, _path: &VPath, _changes: AttributeChanges) -> Result<()> {
        read_only()
    }

    async fn make_symlink(&self, _target: &[u8], _link: &VPath) -> Result<()> {
        read_only()
    }

    async fn make_hardlink(&self, _existing: &VPath, _new_path: &VPath) -> Result<()> {
        read_only()
    }

    async fn open_read(&self, path: &VPath, _lane: Lane) -> Result<Box<dyn ReadHandle>> {
        let (_, node) = self.resolve(path, true).await?;
        if node.kind == Kind::Dir {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        self.run(move |inner, stop| -> Result<Box<dyn ReadHandle>> {
            if node.size > MEMORY_LIMIT {
                let file = extract_to_temp(inner, &node, stop)?;
                let size = file.metadata()?.len(); // NOSONAR
                return Ok(Box::new(TempFileHandle {
                    file: Arc::new(file),
                    size,
                }));
            }
            let mut sink = CapWriter {
                buf: Vec::new(),
                cap: node.size,
            };
            inner.copy_node(&node, &mut sink, stop)?;
            Ok(Box::new(MemoryHandle(sink.buf)))
        })
        .await
    }

    async fn upload_from(
        &self,
        _src: OwnedFd,
        _dst: &VPath,
        _opts: WriteOptions,
        _progress: ProgressSink,
    ) -> Result<()> {
        read_only()
    }

    async fn download_into(
        &self,
        src: &VPath,
        dst: OwnedFd,
        opts: ReadOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        let (_, node) = self.resolve(src, true).await?;
        if node.kind == Kind::Dir {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        self.run(move |inner, stop| {
            let mut file = File::from(dst);
            if opts.offset > 0 {
                file.seek(SeekFrom::Start(opts.offset)).map_err(from_io)?;
            }
            let out = inner.room.guard(file, node.size.saturating_sub(opts.offset))?;
            let mut sink = SinkWriter::new(out, opts.offset, node.size, progress);
            inner.copy_node(&node, &mut sink, stop)?;
            sink.finish().map_err(from_io)
        })
        .await
    }

    async fn server_copy(
        &self,
        _from: &VPath,
        _to: &VPath,
        _opts: CopyOptions,
        _progress: ProgressSink,
    ) -> Result<()> {
        read_only()
    }

    async fn checksum(&self, path: &VPath, algorithm: &str) -> Result<Vec<u8>> {
        if !algorithm.eq_ignore_ascii_case("sha256") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("checksum {algorithm}"),
            ));
        }
        let (_, node) = self.resolve(path, true).await?;
        self.run(move |inner, stop| {
            let mut w = DigestWriter(Sha256::new());
            inner.copy_node(&node, &mut w, stop)?;
            Ok(w.0.finalize().to_vec())
        })
        .await
    }

    async fn space(&self, _dir: &VPath) -> Result<SpaceInfo> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "no space information for archives",
        ))
    }
}
