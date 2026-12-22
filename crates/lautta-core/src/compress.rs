// SPDX-License-Identifier: LGPL-2.1-or-later

mod zipstream;

use crate::entry::{Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::ops::plan::{children, hides_links, listing_print, repeats, Print};
use crate::password::Password;
use crate::provider::archive::ArchiveProvider;
use crate::provider::{no_progress, Lane, ProgressSink, Provider, ProviderResolver};
use crate::room::Room;
use crate::uri::{LocationId, Uri};
use crate::vpath::{validate_name, VPath};
use std::io::{self, Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::mpsc;

const CHUNK: usize = 256 * 1024;
const QUEUE: usize = 8;
const SPOOL_LIMIT: u64 = 64 * 1024 * 1024;
const WRITER_GONE: &str = "archive writer stopped";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    SevenZ,
    TarXz,
    TarGz,
}

impl ArchiveKind {
    fn needs_size(self) -> bool {
        matches!(self, ArchiveKind::TarXz | ArchiveKind::TarGz)
    }

    pub fn takes_password(self) -> bool {
        matches!(self, ArchiveKind::Zip | ArchiveKind::SevenZ)
    }
}

pub trait Sink: Write + Send + 'static {
    fn into_file(self) -> std::result::Result<std::fs::File, Self>
    where
        Self: Sized,
    {
        Err(self)
    }
}

impl Sink for std::fs::File {
    fn into_file(mut self) -> std::result::Result<std::fs::File, Self> {
        match io::Seek::stream_position(&mut self) {
            Ok(_) => Ok(self),
            Err(_) => Err(self),
        }
    }
}

#[derive(Clone)]
pub struct CompressOptions {
    pub kind: ArchiveKind,
    pub level: u32,
    pub total_hint: Option<u64>,
    pub spool_dir: Option<std::path::PathBuf>,
    pub room: Room,
    pub progress: ProgressSink,
    pub cancel: Arc<AtomicBool>,
    pub password: Option<Password>,
    pub writing: Vec<Vec<u8>>,
}

impl CompressOptions {
    pub fn new(kind: ArchiveKind) -> CompressOptions {
        CompressOptions {
            kind,
            level: 6,
            total_hint: None,
            spool_dir: None,
            room: Room::default(),
            password: None,
            writing: Vec::new(),
            progress: no_progress(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompressStats {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub skipped: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct EntryMeta {
    pub path: Vec<u8>,
    pub kind: Kind,
    pub size: Option<u64>,
    pub mtime: Option<SystemTime>,
    pub mode: Option<u32>,
    pub link: Option<Vec<u8>>,
}

enum Msg {
    Entry(EntryMeta),
    Data(Vec<u8>),
    EndData,
    Finish,
}

struct ChunkReader<'a> {
    rx: &'a mut mpsc::Receiver<Msg>,
    buf: Vec<u8>,
    pos: usize,
    done: bool,
}

impl Read for ChunkReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.pos < self.buf.len() {
                let n = (self.buf.len() - self.pos).min(out.len());
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            if self.done {
                return Ok(0);
            }
            match self.rx.blocking_recv() {
                Some(Msg::Data(v)) => {
                    self.buf = v;
                    self.pos = 0;
                }
                Some(Msg::EndData) => self.done = true,
                _ => return Err(io::Error::other("compression aborted")),
            }
        }
    }
}

pub(crate) trait MemberWriter: Send {
    fn member(&mut self, meta: &EntryMeta, data: &mut dyn Read) -> io::Result<()>;
    fn finish(self: Box<Self>) -> io::Result<()>;
}

struct Tar<E: Write> {
    builder: tar::Builder<E>,
    close: fn(E) -> io::Result<()>,
}

fn tar_header(meta: &EntryMeta, kind: tar::EntryType, size: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_size(size);
    h.set_mode(meta.mode.unwrap_or(0o644) & 0o7777);
    let secs = meta
        .mtime
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    h.set_mtime(secs);
    h
}

impl<E: Write + Send> MemberWriter for Tar<E> {
    fn member(&mut self, meta: &EntryMeta, data: &mut dyn Read) -> io::Result<()> {
        let path = Path::new(std::ffi::OsStr::from_bytes(&meta.path));
        match meta.kind {
            Kind::Dir => {
                let mut h = tar_header(meta, tar::EntryType::Directory, 0);
                h.set_mode(meta.mode.unwrap_or(0o755) & 0o7777);
                self.builder.append_data(&mut h, path, io::empty())
            }
            Kind::Symlink => {
                let target = meta.link.as_deref().unwrap_or_default();
                let mut h = tar_header(meta, tar::EntryType::Symlink, 0);
                self.builder
                    .append_link(&mut h, path, Path::new(std::ffi::OsStr::from_bytes(target)))
            }
            _ => {
                let size = meta
                    .size
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "tar needs the size"))?;
                let mut h = tar_header(meta, tar::EntryType::Regular, size);
                self.builder.append_data(&mut h, path, data)
            }
        }
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        let inner = self.builder.into_inner()?;
        (self.close)(inner)
    }
}

