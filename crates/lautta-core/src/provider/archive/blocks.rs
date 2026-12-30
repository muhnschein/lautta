// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::{Error, ErrorKind};
use crate::provider::ReadHandle;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const BLOCK: u64 = 64 * 1024;
const CACHE_BLOCKS: usize = 32;
const RUN_BLOCKS: u64 = 16;
const READ_AHEAD: u64 = 4 * 1024 * 1024;

type Cache = Vec<(u64, Arc<Vec<u8>>)>;

pub fn to_io(err: Error) -> io::Error {
    io::Error::other(err)
}

pub fn is_bad_data(err: &io::Error) -> bool {
    let kinds = [
        io::ErrorKind::InvalidData,
        io::ErrorKind::InvalidInput,
        io::ErrorKind::UnexpectedEof,
    ];
    kinds.contains(&err.kind()) && err.raw_os_error().is_none()
}

#[allow(clippy::needless_pass_by_value)]
pub fn from_io(err: io::Error) -> Error {
    let inner = err
        .get_ref()
        .and_then(<dyn std::error::Error + Send + Sync>::downcast_ref::<Error>)
        .cloned();
    let over_memory = err.kind() == io::ErrorKind::OutOfMemory;
    let bad_data = is_bad_data(&err);
    match inner {
        Some(e) => e,
        None if over_memory => Error::new(
            ErrorKind::TooMuchMemory,
            "this archive needs more memory to unpack than Lautta allows",
        ),
        None if bad_data => Error::new(ErrorKind::ProtocolError, format!("corrupt archive: {err}")),
        None => Error::from_io(&err),
    }
}

pub struct BlockSource {
    handle: Arc<dyn ReadHandle>,
    rt: tokio::runtime::Handle,
    size: u64,
    cache: Mutex<Cache>,
    reads: AtomicU64,
    takers: AtomicUsize,
}

#[derive(Default)]
struct Run {
    at: u64,
    data: Vec<u8>,
}

impl Run {
    fn from(&self, pos: u64) -> Option<&[u8]> {
        let within = usize::try_from(pos.checked_sub(self.at)?).ok()?;
        self.data.get(within..).filter(|rest| !rest.is_empty())
    }
}

