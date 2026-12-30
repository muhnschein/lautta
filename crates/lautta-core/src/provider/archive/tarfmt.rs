// SPDX-License-Identifier: LGPL-2.1-or-later

use super::blocks::{from_io, is_bad_data, BlockReader};
use super::{Compression, Loc, RawEntry};
use crate::entry::Kind;
use crate::error::{Error, ErrorKind, Result};
use crate::room::{Meter, Room};
use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub const SPILL_CAP: u64 = 256 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 300_000;
#[allow(clippy::cast_possible_truncation)]
const XZ_MEMORY_KIB: u32 = (super::sevenz::DECODER_MEMORY / 1024) as u32;

#[allow(clippy::unnecessary_wraps)]
pub fn decoder<'a, R: Read + Send + 'a>(
    comp: Compression,
    input: R,
) -> io::Result<Box<dyn Read + Send + 'a>> {
    Ok(match comp {
        Compression::None => Box::new(input),
        Compression::Gzip => {
            use flate2::bufread::GzDecoder;
            Box::new(Members::new(input, GzDecoder::new, GzDecoder::into_inner))
        }
        Compression::Bzip2 => {
            use bzip2::bufread::BzDecoder;
            Box::new(Members::new(input, BzDecoder::new, BzDecoder::into_inner))
        }
        Compression::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(input, true, XZ_MEMORY_KIB)),
        Compression::Zstd => Box::new(super::zstdfmt::ZstdReader::new(input)),
    })
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct NotAPart(io::Error);

struct Members<R, D> {
    member: Option<D>,
    rest: Option<BufReader<R>>,
    unproven: bool,
    start: fn(BufReader<R>) -> D,
    finish: fn(D) -> BufReader<R>,
}

impl<R: Read, D> Members<R, D> {
    fn new(input: R, start: fn(BufReader<R>) -> D, finish: fn(D) -> BufReader<R>) -> Self {
        Self {
            member: Some(start(BufReader::new(input))),
            rest: None,
            unproven: false,
            start,
            finish,
        }
    }
}

impl<R: Read, D: Read> Read for Members<R, D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some(rest) = &mut self.rest {
                if rest.fill_buf()?.is_empty() {
                    return Ok(0);
                }
                self.member = self.rest.take().map(self.start);
                self.unproven = true;
            }
            let Some(member) = &mut self.member else {
                return Ok(0);
            };
            match member.read(buf) {
                Ok(0) => self.rest = self.member.take().map(self.finish),
                Ok(n) => {
                    self.unproven = false;
                    return Ok(n);
                }
                Err(e) if self.unproven && is_bad_data(&e) => {
                    return Err(io::Error::new(e.kind(), NotAPart(e)));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn carries<T: std::error::Error + 'static>(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<T>)
}

fn check_to_the_end(mut packed: impl Read) -> Result<()> {
    match io::copy(&mut packed, &mut io::sink()) {
        Err(e) if carries::<NotAPart>(&e) => Ok(()),
        done => done.map(drop).map_err(tar_err),
    }
}

fn sparse_name<R: Read>(entry: &mut tar::Entry<'_, R>) -> Option<Vec<u8>> {
    let mut sparse = entry.header().entry_type().is_gnu_sparse();
    let mut name = entry.path_bytes().into_owned();
    if let Ok(Some(fields)) = entry.pax_extensions() {
        for field in fields.flatten() {
            sparse |= field.key_bytes().starts_with(b"GNU.sparse.");
            if field.key_bytes() == b"GNU.sparse.name" {
                name = field.value_bytes().to_vec();
            }
        }
    }
    sparse.then_some(name)
}

fn raw_entry<R: Read>(entry: &mut tar::Entry<'_, R>, loc: Loc) -> Option<RawEntry> {
    use tar::EntryType as T;
    let kind = match entry.header().entry_type() {
        T::Regular | T::Continuous | T::Link | T::GNUSparse => Kind::File,
        T::Directory => Kind::Dir,
        T::Symlink => Kind::Symlink,
        T::Char | T::Block | T::Fifo => Kind::Special,
        _ => return None,
    };
    let (name, loc) = match sparse_name(entry) {
        Some(name) => (name, Loc::TarSparse),
        None => (entry.path_bytes().into_owned(), loc),
    };
    let header = entry.header();
    let mtime = header
        .mtime()
        .ok()
        .and_then(|s| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(s)));
    Some(RawEntry {
        name,
        kind,
        size: if kind == Kind::File { entry.size() } else { 0 },
        mtime,
        mode: header.mode().ok().map(|m| m & 0o7777),
        link: entry.link_name_bytes().map(std::borrow::Cow::into_owned),
        loc,
    })
}