const SEVENZ_UNIX_EXTENSION: u32 = 0x8000;
const SEVENZ_DIRECTORY: u32 = 0x10;
const SEVENZ_DICT_MAX: u32 = 8 * 1024 * 1024;
const SEVENZ_DICT_MIN: u32 = 64 * 1024;
const SEVENZ_KEY_ROUNDS_POWER: u8 = 19;

fn sevenz_dict(size: Option<u64>) -> u32 {
    match size {
        Some(n) => u32::try_from(n)
            .unwrap_or(u32::MAX)
            .checked_next_power_of_two()
            .unwrap_or(SEVENZ_DICT_MAX)
            .clamp(SEVENZ_DICT_MIN, SEVENZ_DICT_MAX),
        None => SEVENZ_DICT_MAX,
    }
}

fn sevenz_err(e: sevenz_rust2::Error) -> io::Error {
    let kind = match &e {
        sevenz_rust2::Error::Io(inner, _) => inner.kind(),
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, format!("7z: {e}"))
}

trait Spool: Read + Write + Seek + Send {}

impl<T: Read + Write + Seek + Send> Spool for T {}

struct SevenZ<W: Sink> {
    archive: sevenz_rust2::ArchiveWriter<Box<dyn Spool>>,
    level: u32,
    forward: Option<W>,
    aes: Option<sevenz_rust2::encoder_options::AesEncoderOptions>,
}

impl<W: Sink> SevenZ<W> {
    fn new(sink: W, level: u32, opts: &CompressOptions) -> io::Result<Self> {
        let (file, forward): (Box<dyn Spool>, _) = match sink.into_file() {
            Ok(file) => (Box::new(file), None),
            Err(sink) => {
                let dir = opts.spool_dir.clone().unwrap_or_else(std::env::temp_dir);
                std::fs::create_dir_all(&dir)?;
                let spool = opts
                    .room
                    .guard(tempfile::tempfile_in(dir)?, 0)
                    .map_err(|e| io::Error::new(io::ErrorKind::StorageFull, e))?;
                (Box::new(spool), Some(sink))
            }
        };
        let password = opts.password.as_ref();
        let archive = sevenz_rust2::ArchiveWriter::new(file).map_err(sevenz_err)?;
        let aes = password.map(|p| {
            let mut o = sevenz_rust2::encoder_options::AesEncoderOptions::new(p.as_str().into());
            o.num_cycles_power = SEVENZ_KEY_ROUNDS_POWER;
            o
        });
        Ok(SevenZ {
            archive,
            level,
            forward,
            aes,
        })
    }