impl BlockSource {
    pub fn new(
        handle: Arc<dyn ReadHandle>,
        rt: tokio::runtime::Handle,
        size: u64,
        first_block: Option<Vec<u8>>,
    ) -> Arc<Self> {
        let mut cache = Vec::new();
        if let Some(head) = first_block {
            if head.len() as u64 == BLOCK.min(size) {
                cache.push((0, Arc::new(head)));
            }
        }
        Arc::new(Self {
            handle,
            rt,
            size,
            cache: Mutex::new(cache),
            reads: AtomicU64::new(0),
            takers: AtomicUsize::new(0),
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn read_count(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    pub fn reader(self: &Arc<Self>) -> BlockReader {
        BlockReader {
            src: Arc::clone(self),
            pos: 0,
            until: None,
            run: Run::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        match self.cache.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn cached(&self, idx: u64) -> Option<Arc<Vec<u8>>> {
        let mut cache = self.lock();
        let at = cache.iter().position(|(i, _)| *i == idx)?;
        let hit = cache.remove(at);
        let data = Arc::clone(&hit.1);
        cache.push(hit);
        drop(cache);
        Some(data)
    }

    fn remember(&self, idx: u64, data: Arc<Vec<u8>>) {
        let mut cache = self.lock();
        if cache.len() >= CACHE_BLOCKS {
            cache.remove(0);
        }
        cache.push((idx, data));
    }

    fn fetch(&self, idx: u64, blocks: u64) -> io::Result<Vec<u8>> {
        let start = idx.saturating_mul(BLOCK);
        let want = blocks.saturating_mul(BLOCK).min(self.size.saturating_sub(start));
        let mut data: Vec<u8> = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
        while (data.len() as u64) < want {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let missing = usize::try_from(want.saturating_sub(data.len() as u64)).unwrap_or(usize::MAX);
            let chunk = self
                .rt
                .block_on(
                    self.handle
                        .read_at(start.saturating_add(data.len() as u64), missing),
                )
                .map_err(to_io)?;
            if chunk.is_empty() {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    fn run(&self, pos: u64, until: u64) -> io::Result<Option<Run>> {
        let first = pos / BLOCK;
        let end = until.min(self.size).div_ceil(BLOCK);
        let blocks = end.saturating_sub(first).min(RUN_BLOCKS);
        if blocks < 2 || self.cached(first).is_some() {
            return Ok(None);
        }
        let (at, last) = (
            first.saturating_mul(BLOCK),
            first.saturating_add(blocks).saturating_sub(1),
        );
        if last.saturating_add(1) < end && self.takers.load(Ordering::Relaxed) == 1 {
            let ahead = READ_AHEAD.min(until.saturating_sub(at));
            if let Err(e) = self.rt.block_on(self.handle.read_ahead(at, ahead)) {
                log::debug!("no read ahead: {e}");
            }
        }
        let data = self.fetch(first, blocks)?;
        let tail = usize::try_from(last.saturating_sub(first).saturating_mul(BLOCK)).unwrap_or(usize::MAX);
        if let Some(tail) = data.get(tail..).filter(|_| last.saturating_add(1) == end) {
            self.remember(last, Arc::new(tail.to_vec()));
        }
        Ok(Some(Run { at, data }))
    }

    fn block(&self, idx: u64) -> io::Result<Arc<Vec<u8>>> {
        if let Some(b) = self.cached(idx) {
            Ok(b)
        } else {
            let data = Arc::new(self.fetch(idx, 1)?);
            self.remember(idx, Arc::clone(&data));
            Ok(data)
        }
    }
}

pub struct BlockReader {
    src: Arc<BlockSource>,
    pos: u64,
    until: Option<u64>,
    run: Run,
}

impl Drop for BlockReader {
    fn drop(&mut self) {
        if self.until.is_some() {
            self.src.takers.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl BlockReader {
    pub fn take_out(&mut self, bytes: u64) {
        if self.until.replace(self.pos.saturating_add(bytes)).is_none() {
            self.src.takers.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn size(&self) -> u64 {
        self.src.size
    }

    pub fn read_exact_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        self.pos = offset;
        let mut buf = vec![0u8; len];
        self.read_exact(&mut buf)?;
        Ok(buf)
    }
}

impl Read for BlockReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.src.size {
            return Ok(0);
        }
        if let (Some(until), None) = (self.until, self.run.from(self.pos)) {
            if let Some(run) = self.src.run(self.pos, until)? {
                self.run = run;
            }
        }
        let block;
        let mut avail = if let Some(rest) = self.run.from(self.pos) {
            rest
        } else {
            block = self.src.block(self.pos / BLOCK)?;
            let within = usize::try_from(self.pos % BLOCK).unwrap_or(0);
            block.get(within..).unwrap_or(&[])
        };
        if avail.is_empty() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let n = avail.read(out)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for BlockReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let next = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.src.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        match next {
            Some(p) => {
                self.pos = p;
                Ok(p)
            }
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start")),
        }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::num::Num as _;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::{Lane, Provider};
    use crate::vpath::VPath;

    async fn source(len: usize) -> (Arc<BlockSource>, Vec<u8>) {
        let data: Vec<u8> = (0..len).map(|i| (i % 251).to_u8()).collect();
        let mem = MemoryProvider::default();
        mem.add_file("f", &data, 0);
        let h = mem
            .open_read(&VPath::parse(b"f").unwrap_or_default(), Lane::Bulk)
            .await
            .unwrap();
        let h: Arc<dyn ReadHandle> = Arc::from(h);
        (
            BlockSource::new(h, tokio::runtime::Handle::current(), len as u64, None),
            data,
        )
    }

    #[test]
    fn only_bad_data_counts_as_a_corrupt_archive() {
        for kind in [
            io::ErrorKind::InvalidData,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::UnexpectedEof,
        ] {
            assert_eq!(from_io(kind.into()).kind, ErrorKind::ProtocolError, "{kind}");
        }
        for errno in [rustix::io::Errno::INVAL, rustix::io::Errno::IO] {
            let failed_call = io::Error::from_raw_os_error(errno.raw_os_error());
            assert_ne!(from_io(failed_call).kind, ErrorKind::ProtocolError, "{errno}");
        }
    }

    #[tokio::test]
    async fn reads_across_blocks_and_caches() {
        let (src, data) = source(200_000).await;
        let src2 = Arc::clone(&src);
        let out = tokio::task::spawn_blocking(move || {
            let mut r = src2.reader();
            r.seek(SeekFrom::Start(65_000)).unwrap();
            let mut buf = vec![0u8; 2000];
            r.read_exact(&mut buf).unwrap();
            let first = src2.read_count();
            r.seek(SeekFrom::Start(65_100)).unwrap();
            let mut again = vec![0u8; 100];
            r.read_exact(&mut again).unwrap();
            (buf, first, src2.read_count())
        })
        .await
        .unwrap();
        assert_eq!(out.0, data[65_000..67_000]);
        assert_eq!(out.1, 2, "two blocks fetched");
        assert_eq!(out.2, 2, "second read served from the cache");
    }

    #[tokio::test]
    async fn seek_from_end_and_eof() {
        let (src, data) = source(70_000).await;
        let out = tokio::task::spawn_blocking(move || {
            let mut r = src.reader();
            let end = r.seek(SeekFrom::End(-10)).unwrap();
            let mut tail = Vec::new();
            r.read_to_end(&mut tail).unwrap();
            let bad = r.seek(SeekFrom::Current(-1_000_000));
            (end, tail, bad.is_err(), r.size())
        })
        .await
        .unwrap();
        assert_eq!(out.0, 69_990);
        assert_eq!(out.1, data[69_990..]);
        assert!(out.2);
        assert_eq!(out.3, 70_000);
    }

    #[derive(Default)]
    struct Noted {
        data: Vec<u8>,
        calls: Mutex<Vec<(&'static str, u64, u64)>>,
    }

    #[async_trait::async_trait]
    impl ReadHandle for Noted {
        fn size(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }

        async fn read_at(&self, offset: u64, max: usize) -> crate::error::Result<Vec<u8>> {
            self.calls
                .lock()
                .unwrap()
                .push(("read", offset / BLOCK, max as u64));
            let start = usize::try_from(offset).unwrap().min(self.data.len());
            let end = start.saturating_add(max).min(self.data.len());
            Ok(self.data[start..end].to_vec())
        }

        async fn read_ahead(&self, offset: u64, bytes: u64) -> crate::error::Result<()> {
            self.calls.lock().unwrap().push(("ahead", offset / BLOCK, bytes));
            Err(Error::kind(ErrorKind::Unsupported))
        }
    }

    fn noted(blocks: u64) -> Arc<Noted> {
        Arc::new(Noted {
            data: (0..blocks * BLOCK).map(|i| (i % 251) as u8).collect(),
            ..Noted::default()
        })
    }

    async fn taken_out(server: &Arc<Noted>, from: u64, to: u64, readers: usize) -> Arc<BlockSource> {
        let size = server.data.len() as u64;
        let src = BlockSource::new(
            Arc::<Noted>::clone(server),
            tokio::runtime::Handle::current(),
            size,
            None,
        );
        let expected = server.data[from.to_usize()..to.to_usize()].to_vec();
        let shared = Arc::clone(&src);
        tokio::task::spawn_blocking(move || {
            let mut open: Vec<BlockReader> = (0..readers).map(|_| shared.reader()).collect();
            for r in &mut open {
                r.take_out(1);
            }
            let mut r = open.remove(0);
            r.seek(SeekFrom::Start(from)).unwrap();
            r.take_out(to - from);
            let mut out = Vec::new();
            r.take(to - from).read_to_end(&mut out).unwrap();
            assert!(out == expected);
        })
        .await
        .unwrap();
        src
    }

    const MIB: u64 = 1024 * 1024;

    #[tokio::test]
    async fn a_file_is_taken_out_a_mebibyte_at_a_time_with_the_rest_announced() {
        let server = noted(100);
        let (from, to) = (3 * BLOCK + 100, 90 * BLOCK + 5);
        let src = taken_out(&server, from, to, 1).await;
        let calls = server.calls.lock().unwrap().clone();
        let expected = [
            ("ahead", 3, 4 * MIB),
            ("read", 3, MIB),
            ("ahead", 19, 4 * MIB),
            ("read", 19, MIB),
            ("ahead", 35, 55 * BLOCK + 5),
            ("read", 35, MIB),
            ("ahead", 51, 39 * BLOCK + 5),
            ("read", 51, MIB),
            ("ahead", 67, 23 * BLOCK + 5),
            ("read", 67, MIB),
            ("read", 83, 8 * BLOCK),
        ];
        assert_eq!(calls, expected);
        let kept = tokio::task::spawn_blocking(move || src.reader().read_exact_at(to, 100).unwrap());
        assert_eq!(kept.await.unwrap(), server.data[to.to_usize()..][..100]);
        assert_eq!(
            server.calls.lock().unwrap().len(),
            calls.len(),
            "the last block is kept"
        );
    }

    #[tokio::test]
    async fn files_taken_out_side_by_side_announce_nothing() {
        let server = noted(40);
        taken_out(&server, 0, 40 * BLOCK, 2).await;
        let calls = server.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [("read", 0, MIB), ("read", 16, MIB), ("read", 32, 8 * BLOCK)]
        );
    }

    #[tokio::test]
    async fn small_files_share_blocks_and_two_blocks_come_in_one_go() {
        let server = noted(4);
        let src = taken_out(&server, 10, 20, 1).await;
        assert_eq!(src.read_count(), 1);
        let server = noted(4);
        taken_out(&server, 10, 2 * BLOCK, 1).await;
        assert_eq!(*server.calls.lock().unwrap(), [("read", 0, 2 * BLOCK)]);
    }

    #[tokio::test]
    async fn the_next_file_alone_is_announced_again() {
        let server = noted(80);
        let size = server.data.len() as u64;
        let src = BlockSource::new(
            Arc::<Noted>::clone(&server),
            tokio::runtime::Handle::current(),
            size,
            None,
        );
        tokio::task::spawn_blocking(move || {
            for start in [0, 40 * BLOCK] {
                let mut r = src.reader();
                r.seek(SeekFrom::Start(start)).unwrap();
                r.take_out(40 * BLOCK);
                r.take(40 * BLOCK).read_to_end(&mut Vec::new()).unwrap();
            }
        })
        .await
        .unwrap();
        let calls = server.calls.lock().unwrap().clone();
        let announced = calls.iter().filter(|(what, ..)| *what == "ahead");
        assert_eq!(
            announced.map(|(_, at, _)| *at).collect::<Vec<_>>(),
            [0, 16, 40, 56]
        );
    }

    #[tokio::test]
    async fn the_block_that_came_with_the_header_is_not_read_again() {
        let server = noted(4);
        let src = BlockSource::new(
            Arc::<Noted>::clone(&server),
            tokio::runtime::Handle::current(),
            4 * BLOCK,
            None,
        );
        tokio::task::spawn_blocking(move || {
            let mut r = src.reader();
            r.read_exact_at(0, 30).unwrap();
            r.take_out(3 * BLOCK - 30);
            r.take(3 * BLOCK - 30).read_to_end(&mut Vec::new()).unwrap();
        })
        .await
        .unwrap();
        let calls = server.calls.lock().unwrap().clone();
        assert_eq!(calls, [("read", 0, BLOCK), ("read", 1, 2 * BLOCK)]);
    }

    #[tokio::test]
    async fn a_file_that_ends_early_on_the_server_is_an_error() {
        let server = noted(4);
        let src = BlockSource::new(server, tokio::runtime::Handle::current(), 40 * BLOCK, None);
        let read = tokio::task::spawn_blocking(move || {
            let mut r = src.reader();
            r.take_out(40 * BLOCK);
            r.read_to_end(&mut Vec::new()).map_err(|e| e.kind())
        });
        assert_eq!(read.await.unwrap(), Err(io::ErrorKind::UnexpectedEof));
    }

    struct Trickle(Vec<u8>);

    #[async_trait::async_trait]
    impl ReadHandle for Trickle {
        fn size(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        async fn read_at(&self, offset: u64, max: usize) -> crate::error::Result<Vec<u8>> {
            let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.0.len());
            let end = start.saturating_add(max.min(40_000)).min(self.0.len());
            Ok(self.0[start..end].to_vec())
        }
    }

    #[tokio::test]
    async fn short_server_reads_fill_each_block_exactly() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let src = BlockSource::new(
            Arc::new(Trickle(data.clone())),
            tokio::runtime::Handle::current(),
            data.len() as u64,
            None,
        );
        let out = tokio::task::spawn_blocking(move || {
            let mut r = src.reader();
            let mut first = vec![0u8; 100_000];
            let n = r.read(&mut first).unwrap();
            first.truncate(n);
            let later = r.read_exact_at(BLOCK + 10, 50_000).unwrap();
            (first, later)
        })
        .await
        .unwrap();
        assert_eq!(out.0, data[..BLOCK.to_usize()]);
        assert_eq!(out.1, data[BLOCK.to_usize() + 10..BLOCK.to_usize() + 50_010]);
    }

    #[test]
    fn other_io_errors_keep_their_kind() {
        let denied = from_io(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(denied.kind, ErrorKind::PermissionDenied);
        let bad = from_io(io::Error::from(io::ErrorKind::InvalidData));
        assert_eq!(bad.kind, ErrorKind::ProtocolError);
    }

    #[test]
    fn io_error_round_trip_keeps_kind() {
        let e = Error::new(ErrorKind::ConnectionLost, "gone");
        assert_eq!(from_io(to_io(e)).kind, ErrorKind::ConnectionLost);
        let corrupt = from_io(io::Error::from(io::ErrorKind::UnexpectedEof));
        assert_eq!(corrupt.kind, ErrorKind::ProtocolError);
    }
}