fn tar_err(err: io::Error) -> Error {
    if err.kind() == io::ErrorKind::Other && !carries::<Error>(&err) {
        return from_io(io::Error::new(io::ErrorKind::InvalidData, err));
    }
    from_io(err)
}

pub fn too_many_entries() -> Error {
    Error::new(
        ErrorKind::TooMuchMemory,
        "this archive has more entries than Lautta can list",
    )
}

fn push_entry(out: &mut Vec<RawEntry>, found: Option<RawEntry>, limit: usize) -> Result<()> {
    let Some(found) = found else {
        return Ok(());
    };
    if out.len() >= limit {
        return Err(too_many_entries());
    }
    out.push(found);
    Ok(())
}

pub struct Stoppable<R> {
    inner: R,
    stop: Arc<AtomicBool>,
}

impl<R> Stoppable<R> {
    pub fn new(inner: R, stop: Arc<AtomicBool>) -> Self {
        Self { inner, stop }
    }
}

impl<R: Read> Read for Stoppable<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other(Error::kind(ErrorKind::Canceled)));
        }
        self.inner.read(buf)
    }
}

const MAX_HEADER_BYTES: u64 = 1024 * 1024;

struct HeaderBudget<R> {
    inner: R,
    left: Rc<Cell<u64>>,
}

impl<R: Read> Read for HeaderBudget<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left.get();
        if left == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tar header is too large",
            ));
        }
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let n = self.inner.read(buf.get_mut(..want).unwrap_or_default())?;
        self.left.set(left.saturating_sub(n as u64));
        Ok(n)
    }
}

impl<R: Seek> Seek for HeaderBudget<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn budgeted<R>(inner: R) -> (HeaderBudget<R>, Rc<Cell<u64>>) {
    let left = Rc::new(Cell::new(MAX_HEADER_BYTES));
    let reader = HeaderBudget {
        inner,
        left: Rc::clone(&left),
    };
    (reader, left)
}

pub fn index_seek(reader: BlockReader, limit: usize) -> Result<Vec<RawEntry>> {
    let (reader, left) = budgeted(reader);
    let mut archive = tar::Archive::new(reader);
    let mut out = Vec::new();
    let mut entries = archive.entries_with_seek().map_err(tar_err)?;
    loop {
        left.set(MAX_HEADER_BYTES);
        let Some(entry) = entries.next() else { break };
        let mut entry = entry.map_err(tar_err)?;
        let loc = Loc::TarAt(entry.raw_file_position());
        push_entry(&mut out, raw_entry(&mut entry, loc), limit)?;
    }
    Ok(out)
}

pub fn index_stream(input: impl Read, limit: usize) -> Result<Vec<RawEntry>> {
    let (input, left) = budgeted(input);
    let mut archive = tar::Archive::new(input);
    let mut out = Vec::new();
    let mut entries = archive.entries().map_err(tar_err)?;
    loop {
        left.set(MAX_HEADER_BYTES);
        let Some(entry) = entries.next() else { break };
        let mut entry = entry.map_err(tar_err)?;
        let loc = Loc::TarStream(entry.raw_file_position());
        push_entry(&mut out, raw_entry(&mut entry, loc), limit)?;
        left.set(u64::MAX);
        io::copy(&mut entry, &mut io::sink()).map_err(tar_err)?;
    }
    left.set(u64::MAX);
    check_to_the_end(archive.into_inner())?;
    Ok(out)
}

pub fn index_single(mut input: impl Read, name: Vec<u8>) -> Result<RawEntry> {
    let size = io::copy(&mut input, &mut io::sink()).map_err(tar_err)?;
    Ok(RawEntry {
        name,
        kind: Kind::File,
        size,
        mtime: None,
        mode: None,
        link: None,
        loc: Loc::TarStream(0),
    })
}

type Input = Box<dyn Read + Send>;

pub const PIECE: usize = 1 << 18;