    fn methods(
        &self,
        lzma: sevenz_rust2::encoder_options::Lzma2Options,
    ) -> io::Result<Vec<sevenz_rust2::EncoderConfiguration>> {
        let Some(base) = &self.aes else {
            return Ok(vec![lzma.into()]);
        };
        let mut aes = base.clone();
        getrandom::fill(&mut aes.iv).map_err(|e| io::Error::other(format!("no random IV: {e}")))?;
        Ok(vec![aes.into(), lzma.into()])
    }

    fn entry(meta: &EntryMeta) -> io::Result<sevenz_rust2::ArchiveEntry> {
        let name = std::str::from_utf8(&meta.path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "7z names must be UTF-8"))?;
        let (mut entry, unix_type, default_mode) = match meta.kind {
            Kind::Dir => (sevenz_rust2::ArchiveEntry::new_directory(name), 0o040_000, 0o755),
            Kind::Symlink => (sevenz_rust2::ArchiveEntry::new_file(name), 0o120_000, 0o777),
            _ => (sevenz_rust2::ArchiveEntry::new_file(name), 0o100_000, 0o644),
        };
        let mode = unix_type | (meta.mode.unwrap_or(default_mode) & 0o7777);
        entry.has_windows_attributes = true;
        entry.windows_attributes = (mode << 16)
            | SEVENZ_UNIX_EXTENSION
            | if meta.kind == Kind::Dir {
                SEVENZ_DIRECTORY
            } else {
                0
            };
        if let Some(t) = meta.mtime.and_then(|t| sevenz_rust2::NtTime::try_from(t).ok()) {
            entry.has_last_modified_date = true;
            entry.last_modified_date = t;
        }
        Ok(entry)
    }
}

impl<W: Sink> MemberWriter for SevenZ<W> {
    fn member(&mut self, meta: &EntryMeta, data: &mut dyn Read) -> io::Result<()> {
        let entry = Self::entry(meta)?;
        let mut options = sevenz_rust2::encoder_options::Lzma2Options::from_level(self.level);
        options.set_dictionary_size(sevenz_dict(meta.size));
        let methods = self.methods(options)?;
        self.archive.set_content_methods(methods);
        let pushed = match meta.kind {
            Kind::Dir => self.archive.push_archive_entry::<&[u8]>(entry, None),
            Kind::Symlink => {
                let target = meta.link.as_deref().unwrap_or_default();
                self.archive.push_archive_entry(entry, Some(target))
            }
            _ => self.archive.push_archive_entry(entry, Some(data)),
        };
        pushed.map(|_| ()).map_err(sevenz_err)
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        let mut file = self.archive.finish()?;
        match self.forward {
            Some(mut sink) => {
                io::Seek::seek(&mut file, io::SeekFrom::Start(0))?;
                io::copy(&mut file, &mut sink)?;
                sink.flush()
            }
            None => file.flush(),
        }
    }
}

fn new_writer<W: Sink>(opts: &CompressOptions, sink: W) -> io::Result<Box<dyn MemberWriter>> {
    let level = opts.level.min(9);
    Ok(match opts.kind {
        ArchiveKind::Zip => Box::new(zipstream::ZipStream::new(sink, level, opts.password.clone())),
        ArchiveKind::SevenZ => Box::new(SevenZ::new(sink, level, opts)?),
        ArchiveKind::TarXz => Box::new(Tar {
            builder: tar::Builder::new(lzma_rust2::XzWriter::new(
                sink,
                lzma_rust2::XzOptions::with_preset(level),
            )?),
            close: |e| e.finish()?.flush(),
        }),
        ArchiveKind::TarGz => Box::new(Tar {
            builder: tar::Builder::new(flate2::write::GzEncoder::new(
                sink,
                flate2::Compression::new(level),
            )),
            close: |e| e.finish()?.flush(),
        }),
    })
}

fn write_archive(mut rx: mpsc::Receiver<Msg>, mut writer: Box<dyn MemberWriter>) -> Result<()> {
    loop {
        match rx.blocking_recv() {
            Some(Msg::Entry(meta)) => {
                let mut data = ChunkReader {
                    rx: &mut rx,
                    buf: Vec::new(),
                    pos: 0,
                    done: meta.kind != Kind::File,
                };
                writer.member(&meta, &mut data)?;
                if !data.done {
                    return Err(Error::new(ErrorKind::Internal, "member data was not consumed"));
                }
            }
            Some(Msg::Finish) => return Ok(writer.finish()?),
            Some(_) => return Err(Error::new(ErrorKind::Internal, "unexpected message")),
            None => return Err(Error::kind(ErrorKind::Canceled)),
        }
    }
}

struct Walker<'a> {
    resolver: &'a dyn ProviderResolver,
    opts: &'a CompressOptions,
    tx: mpsc::Sender<Msg>,
    stats: CompressStats,
}

struct Item {
    provider: Arc<dyn Provider>,
    location: LocationId,
    path: VPath,
    name: Vec<u8>,
    entry: Entry,
    depth: usize,
}

struct Loops {
    hidden_links: bool,
    above: Vec<Print>,
    path: Vec<Print>,
}

impl Item {
    fn uri(&self) -> Uri {
        Uri::new(self.location.clone(), self.path.clone())
    }
}

fn writer_gone() -> Error {
    Error::new(ErrorKind::Io, WRITER_GONE)
}