pub struct Spill {
    dir: PathBuf,
    input: Input,
    pos: u64,
    file: Arc<File>,
    base: u64,
    filled: u64,
    cap: u64,
    meter: Meter,
    spent: bool,
    damaged: Option<(u64, Error)>,
}

impl Spill {
    pub fn new(input: Input, dir: &Path, room: &Room, cap: u64) -> Result<Self> {
        Ok(Self {
            dir: dir.to_path_buf(),
            input,
            pos: 0,
            file: Arc::new(spill_file(dir)?),
            base: 0,
            filled: 0,
            cap,
            meter: room.meter(),
            spent: false,
            damaged: None,
        })
    }

    pub fn keep(
        &mut self,
        offset: u64,
        len: u64,
        reopen: impl FnOnce() -> Result<Input>,
        stop: &AtomicBool,
    ) -> Result<Option<(Arc<File>, u64)>> {
        if len > self.cap {
            return Ok(None);
        }
        self.fetch(offset, len, reopen, stop).map(Some)
    }

    pub fn copy(
        &mut self,
        offset: u64,
        len: u64,
        out: &mut dyn Write,
        reopen: impl FnOnce() -> Result<Input>,
        stop: &AtomicBool,
    ) -> Result<u64> {
        let end = self.end_of(offset, len)?;
        self.reach(offset, offset, reopen, stop)?;
        match self.fill(offset, stop) {
            Err(e) if e.kind == ErrorKind::NoSpace => self.skip_to(offset, stop)?,
            filled => filled?,
        }
        let mut done = if offset < self.filled {
            let kept = self.filled.min(end).saturating_sub(offset);
            let mut range =
                super::FileRange::new(Arc::clone(&self.file), offset.saturating_sub(self.base), kept);
            io::copy(&mut range, out).map_err(from_io)?
        } else {
            0
        };
        let mut buf = vec![0u8; PIECE];
        while self.pos < end {
            let n = self.read(&mut buf, end, stop)?;
            if n == 0 {
                break;
            }
            self.pos = self.pos.saturating_add(n as u64);
            out.write_all(buf.get(..n).unwrap_or_default()).map_err(from_io)?;
            done = done.saturating_add(n as u64);
        }
        Ok(done)
    }

    fn fetch(
        &mut self,
        offset: u64,
        len: u64,
        reopen: impl FnOnce() -> Result<Input>,
        stop: &AtomicBool,
    ) -> Result<(Arc<File>, u64)> {
        let end = self.end_of(offset, len)?;
        if offset < self.base || end > self.filled {
            self.reach(offset, end, reopen, stop)?;
            self.fill(end, stop)?;
        }
        Ok((Arc::clone(&self.file), offset.saturating_sub(self.base)))
    }

    fn end_of(&self, offset: u64, len: u64) -> Result<u64> {
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Error::new(ErrorKind::ProtocolError, "archive entry out of range"))?;
        match &self.damaged {
            Some((at, e)) if end > *at => Err(e.clone()),
            _ => Ok(end),
        }
    }

    fn reach(
        &mut self,
        offset: u64,
        end: u64,
        reopen: impl FnOnce() -> Result<Input>,
        stop: &AtomicBool,
    ) -> Result<()> {
        let kept = offset >= self.base && self.filled == self.pos;
        if self.spent || (offset < self.pos && !kept) {
            self.input = reopen()?;
            self.pos = 0;
            self.spent = false;
            self.start_window()?;
        }
        let ahead = offset >= self.pos;
        if ahead && (self.filled != self.pos || end.saturating_sub(self.base) > self.cap) {
            let skipped = if end.saturating_sub(self.pos) > self.cap {
                self.skip_to(offset, stop)
            } else {
                Ok(())
            };
            self.start_window()?;
            return skipped;
        }
        Ok(())
    }

    fn start_window(&mut self) -> Result<()> {
        self.file = Arc::new(spill_file(&self.dir)?);
        self.base = self.pos;
        self.filled = self.pos;
        Ok(())
    }

    fn fill(&mut self, end: u64, stop: &AtomicBool) -> Result<()> {
        let mut buf = vec![0u8; PIECE];
        while self.pos < end {
            self.meter.before_write(self.file.as_fd(), PIECE as u64)?;
            let n = self.read(&mut buf, end, stop)?;
            if n == 0 {
                break;
            }
            self.pos = self.pos.saturating_add(n as u64);
            self.file
                .write_all_at(
                    buf.get(..n).unwrap_or_default(),
                    self.filled.saturating_sub(self.base),
                )
                .map_err(tar_err)?;
            self.filled = self.pos;
        }
        Ok(())
    }

    fn skip_to(&mut self, offset: u64, stop: &AtomicBool) -> Result<()> {
        let mut buf = vec![0u8; PIECE];
        while self.pos < offset {
            let n = self.read(&mut buf, offset, stop)?;
            if n == 0 {
                break;
            }
            self.pos = self.pos.saturating_add(n as u64);
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8], end: u64, stop: &AtomicBool) -> Result<usize> {
        let want = usize::try_from(end.saturating_sub(self.pos))
            .unwrap_or(usize::MAX)
            .min(buf.len());
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::kind(ErrorKind::Canceled));
            }
            match self.input.read(buf.get_mut(..want).unwrap_or_default()) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let e = tar_err(e);
                    self.spent = true;
                    if matches!(e.kind, ErrorKind::ProtocolError | ErrorKind::WrongPassword) {
                        self.damaged = Some((self.pos, e.clone()));
                    }
                    return Err(e);
                }
            }
        }
    }
}