impl Walker<'_> {
    async fn send(&self, msg: Msg) -> Result<()> {
        self.tx.send(msg).await.map_err(|_| writer_gone())
    }

    fn check_cancel(&self) -> Result<()> {
        if self.opts.cancel.load(Ordering::Relaxed) {
            Err(Error::kind(ErrorKind::Canceled))
        } else {
            Ok(())
        }
    }

    async fn add_source(&mut self, uri: &Uri, name: Vec<u8>) -> Result<()> {
        let provider = self.resolver.provider(&uri.location)?;
        let entry = provider
            .stat(&uri.path, false, Lane::Bulk)
            .await
            .map_err(|e| e.about(uri))?;
        let hidden_links = hides_links(provider.as_ref()).await;
        let mut loops = Loops {
            hidden_links,
            above: self
                .prints_above(provider.as_ref(), &uri.path, hidden_links)
                .await,
            path: Vec::new(),
        };
        let mut stack = vec![Item {
            provider,
            location: uri.location.clone(),
            path: uri.path.clone(),
            name,
            entry,
            depth: 0,
        }];
        while let Some(item) = stack.pop() {
            self.check_cancel()?;
            match item.entry.kind {
                Kind::Dir => self.add_dir(item, &mut stack, &mut loops).await?,
                Kind::File => self.add_file(item).await?,
                Kind::Symlink => self.add_link(&item).await?,
                _ => self.stats.skipped += 1,
            }
        }
        Ok(())
    }

    fn print(&self, listing: &[Entry], hidden_links: bool) -> Print {
        if !hidden_links {
            return None;
        }
        let before: Vec<Entry> = listing
            .iter()
            .filter(|e| !self.opts.writing.contains(&e.name))
            .cloned()
            .collect();
        listing_print(&before, true)
    }

    async fn prints_above(&self, provider: &dyn Provider, path: &VPath, hidden_links: bool) -> Vec<Print> {
        let mut out = Vec::new();
        if !hidden_links {
            return out;
        }
        for dir in path.ancestors() {
            if let Ok(listing) = children(provider, &dir).await {
                out.push(self.print(&listing, true));
            }
        }
        out
    }

    fn meta(item: &Item) -> EntryMeta {
        EntryMeta {
            path: item.name.clone(),
            kind: item.entry.kind,
            size: item.entry.size,
            mtime: item.entry.modified,
            mode: item.entry.mode,
            link: None,
        }
    }

    async fn add_dir(&mut self, item: Item, stack: &mut Vec<Item>, loops: &mut Loops) -> Result<()> {
        loops.path.truncate(item.depth);
        let children = children(item.provider.as_ref(), &item.path)
            .await
            .map_err(|e| e.about(&item.uri()))?;
        let print = self.print(&children, loops.hidden_links);
        if repeats(print, &loops.path) || repeats(print, &loops.above) {
            self.stats.skipped += 1;
            return Ok(());
        }
        loops.path.push(print);
        self.send(Msg::Entry(Self::meta(&item))).await?;
        self.stats.dirs += 1;
        for child in children.into_iter().rev() {
            validate_name(&child.name)?;
            let mut name = item.name.clone();
            name.push(b'/');
            name.extend_from_slice(&child.name);
            stack.push(Item {
                provider: Arc::clone(&item.provider),
                location: item.location.clone(),
                path: item.path.join(&child.name)?,
                name,
                entry: child,
                depth: item.depth + 1,
            });
        }
        Ok(())
    }

    async fn add_link(&mut self, item: &Item) -> Result<()> {
        let mut meta = Self::meta(item);
        meta.size = None;
        meta.link = Some(
            item.provider
                .read_link(&item.path)
                .await
                .map_err(|e| e.about(&item.uri()))?,
        );
        self.send(Msg::Entry(meta)).await?;
        self.stats.symlinks += 1;
        Ok(())
    }

    async fn add_file(&mut self, mut item: Item) -> Result<()> {
        let at = item.uri();
        if item.depth != 0 {
            item.entry = item
                .provider
                .stat(&item.path, false, Lane::Bulk)
                .await
                .map_err(|e| e.about(&at))?;
        }
        let id = item.provider.file_id(&item.path).await;
        let changed = || Error::kind(ErrorKind::SourceChanged).about(&at);
        if item.entry.kind != Kind::File {
            return Err(changed());
        }
        let handle = item
            .provider
            .open_read(&item.path, Lane::Bulk)
            .await
            .map_err(|e| e.about(&at))?;
        let mut meta = Self::meta(&item);
        meta.size = item.entry.size.or_else(|| handle.size());
        let mut spool = None;
        if meta.size.is_none() && self.opts.kind.needs_size() {
            let data = crate::provider::read_all(handle.as_ref(), SPOOL_LIMIT + 1)
                .await
                .map_err(|e| e.about(&at))?;
            if data.len() as u64 > SPOOL_LIMIT {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "file of unknown size is too large for tar",
                ));
            }
            meta.size = Some(data.len() as u64);
            spool = Some(data);
        }
        let size = meta.size;
        self.send(Msg::Entry(meta)).await?;
        match spool {
            Some(data) => self.send_data(data).await?,
            None => self.stream_file(handle.as_ref(), size, &at).await?,
        }
        let after = item
            .provider
            .stat(&item.path, false, Lane::Bulk)
            .await
            .map_err(|e| e.about(&at))?;
        let version = |e: &Entry| (e.kind, e.size, e.modified, e.etag.clone());
        if version(&after) != version(&item.entry) || item.provider.file_id(&item.path).await != id {
            return Err(changed());
        }
        self.send(Msg::EndData).await?;
        self.stats.files += 1;
        Ok(())
    }

    async fn send_data(&mut self, data: Vec<u8>) -> Result<()> {
        self.stats.bytes += data.len() as u64;
        (self.opts.progress)(self.stats.bytes, self.opts.total_hint);
        self.send(Msg::Data(data)).await
    }

    async fn stream_file(
        &mut self,
        handle: &dyn crate::provider::ReadHandle,
        size: Option<u64>,
        at: &Uri,
    ) -> Result<()> {
        let mut offset = 0u64;
        loop {
            self.check_cancel()?;
            let want = size.map_or(CHUNK as u64, |s| (s - offset).min(CHUNK as u64));
            if want == 0 {
                return Ok(());
            }
            let mut chunk = handle
                .read_at(offset, usize::try_from(want).unwrap_or(CHUNK))
                .await
                .map_err(|e| e.about(at))?;
            if chunk.is_empty() {
                return match size {
                    Some(_) => Err(Error::new(ErrorKind::Io, "file changed while compressing").about(at)),
                    None => Ok(()),
                };
            }
            chunk.truncate(usize::try_from(want).unwrap_or(CHUNK));
            offset += chunk.len() as u64;
            self.send_data(chunk).await?;
        }
    }
}

fn source_name(uri: &Uri) -> Result<Vec<u8>> {
    match uri.path.name() {
        Some(n) => Ok(n.to_vec()),
        None => Err(Error::new(
            ErrorKind::InvalidArgument,
            "cannot compress a location root",
        )),
    }
}

fn top_level_names(sources: &[Uri]) -> Result<Vec<Vec<u8>>> {
    let mut seen = std::collections::HashSet::new();
    let mut names = Vec::with_capacity(sources.len());
    for uri in sources {
        let name = source_name(uri)?;
        if !seen.insert(name.clone()) {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!(
                    "two items named {} in the selection",
                    String::from_utf8_lossy(&name)
                ),
            ));
        }
        names.push(name);
    }
    Ok(names)
}

async fn walk(
    resolver: &dyn ProviderResolver,
    sources: &[Uri],
    names: Vec<Vec<u8>>,
    opts: &CompressOptions,
    tx: mpsc::Sender<Msg>,
) -> Result<CompressStats> {
    let mut walker = Walker {
        resolver,
        opts,
        tx,
        stats: CompressStats::default(),
    };
    for (uri, name) in sources.iter().zip(names) {
        walker.add_source(uri, name).await?;
    }
    walker.send(Msg::Finish).await?;
    Ok(walker.stats)
}

pub async fn compress<W: Sink>(
    resolver: &dyn ProviderResolver,
    sources: &[Uri],
    sink: W,
    opts: &CompressOptions,
) -> Result<CompressStats> {
    if sources.is_empty() {
        return Err(Error::new(ErrorKind::InvalidArgument, "nothing to compress"));
    }
    if opts.password.is_some() && !opts.kind.takes_password() {
        return Err(Error::new(
            ErrorKind::InvalidArgument,
            "tar files cannot have a password",
        ));
    }
    let names = top_level_names(sources)?;
    let (tx, rx) = mpsc::channel(QUEUE);
    let writer = {
        let opts = opts.clone();
        tokio::task::spawn_blocking(move || new_writer(&opts, sink))
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, format!("archive writer failed: {e}")))??
    };
    let thread = tokio::task::spawn_blocking(move || write_archive(rx, writer));
    let walked = walk(resolver, sources, names, opts, tx).await;
    let written = thread
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, format!("archive writer failed: {e}")))?;
    match walked {
        Ok(stats) => written.map(|()| stats),
        Err(e) if e.message == WRITER_GONE => Err(written.err().unwrap_or(e)),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractItem {
    pub path: VPath,
    pub kind: Kind,
    pub size: u64,
}

pub fn extract_plan(archive: &ArchiveProvider, under: &VPath) -> Result<Vec<ExtractItem>> {
    let all = archive.entries();
    let Some(root) = all.iter().find(|e| &e.path == under) else {
        if under.is_root() {
            return Ok(plan(&all, under));
        }
        return Err(Error::kind(ErrorKind::NotFound));
    };
    if root.kind == Kind::Dir {
        return Ok(plan(&all, under));
    }
    let name = under.name().unwrap_or_default();
    Ok(vec![ExtractItem {
        path: VPath::root().join(name)?,
        kind: root.kind,
        size: root.size,
    }])
}

fn plan(all: &[crate::provider::archive::ArchiveEntry], under: &VPath) -> Vec<ExtractItem> {
    all.iter()
        .filter(|e| &e.path != under)
        .filter_map(|e| {
            e.path.strip_prefix(under).map(|rel| ExtractItem {
                path: rel,
                kind: e.kind,
                size: e.size,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