pub fn spill_file(dir: &Path) -> Result<File> {
    std::fs::create_dir_all(dir)?;
    let _turn = super::cache_turn();
    let path = dir.join(super::unique_name("spill"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

pub fn decompressed_head(comp: Compression, head: &[u8], limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if let Ok(dec) = decoder(comp, head) {
        let mut taken = dec.take(limit as u64);
        taken.read_to_end(&mut out).ok();
    }
    out
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tar_bytes() -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(5);
        h.set_mode(0o640);
        h.set_mtime(1_700_000_000);
        h.set_cksum();
        b.append_data(&mut h, "dir/a.txt", &b"hello"[..]).unwrap();
        let mut l = tar::Header::new_gnu();
        l.set_entry_type(tar::EntryType::Symlink);
        l.set_size(0);
        b.append_link(&mut l, "ln", "dir/a.txt").unwrap();
        b.into_inner().unwrap()
    }

    #[test]
    fn stream_index_has_links_and_data_offsets() {
        let entries = index_stream(tar_bytes().as_slice(), MAX_ENTRIES).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind, Kind::File);
        assert_eq!(entries[0].size, 5);
        assert_eq!(entries[0].mode, Some(0o640));
        assert!(matches!(entries[0].loc, Loc::TarStream(512)));
        assert_eq!(entries[1].kind, Kind::Symlink);
        assert_eq!(entries[1].link.as_deref(), Some(&b"dir/a.txt"[..]));
        assert!(matches!(entries[1].loc, Loc::TarStream(1536)));
    }

    #[test]
    fn a_tar_with_more_entries_than_the_limit_is_refused() {
        assert_eq!(index_stream(tar_bytes().as_slice(), 2).unwrap().len(), 2);
        let Err(err) = index_stream(tar_bytes().as_slice(), 1) else {
            panic!("listed past the limit");
        };
        assert_eq!(err.kind, ErrorKind::TooMuchMemory, "{err:?}");
    }

    struct StopAfter {
        reads: usize,
        stop: Arc<AtomicBool>,
    }

    impl Read for StopAfter {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.reads == 3 {
                self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            buf.fill(0);
            Ok(buf.len())
        }
    }

    #[test]
    fn counting_a_single_file_stops_when_told_to() {
        let stop = Arc::new(AtomicBool::new(false));
        let endless = StopAfter {
            reads: 0,
            stop: Arc::clone(&stop),
        };
        let Err(err) = index_single(Stoppable::new(endless.take(1 << 30), stop), b"f".to_vec()) else {
            panic!("counted to the end");
        };
        assert_eq!(err.kind, ErrorKind::Canceled, "{err:?}");
    }

    #[test]
    fn listing_a_tar_stops_when_told_to() {
        let stop = Arc::new(AtomicBool::new(true));
        let Err(err) = index_stream(Stoppable::new(tar_bytes().as_slice(), stop), MAX_ENTRIES) else {
            panic!("listed although stopped");
        };
        assert_eq!(err.kind, ErrorKind::Canceled, "{err:?}");
    }

    #[test]
    fn decompressed_head_sniffs_gzip_tar() {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&tar_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        let head = decompressed_head(Compression::Gzip, &gz, 512);
        assert_eq!(&head[257..262], b"ustar");
        assert!(decompressed_head(Compression::Gzip, b"not gzip", 512).is_empty());
    }

    fn gz_of(entries: &[Vec<u8>]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.tar.gz");
        let gz = flate2::write::GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for (i, data) in entries.iter().enumerate() {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_cksum();
            b.append_data(&mut h, format!("e{i}"), data.as_slice()).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
        (dir, path)
    }

    fn read(spill: &mut Spill, loc: (u64, u64), path: &Path, reopened: &AtomicUsize) -> Vec<u8> {
        let (file, at) = spill
            .fetch(
                loc.0,
                loc.1,
                || {
                    reopened.fetch_add(1, Ordering::SeqCst);
                    open_gz(path)
                },
                &AtomicBool::new(false),
            )
            .unwrap();
        let mut out = vec![0u8; usize::try_from(loc.1).unwrap()];
        file.read_exact_at(&mut out, at).unwrap();
        out
    }

    struct Lost;

    impl Read for Lost {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other(Error::kind(ErrorKind::Canceled)))
        }
    }

    #[test]
    fn a_source_that_fails_after_the_end_of_the_tar_is_reported() {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar_bytes()).unwrap();
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        bz.write_all(&tar_bytes()).unwrap();
        for (comp, packed) in [
            (Compression::Gzip, gz.finish().unwrap()),
            (Compression::Bzip2, bz.finish().unwrap()),
        ] {
            for start_of_next in [0, 2] {
                let data = [&packed[..], &packed[..start_of_next]].concat();
                let input = decoder(comp, data.chain(Lost)).unwrap();
                let err = index_stream(input, MAX_ENTRIES).err();
                assert_eq!(err.map(|e| e.kind), Some(ErrorKind::Canceled), "{comp:?}");
            }
        }
    }

    fn open_gz(path: &Path) -> Result<Input> {
        decoder(Compression::Gzip, BufReader::new(File::open(path)?)).map_err(tar_err)
    }

    fn spill_of(entries: &[Vec<u8>]) -> (tempfile::TempDir, PathBuf, Vec<(u64, u64)>, Spill) {
        let (dir, path) = gz_of(entries);
        let raw = index_stream(
            decoder(Compression::Gzip, BufReader::new(File::open(&path).unwrap())).unwrap(),
            MAX_ENTRIES,
        )
        .unwrap();
        let locs = raw
            .iter()
            .map(|e| match e.loc {
                Loc::TarStream(at) => (at, e.size),
                _ => panic!("compressed tar entry not located by stream offset"),
            })
            .collect();
        let spill = Spill::new(open_gz(&path).unwrap(), dir.path(), &Room::default(), SPILL_CAP).unwrap();
        (dir, path, locs, spill)
    }

    fn entries() -> Vec<Vec<u8>> {
        (0..6u8).map(|i| vec![i; 700 + usize::from(i) * 100]).collect()
    }

    #[test]
    fn spill_reads_entries_in_order_from_one_pass() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        let reopened = AtomicUsize::new(0);
        for i in [0, 1, 3, 2, 5, 4] {
            assert_eq!(read(&mut spill, locs[i], &path, &reopened), data[i], "entry {i}");
            if i < 2 {
                assert_eq!(spill.pos, locs[i].0 + locs[i].1, "entry {i}: no read past it");
            }
        }
        assert_eq!(reopened.load(Ordering::SeqCst), 0, "stream decompressed once");
    }

    #[test]
    fn spill_past_cap_keeps_later_entries_only_and_rereads_earlier() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        spill.cap = locs[5].0 + locs[5].1 - locs[4].0;
        let reopened = AtomicUsize::new(0);
        assert_eq!(read(&mut spill, locs[0], &path, &reopened), data[0]);
        assert_eq!(read(&mut spill, locs[4], &path, &reopened), data[4]);
        assert_eq!(spill.base, locs[4].0, "file starts at entry past the cap");
        assert_eq!(read(&mut spill, locs[5], &path, &reopened), data[5]);
        assert_eq!(spill.base, locs[4].0, "entry fitting the cap keeps the file");
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
        assert_eq!(read(&mut spill, locs[1], &path, &reopened), data[1]);
        assert_eq!(
            reopened.load(Ordering::SeqCst),
            1,
            "earlier entry decompresses again"
        );
        assert_eq!(read(&mut spill, locs[2], &path, &reopened), data[2]);
        assert_eq!(reopened.load(Ordering::SeqCst), 1);
    }

    struct FailOnce {
        inner: Box<dyn Read + Send>,
        kind: Option<io::ErrorKind>,
    }

    impl Read for FailOnce {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.kind.take() {
                Some(kind) => Err(io::Error::from(kind)),
                None => self.inner.read(buf),
            }
        }
    }

    fn skip_past_cap_failing_once(kind: io::ErrorKind) -> (Result<Vec<u8>>, Vec<u8>) {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        spill.cap = locs[5].0 + locs[5].1 - locs[4].0;
        assert_eq!(read(&mut spill, locs[0], &path, &AtomicUsize::new(0)), data[0]);
        let inner = std::mem::replace(&mut spill.input, Box::new(io::empty()));
        spill.input = Box::new(FailOnce {
            inner,
            kind: Some(kind),
        });
        let got = spill
            .fetch(locs[4].0, locs[4].1, || open_gz(&path), &AtomicBool::new(false))
            .map(|(file, at)| {
                let mut out = vec![0u8; usize::try_from(locs[4].1).unwrap()];
                file.read_exact_at(&mut out, at).unwrap();
                out
            });
        (got, data[4].clone())
    }

    #[test]
    fn an_interrupted_read_while_skipping_past_the_cap_is_retried() {
        let (got, want) = skip_past_cap_failing_once(io::ErrorKind::Interrupted);
        assert_eq!(got.unwrap(), want);
    }

    #[test]
    fn a_read_error_while_skipping_past_the_cap_fails_the_fetch() {
        let (got, _) = skip_past_cap_failing_once(io::ErrorKind::BrokenPipe);
        assert!(got.is_err(), "skipped over a failed read");
    }

    #[test]
    fn device_and_pipe_entries_are_listed_as_special() {
        let mut b = tar::Builder::new(Vec::new());
        for (name, kind) in [
            ("fifo", tar::EntryType::Fifo),
            ("chr", tar::EntryType::Char),
            ("blk", tar::EntryType::Block),
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_size(0);
            h.set_cksum();
            b.append_data(&mut h, name, io::empty()).unwrap();
        }
        let entries = index_stream(b.into_inner().unwrap().as_slice(), MAX_ENTRIES).unwrap();
        let kinds: Vec<Kind> = entries.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::Special; 3]);
    }

    #[test]
    fn spill_keeps_256_mib() {
        assert_eq!(SPILL_CAP, 256 << 20);
    }

    #[test]
    fn spill_reports_short_stream() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        let reopened = AtomicUsize::new(0);
        let (_, len) = locs[5];
        let (file, at) = spill
            .fetch(
                locs[5].0,
                len + 10_000,
                || open_gz(&path),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert!(
            file.metadata().unwrap().len() < at + len + 10_000,
            "no bytes made up past end"
        );
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
    }

    fn copied(spill: &mut Spill, loc: (u64, u64), path: &Path, reopened: &AtomicUsize) -> Vec<u8> {
        let mut out = Vec::new();
        let open = || {
            reopened.fetch_add(1, Ordering::SeqCst);
            open_gz(path)
        };
        let n = spill
            .copy(loc.0, loc.1, &mut out, open, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(n, out.len() as u64);
        out
    }

    #[test]
    fn an_entry_over_the_cap_goes_straight_out_and_keeps_what_came_before_it() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        spill.cap = locs[1].0 + locs[1].1;
        let reopened = AtomicUsize::new(0);
        assert_eq!(copied(&mut spill, locs[1], &path, &reopened), data[1]);
        assert_eq!(
            spill.file.metadata().unwrap().len(),
            locs[1].0,
            "only what lies before the entry is stored"
        );
        assert_eq!(read(&mut spill, locs[0], &path, &reopened), data[0]);
        assert_eq!(copied(&mut spill, locs[4], &path, &reopened), data[4]);
        assert_eq!(read(&mut spill, locs[5], &path, &reopened), data[5]);
        assert_eq!(
            copied(&mut spill, locs[5], &path, &reopened),
            data[5],
            "from the file"
        );
        assert_eq!(reopened.load(Ordering::SeqCst), 0, "stream decompressed once");
        assert_eq!(copied(&mut spill, locs[1], &path, &reopened), data[1]);
        assert_eq!(reopened.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_entry_partly_stored_is_copied_from_the_file_and_then_the_stream() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        let reopened = AtomicUsize::new(0);
        read(&mut spill, (locs[2].0, 300), &path, &reopened);
        assert_eq!(copied(&mut spill, locs[2], &path, &reopened), data[2]);
        assert_eq!(read(&mut spill, locs[3], &path, &reopened), data[3]);
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn two_entries_swapped_where_the_file_starts_over_need_no_second_pass() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        spill.cap = locs[3].0 + locs[3].1 - (locs[1].0 + locs[1].1);
        let reopened = AtomicUsize::new(0);
        for i in [0, 1, 3, 2, 4, 5] {
            assert_eq!(read(&mut spill, locs[i], &path, &reopened), data[i], "entry {i}");
        }
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_entry_goes_straight_out_when_nothing_before_it_can_be_stored() {
        let data = entries();
        let (dir, path, locs, _) = spill_of(&data);
        let full = Room::new(
            0,
            Arc::new(|_| {
                Ok(crate::sys::VfsInfo {
                    free: 0,
                    total: 1 << 40,
                    used: 0,
                    read_only: false,
                    name_max: 255,
                })
            }),
        );
        let mut spill = Spill::new(open_gz(&path).unwrap(), dir.path(), &full, SPILL_CAP).unwrap();
        let stop = AtomicBool::new(false);
        let refused = spill.fetch(locs[1].0, locs[1].1, || open_gz(&path), &stop);
        assert_eq!(refused.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
        let reopened = AtomicUsize::new(0);
        assert_eq!(copied(&mut spill, locs[1], &path, &reopened), data[1]);
        assert_eq!(copied(&mut spill, locs[2], &path, &reopened), data[2]);
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
    }

    fn breaking_at(spill: &mut Spill, at: u64, kind: io::ErrorKind) {
        let inner = std::mem::replace(&mut spill.input, Box::new(io::empty()));
        spill.input = Box::new(inner.take(at - spill.pos).chain(FailOnce {
            inner: Box::new(io::repeat(0)),
            kind: Some(kind),
        }));
    }

    #[test]
    fn only_an_entry_over_the_cap_is_not_kept() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        let stop = AtomicBool::new(false);
        let keep = |spill: &mut Spill, i: usize| {
            let kept = spill.keep(locs[i].0, locs[i].1, || open_gz(&path), &stop);
            kept.map(|kept| kept.is_some()).map_err(|e| e.kind)
        };
        spill.cap = data[1].len() as u64;
        assert_eq!(keep(&mut spill, 1), Ok(true));
        assert_eq!(keep(&mut spill, 2), Ok(false));
        breaking_at(&mut spill, locs[2].0 + 10, io::ErrorKind::InvalidData);
        spill.cap = SPILL_CAP;
        assert_eq!(keep(&mut spill, 2), Err(ErrorKind::ProtocolError));
    }

    #[test]
    fn a_read_error_on_the_way_to_an_entry_fails_its_copy() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        breaking_at(&mut spill, locs[1].0 + 10, io::ErrorKind::BrokenPipe);
        let mut out = Vec::new();
        let stop = AtomicBool::new(false);
        let copied = spill.copy(locs[3].0, locs[3].1, &mut out, || open_gz(&path), &stop);
        copied.unwrap_err();
        assert!(out.is_empty());
    }

    #[test]
    fn an_entry_kept_in_a_later_window_is_copied_from_its_place_there() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        spill.cap = locs[5].0 + locs[5].1 - locs[4].0;
        let reopened = AtomicUsize::new(0);
        assert_eq!(read(&mut spill, locs[4], &path, &reopened), data[4]);
        assert_eq!(read(&mut spill, locs[5], &path, &reopened), data[5]);
        assert_eq!(spill.base, locs[4].0);
        for i in [4, 5] {
            assert_eq!(
                copied(&mut spill, locs[i], &path, &reopened),
                data[i],
                "entry {i}"
            );
        }
    }

    #[test]
    fn damage_fails_only_what_lies_past_it_without_reading_again() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        breaking_at(&mut spill, locs[2].0 + 10, io::ErrorKind::InvalidData);
        let reopened = AtomicUsize::new(0);
        for i in [3, 2, 5] {
            let got = fetch_kind(&mut spill, locs[i], &path, &AtomicBool::new(false));
            assert_eq!(got, Some(ErrorKind::ProtocolError), "entry {i}");
        }
        assert_eq!(read(&mut spill, locs[1], &path, &reopened), data[1]);
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
        spill.cap = 0;
        spill.base = locs[1].0;
        assert_eq!(copied(&mut spill, locs[0], &path, &reopened), data[0]);
        assert_eq!(reopened.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_read_that_is_no_damage_starts_over_next_time() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        breaking_at(&mut spill, locs[2].0 + 10, io::ErrorKind::BrokenPipe);
        let stop = AtomicBool::new(false);
        assert!(fetch_kind(&mut spill, locs[3], &path, &stop).is_some());
        let reopened = AtomicUsize::new(0);
        assert_eq!(read(&mut spill, locs[3], &path, &reopened), data[3]);
        assert_eq!(read(&mut spill, locs[2], &path, &reopened), data[2]);
        assert_eq!(reopened.load(Ordering::SeqCst), 1);
    }

    struct StopAfterBytes {
        inner: Box<dyn Read + Send>,
        left: u64,
        stop: Arc<AtomicBool>,
    }

    impl Read for StopAfterBytes {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let want = usize::try_from(self.left.max(1))
                .unwrap_or(usize::MAX)
                .min(buf.len());
            let n = self.inner.read(&mut buf[..want])?;
            self.left = self.left.saturating_sub(n as u64);
            if self.left == 0 {
                self.stop.store(true, Ordering::SeqCst);
            }
            Ok(n)
        }
    }

    fn stop_after(spill: &mut Spill, at: u64) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let inner = std::mem::replace(&mut spill.input, Box::new(io::empty()));
        spill.input = Box::new(StopAfterBytes {
            inner,
            left: at - spill.pos,
            stop: Arc::clone(&stop),
        });
        stop
    }

    fn fetch_kind(spill: &mut Spill, loc: (u64, u64), path: &Path, stop: &AtomicBool) -> Option<ErrorKind> {
        spill
            .fetch(loc.0, loc.1, || open_gz(path), stop)
            .err()
            .map(|e| e.kind)
    }

    #[test]
    fn a_spill_stopped_inside_an_entry_reads_every_entry_right_after() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        let stopped_at = locs[2].0 + 300;
        let stop = stop_after(&mut spill, stopped_at);
        assert_eq!(
            fetch_kind(&mut spill, locs[3], &path, &stop),
            Some(ErrorKind::Canceled)
        );
        assert_eq!(spill.pos, stopped_at, "nothing decompressed once stopped");
        let reopened = AtomicUsize::new(0);
        for i in [2, 3, 0, 5] {
            assert_eq!(read(&mut spill, locs[i], &path, &reopened), data[i], "entry {i}");
        }
        assert_eq!(reopened.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_spill_stopped_while_skipping_past_its_cap_reads_every_entry_right_after() {
        let data = entries();
        let (_d, path, locs, mut spill) = spill_of(&data);
        spill.cap = locs[5].0 + locs[5].1 - locs[4].0;
        let reopened = AtomicUsize::new(0);
        assert_eq!(read(&mut spill, locs[0], &path, &reopened), data[0]);
        let stopped_at = locs[2].0 + 300;
        let stop = stop_after(&mut spill, stopped_at);
        assert_eq!(
            fetch_kind(&mut spill, locs[4], &path, &stop),
            Some(ErrorKind::Canceled)
        );
        assert_eq!(
            (spill.base, spill.pos),
            (stopped_at, stopped_at),
            "spill starts where it stopped"
        );
        assert_eq!(read(&mut spill, locs[1], &path, &reopened), data[1]);
        assert_eq!(
            reopened.load(Ordering::SeqCst),
            1,
            "skipped entry decompresses again"
        );
        for i in [4, 5, 3] {
            assert_eq!(read(&mut spill, locs[i], &path, &reopened), data[i], "entry {i}");
        }
    }
}
