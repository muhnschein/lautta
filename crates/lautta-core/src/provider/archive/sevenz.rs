// SPDX-License-Identifier: LGPL-2.1-or-later

use super::blocks::{from_io, to_io};
use super::tarfmt::{spill_file, Spill, PIECE, SPILL_CAP};
use super::{Loc, RawEntry, StopWriter};
use crate::entry::Kind;
use crate::error::{Error, ErrorKind, Result};
use crate::num::At as _;
use crate::password::Password;
use crate::room::Room;
use sevenz_rust2::{Archive, ArchiveReader, BlockDecoder, EncoderMethod};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

const UNIX_EXTENSION: u32 = 0x8000;
pub const DECODER_MEMORY: u64 = 256 * 1024 * 1024;

static NO_PASSWORD: LazyLock<sevenz_rust2::Password> = LazyLock::new(sevenz_rust2::Password::empty);

fn key(password: Option<&Password>) -> &sevenz_rust2::Password {
    password.map_or_else(|| &*NO_PASSWORD, Password::sevenz)
}

const MAX_LINK: u64 = 4096;
const CHECKED: u64 = 4096;
const THREADS: u32 = 1;
const HEADER_MEMORY_KIB: usize = (DECODER_MEMORY / 1024) as usize;

fn open<R: Read + Seek>(file: R, password: Option<&Password>) -> Result<ArchiveReader<R>> {
    open_within(file, password, HEADER_MEMORY_KIB)
}

fn open_within<R: Read + Seek>(
    mut file: R,
    password: Option<&Password>,
    header_kib: usize,
) -> Result<ArchiveReader<R>> {
    Archive::read_with_memory_limit(&mut file, key(password), header_kib).map_err(map_err)?;
    let mut reader = ArchiveReader::new(file, key(password).clone()).map_err(map_err)?;
    reader.set_thread_count(THREADS);
    Ok(reader)
}

fn map_err(err: sevenz_rust2::Error) -> Error {
    match err {
        sevenz_rust2::Error::PasswordRequired => Error::kind(ErrorKind::PasswordRequired),
        sevenz_rust2::Error::MaxMemLimited { .. } => Error::new(
            ErrorKind::TooMuchMemory,
            "this archive needs more memory to unpack than Lautta allows",
        ),
        sevenz_rust2::Error::MaybeBadPassword(_) => Error::kind(ErrorKind::WrongPassword),
        sevenz_rust2::Error::UnsupportedCompressionMethod(method) => {
            Error::new(ErrorKind::UnknownPacking, format!("7z method {method}"))
        }
        other => Error::new(ErrorKind::ProtocolError, format!("7z: {other}")),
    }
}

fn locked<R: Read + Seek>(reader: &ArchiveReader<R>) -> bool {
    let aes = EncoderMethod::AES256_SHA256.id();
    reader
        .archive()
        .blocks
        .iter()
        .any(|b| b.coders.iter().any(|c| c.encoder_method_id() == aes))
}

fn classify(attrs: Option<u32>, is_dir: bool) -> (Kind, Option<u32>) {
    let unix = attrs.filter(|a| a & UNIX_EXTENSION != 0).map(|a| a >> 16);
    match unix {
        Some(mode) => {
            let kind = match mode & 0o170_000 {
                0o120_000 => Kind::Symlink,
                0o040_000 => Kind::Dir,
                0o100_000 | 0 => {
                    if is_dir {
                        Kind::Dir
                    } else {
                        Kind::File
                    }
                }
                _ => Kind::Special,
            };
            (kind, Some(mode & 0o7777))
        }
        None if is_dir => (Kind::Dir, None),
        None => (Kind::File, None),
    }
}

fn coder_memory(coder: &sevenz_rust2::Coder) -> u64 {
    let props = coder.properties();
    let le32 = |at: usize| {
        props.get(at..at.saturating_add(4)).map_or(0, |b| {
            u64::from(u32::from_le_bytes([b.at(0), b.at(1), b.at(2), b.at(3)]))
        })
    };
    match coder.encoder_method_id() {
        id if id == EncoderMethod::ID_LZMA || id == EncoderMethod::ID_PPMD => le32(1),
        id if id == EncoderMethod::ID_LZMA2 => match props.first().copied().map(u32::from) {
            Some(bits @ 0..=39) => u64::from(2 | (bits & 1)) << (bits / 2).saturating_add(11),
            Some(_) => u64::from(u32::MAX),
            None => 0,
        },
        _ => 0,
    }
}

fn check_memory(blocks: &[sevenz_rust2::Block]) -> Result<()> {
    let needs = |b: &sevenz_rust2::Block| b.coders.iter().map(coder_memory).max().unwrap_or(0);
    if blocks.iter().any(|b| needs(b) > DECODER_MEMORY) {
        return Err(Error::new(
            ErrorKind::TooMuchMemory,
            "this archive needs more memory to unpack than Lautta allows",
        ));
    }
    Ok(())
}

fn check_password<R: Read + Seek>(reader: &mut ArchiveReader<R>) -> Result<()> {
    let mut failed = false;
    let res = reader.for_each_entries(|entry, data| {
        if !entry.has_stream() {
            return Ok(true);
        }
        failed = io::copy(&mut data.take(CHECKED), &mut io::sink()).is_err();
        Ok(false)
    });
    if failed || res.is_err() {
        return Err(Error::kind(ErrorKind::WrongPassword));
    }
    Ok(())
}

pub fn unlock<R: Read + Seek>(
    file: R,
    password: Option<&Password>,
    limit: usize,
) -> Result<(ArchiveReader<R>, bool)> {
    let mut reader = open(file, password)?;
    if reader.archive().files.len() > limit {
        return Err(super::tarfmt::too_many_entries());
    }
    check_memory(&reader.archive().blocks)?;
    let locked = locked(&reader);
    if locked {
        if password.is_none() {
            return Err(Error::kind(ErrorKind::PasswordRequired));
        }
        check_password(&mut reader)?;
    }
    Ok((reader, locked))
}

pub fn index<R: Read + Seek>(
    file: R,
    password: Option<&Password>,
    limit: usize,
    stop: &AtomicBool,
) -> Result<(Vec<RawEntry>, bool)> {
    let (reader, locked) = unlock(file, password, limit)?;
    let mut out = Vec::new();
    let mut links = Vec::new();
    for (at, e) in reader.archive().files.iter().enumerate() {
        if e.is_anti_item() {
            continue;
        }
        let attrs = e.has_windows_attributes.then_some(e.windows_attributes);
        let (kind, mode) = classify(attrs, e.is_directory());
        let mtime = e
            .has_last_modified_date
            .then(|| SystemTime::from(e.last_modified_date()));
        if kind == Kind::Symlink && e.size() <= MAX_LINK {
            links.push((at, out.len()));
        }
        out.push(RawEntry {
            name: e.name().as_bytes().to_vec(),
            kind,
            size: if kind == Kind::Dir { 0 } else { e.size() },
            mtime,
            mode,
            link: None,
            loc: Loc::SevenZ(e.name().to_owned()),
        });
    }
    let password = password.filter(|_| locked);
    if !links.is_empty() {
        let archive = reader.archive().clone();
        read_links(
            &mut reader.into_inner(),
            &archive,
            password,
            &mut out,
            &links,
            stop,
        );
    }
    if stop.load(Ordering::Relaxed) {
        return Err(Error::kind(ErrorKind::Canceled));
    }
    Ok((out, locked))
}

fn read_links<R: Read + Seek>(
    source: &mut R,
    archive: &Archive,
    password: Option<&Password>,
    out: &mut [RawEntry],
    links: &[(usize, usize)],
    stop: &AtomicBool,
) {
    let mut by_block: std::collections::BTreeMap<usize, Vec<(usize, usize)>> =
        std::collections::BTreeMap::default();
    for &(at, slot) in links {
        let block = archive.stream_map.file_block_index.at(at);
        if let Some(block) = block.filter(|b| {
            archive
                .blocks
                .get(*b)
                .is_some_and(|b| b.get_unpack_size() <= SPILL_CAP)
        }) {
            by_block.entry(block).or_default().push((at, slot));
        }
    }
    let key = key(password);
    for (block, wanted) in by_block {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut left = wanted.len();
        BlockDecoder::new(THREADS, block, archive, key, source)
            .for_each_entries(&mut |entry, data| {
                if stop.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let found = wanted.iter().find(|(at, _)| {
                    archive
                        .files
                        .get(*at)
                        .is_some_and(|file| std::ptr::eq(entry, file))
                });
                let Some(&(_, slot)) = found else {
                    return Ok(io::copy(data, &mut StopWriter::new(&mut io::sink(), stop)).is_ok());
                };
                let mut target = Vec::new();
                if Read::take(data, MAX_LINK).read_to_end(&mut target).is_ok() {
                    if let Some(member) = out.get_mut(slot) {
                        member.link = Some(target);
                    }
                }
                left = left.saturating_sub(1);
                Ok(left > 0)
            })
            .ok();
    }
}

fn position(archive: &Archive, name: &str) -> Result<usize> {
    archive
        .files
        .iter()
        .rposition(|e| e.name() == name)
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "entry vanished from archive"))
}

fn copy_member<R: Read + Seek>(
    mut file: R,
    archive: &Archive,
    index: usize,
    out: &mut dyn Write,
    password: Option<&Password>,
    stop: &AtomicBool,
) -> Result<()> {
    let key = key(password);
    let Some(block) = archive.stream_map.file_block_index.at(index) else {
        return Ok(());
    };
    let wanted = archive
        .files
        .get(index)
        .ok_or_else(|| Error::kind(ErrorKind::NotFound))?;
    let mut failure: Option<io::Error> = None;
    let res =
        BlockDecoder::new(THREADS, block, archive, key, &mut file).for_each_entries(&mut |entry, data| {
            let target = std::ptr::eq(entry, wanted);
            let copied = if target {
                io::copy(data, out)
            } else {
                io::copy(data, &mut StopWriter::new(&mut io::sink(), stop))
            };
            if let Err(e) = copied {
                failure = Some(e);
                return Ok(false);
            }
            Ok(!target)
        });
    if let Some(e) = failure {
        return Err(copy_err(e, password));
    }
    res.map_err(map_err).map(drop)
}

fn copy_err(e: io::Error, password: Option<&Password>) -> Error {
    if password.is_some() && e.kind() == io::ErrorKind::InvalidData {
        return Error::kind(ErrorKind::WrongPassword);
    }
    from_io(e)
}

struct SpilledBlock {
    index: usize,
    file: Arc<File>,
    members: HashMap<String, (u64, u64)>,
}

pub struct Unpacking<'a> {
    pub dir: &'a Path,
    pub room: &'a Room,
    pub password: Option<&'a Password>,
    pub stop: &'a AtomicBool,
}

pub struct Solid {
    archive: Arc<Archive>,
    spilled: Option<SpilledBlock>,
    streamed: Option<(usize, Spill)>,
    cap: u64,
}

impl Solid {
    pub fn open(mut file: impl Read + Seek, password: Option<&Password>) -> Result<Self> {
        let archive = Archive::read(&mut file, key(password)).map_err(map_err)?;
        Ok(Self {
            archive: Arc::new(archive),
            spilled: None,
            streamed: None,
            cap: SPILL_CAP,
        })
    }

    pub fn copy<R: Read + Seek + Send + 'static>(
        &mut self,
        name: &str,
        out: &mut dyn Write,
        archive_file: impl Fn() -> Result<R>,
        how: &Unpacking<'_>,
    ) -> Result<()> {
        let (password, stop) = (how.password, how.stop);
        let index = position(&self.archive, name)?;
        let Some(block) = self.archive.stream_map.file_block_index.at(index) else {
            return Ok(());
        };
        if self.members(block) < 2 {
            return copy_member(archive_file()?, &self.archive, index, out, password, stop);
        }
        if self
            .archive
            .blocks
            .get(block)
            .is_none_or(|b| b.get_unpack_size() > self.cap)
        {
            return self.copy_streamed(block, index, out, archive_file, how);
        }
        let spilled = match self.spilled.take().filter(|s| s.index == block) {
            Some(kept) => kept,
            None => self.spill(block, archive_file()?, how)?,
        };
        let spilled = self.spilled.insert(spilled);
        match spilled.members.get(name) {
            Some(&(at, len)) => {
                let mut range = super::FileRange::new(Arc::clone(&spilled.file), at, len);
                io::copy(&mut range, out).map_err(from_io)?;
                Ok(())
            }
            None => copy_member(archive_file()?, &self.archive, index, out, password, stop),
        }
    }

    fn members(&self, block: usize) -> usize {
        self.archive
            .stream_map
            .file_block_index
            .iter()
            .filter(|b| **b == Some(block))
            .count()
    }

    fn copy_streamed<R: Read + Seek + Send + 'static>(
        &mut self,
        block: usize,
        index: usize,
        out: &mut dyn Write,
        archive_file: impl Fn() -> Result<R>,
        how: &Unpacking<'_>,
    ) -> Result<()> {
        let first = self.archive.stream_map.block_first_file_index.at(block);
        let before = self
            .archive
            .files
            .get(first..index)
            .unwrap_or_default()
            .iter()
            .filter(|e| e.has_stream());
        let at = before.map(sevenz_rust2::ArchiveEntry::size).sum();
        let size = self
            .archive
            .files
            .get(index)
            .map_or(0, sevenz_rust2::ArchiveEntry::size);
        let archive = Arc::clone(&self.archive);
        let open = || -> Result<Box<dyn Read + Send>> {
            let block = BlockStream::start(
                archive_file()?,
                Arc::clone(&archive),
                block,
                how.password.cloned(),
            )?;
            Ok(Box::new(block))
        };
        let mut streamed = match self.streamed.take().filter(|(b, _)| *b == block) {
            Some((_, kept)) => kept,
            None => Spill::new(open()?, how.dir, how.room, self.cap)?,
        };
        let copied = copy_range(&mut streamed, (at, size), out, open, how.stop);
        self.streamed = Some((block, streamed));
        if copied? == size {
            Ok(())
        } else {
            Err(Error::new(ErrorKind::ProtocolError, "7z entry is truncated"))
        }
    }

    fn spill(
        &self,
        block: usize,
        mut archive_file: impl Read + Seek,
        how: &Unpacking<'_>,
    ) -> Result<SpilledBlock> {
        let (password, stop) = (how.password, how.stop);
        let file = spill_file(how.dir)?;
        let mut meter = how.room.meter();
        let mut members = HashMap::new();
        let mut at = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        BlockDecoder::new(THREADS, block, &self.archive, key(password), &mut archive_file)
            .for_each_entries(&mut |entry, data| {
                let start = at;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(false);
                    }
                    let n = match data.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => return Ok(false),
                    };
                    if meter.before_write(file.as_fd(), n as u64).is_err()
                        || file.write_all_at(buf.get(..n).unwrap_or_default(), at).is_err()
                    {
                        return Ok(false);
                    }
                    at = at.saturating_add(n as u64);
                }
                members.insert(entry.name().to_owned(), (start, at.saturating_sub(start)));
                Ok(true)
            })
            .ok();
        if stop.load(Ordering::Relaxed) {
            return Err(Error::kind(ErrorKind::Canceled));
        }
        Ok(SpilledBlock {
            index: block,
            file: Arc::new(file),
            members,
        })
    }
}

fn copy_range(
    from: &mut Spill,
    (at, size): (u64, u64),
    out: &mut dyn Write,
    open: impl Fn() -> Result<Box<dyn Read + Send>>,
    stop: &AtomicBool,
) -> Result<u64> {
    match from.keep(at, size, &open, stop) {
        Ok(Some((file, start))) => {
            io::copy(&mut super::FileRange::new(file, start, size), out).map_err(from_io)
        }
        Ok(None) | Err(_) => from.copy(at, size, out, open, stop),
    }
}

fn unpack_err(e: io::Error, password: Option<&Password>) -> Error {
    let from_the_data = e.raw_os_error().is_none() && e.kind() != io::ErrorKind::OutOfMemory;
    let text = format!("corrupt archive: {e}");
    match copy_err(e, password) {
        e if from_the_data && e.kind != ErrorKind::WrongPassword => {
            Error::new(ErrorKind::ProtocolError, text)
        }
        e => e,
    }
}

const WAITING_PIECES: usize = 2;

struct BlockStream {
    pieces: Receiver<io::Result<Vec<u8>>>,
    piece: Vec<u8>,
    at: usize,
    ended: bool,
}

impl BlockStream {
    fn start(
        file: impl Read + Seek + Send + 'static,
        archive: Arc<Archive>,
        block: usize,
        password: Option<Password>,
    ) -> Result<Self> {
        let (tx, pieces) = sync_channel(WAITING_PIECES);
        std::thread::Builder::new()
            .name("unpack-7z".to_owned())
            .spawn(move || unpack_block(file, &archive, block, password.as_ref(), &tx))?;
        Ok(Self {
            pieces,
            piece: Vec::new(),
            at: 0,
            ended: false,
        })
    }
}

impl Read for BlockStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.piece.len() && !self.ended {
            self.piece = self
                .pieces
                .recv()
                .map_err(|_cause| io::Error::other("the 7z reader stopped"))??;
            self.at = 0;
            self.ended = self.piece.is_empty();
        }
        let n = self.piece.get(self.at..).unwrap_or_default().read(buf)?;
        self.at = self.at.saturating_add(n);
        Ok(n)
    }
}

fn unpack_block(
    mut file: impl Read + Seek,
    archive: &Archive,
    block: usize,
    password: Option<&Password>,
    tx: &SyncSender<io::Result<Vec<u8>>>,
) {
    let mut failure = None;
    let res = BlockDecoder::new(THREADS, block, archive, key(password), &mut file).for_each_entries(
        &mut |_, data| {
            let mut ready = Vec::new();
            loop {
                let mut next = Vec::new();
                if let Err(e) = data.take(PIECE as u64).read_to_end(&mut next) {
                    failure = Some(e);
                    return Ok(false);
                }
                let last = next.is_empty();
                if !ready.is_empty() && tx.send(Ok(ready)).is_err() {
                    return Ok(false);
                }
                if last {
                    return Ok(true);
                }
                ready = next;
            }
        },
    );
    let end = match (failure, res) {
        (Some(e), _) => Err(unpack_err(e, password)),
        (None, Err(e)) => Err(map_err(e)),
        (None, Ok(_)) => Ok(Vec::new()),
    };
    tx.send(end.map_err(to_io)).ok();
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::num::Num as _;

    fn copy_entry(
        mut file: File,
        name: &str,
        out: &mut dyn Write,
        password: Option<&Password>,
    ) -> Result<()> {
        let archive = Archive::read(&mut file, key(password)).map_err(map_err)?;
        let index = position(&archive, name)?;
        copy_member(file, &archive, index, out, password, &AtomicBool::new(false))
    }

    #[test]
    fn a_read_larger_than_what_is_left_of_a_piece_gets_just_that() {
        let (tx, pieces) = sync_channel(3);
        for piece in [&b"abcde"[..], b"fg", b""] {
            tx.send(Ok(piece.to_vec())).unwrap();
        }
        drop(tx);
        let mut stream = BlockStream {
            pieces,
            piece: Vec::new(),
            at: 0,
            ended: false,
        };
        let mut buf = [0u8; 100];
        let mut read = |len: usize| {
            let n = stream.read(&mut buf[..len]).unwrap();
            buf[..n].to_vec()
        };
        let reads = [2, 100, 100, 100].map(&mut read);
        assert_eq!(reads, [&b"ab"[..], b"cde", b"fg", b""]);
    }

    #[test]
    fn classify_uses_unix_bits_when_present() {
        let sym = (0o120_777 << 16) | UNIX_EXTENSION;
        assert_eq!(classify(Some(sym), false).0, Kind::Symlink);
        let reg = (0o100_600 << 16) | UNIX_EXTENSION;
        assert_eq!(classify(Some(reg), false), (Kind::File, Some(0o600)));
        assert_eq!(classify(Some(0x10), true), (Kind::Dir, None));
        assert_eq!(classify(None, false), (Kind::File, None));
    }

    fn archive(dir: &Path, password: Option<&str>) -> File {
        let path = dir.join("a.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        let lzma = sevenz_rust2::encoder_options::Lzma2Options::from_level(1);
        w.set_content_methods(match password {
            Some(p) => vec![
                sevenz_rust2::encoder_options::AesEncoderOptions::new(p.into()).into(),
                lzma.into(),
            ],
            None => vec![lzma.into()],
        });
        w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
            .unwrap();
        w.finish().unwrap();
        File::open(path).unwrap()
    }

    fn written(dir: &Path, methods: Vec<sevenz_rust2::EncoderConfiguration>) -> File {
        let path = dir.join("w.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        w.set_content_methods(methods);
        w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
            .unwrap();
        w.finish().unwrap();
        File::open(path).unwrap()
    }

    fn lzma(dictionary: u32) -> Vec<sevenz_rust2::EncoderConfiguration> {
        let mut o = sevenz_rust2::encoder_options::LzmaOptions::from_level(1);
        o.set_dictionary_size(dictionary);
        vec![o.into()]
    }

    fn index_kind(file: File, password: Option<&str>) -> Option<ErrorKind> {
        let pw = password.and_then(Password::new);
        index(file, pw.as_ref(), 100, &AtomicBool::new(false))
            .err()
            .map(|e| e.kind)
    }

    #[test]
    fn index_headers_may_take_256_mib() {
        assert_eq!(HEADER_MEMORY_KIB, 256 * 1024);
    }

    #[test]
    fn plain_lzma_needing_more_memory_than_allowed_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            index_kind(written(dir.path(), lzma(768 << 20)), None),
            Some(ErrorKind::TooMuchMemory)
        );
        assert_eq!(index_kind(written(dir.path(), lzma(32 << 20)), None), None);
    }

    #[test]
    fn a_wrong_password_is_refused_even_when_names_are_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        w.set_content_methods(vec![
            sevenz_rust2::encoder_options::AesEncoderOptions::new("pw".into()).into(),
            sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into(),
        ]);
        w.set_encrypt_header(false);
        w.push_archive_entry::<&[u8]>(sevenz_rust2::ArchiveEntry::new_directory("d"), None)
            .unwrap();
        w.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("d/a.txt"),
            Some(&b"alpha"[..]),
        )
        .unwrap();
        w.finish().unwrap();
        let locked = || File::open(&path).unwrap();
        assert_eq!(index_kind(locked(), Some("pw")), None);
        assert_eq!(
            index_kind(locked(), Some("not it")),
            Some(ErrorKind::WrongPassword)
        );
    }

    #[test]
    fn a_locked_solid_7z_damaged_past_its_first_entry_opens_with_the_right_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("damaged.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        w.set_content_methods(vec![
            sevenz_rust2::encoder_options::AesEncoderOptions::new("pw".into()).into(),
            sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into(),
        ]);
        let noise = |len: usize, mut seed: u64| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    ((seed >> 24) & 0xFF) as u8
                })
                .collect()
        };
        let (first, second) = (noise(8_000, 1), noise(200_000, 2));
        w.push_archive_entries(
            vec![
                sevenz_rust2::ArchiveEntry::new_file("first"),
                sevenz_rust2::ArchiveEntry::new_file("second"),
            ],
            vec![first.as_slice().into(), second.as_slice().into()],
        )
        .unwrap();
        w.finish().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[32 + 150_000] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();
        let pw = Password::new("pw");
        let (entries, locked) = index(
            File::open(&path).unwrap(),
            pw.as_ref(),
            100,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(locked);
        assert_eq!(entries.len(), 2);
    }

    fn cpu(work: impl FnOnce()) -> std::time::Duration {
        let now = || {
            let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
            std::time::Duration::new(t.tv_sec.to_u64(), t.tv_nsec.to_u32())
        };
        let start = now();
        work();
        now().checked_sub(start).unwrap()
    }

    #[test]
    fn files_locked_one_by_one_share_one_derived_key() {
        let mut w = sevenz_rust2::ArchiveWriter::new(io::Cursor::new(Vec::new())).unwrap();
        let mut aes = sevenz_rust2::encoder_options::AesEncoderOptions::new("pw".into());
        aes.num_cycles_power = 16;
        w.set_content_methods(vec![
            aes.into(),
            sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into(),
        ]);
        for i in 0..40 {
            let entry = sevenz_rust2::ArchiveEntry::new_file(&i.to_string());
            w.push_archive_entry(entry, Some(&b"alpha"[..])).unwrap();
        }
        let bytes = w.finish().unwrap().into_inner();
        let pw = Password::new("pw");
        let read = |archive: &Archive, at: usize, pw: Option<Password>| {
            let mut out = Vec::new();
            let stop = AtomicBool::new(false);
            copy_member(io::Cursor::new(&bytes), archive, at, &mut out, pw.as_ref(), &stop).unwrap();
            assert_eq!(out, b"alpha");
        };
        let (reader, locked) = unlock(io::Cursor::new(&bytes), pw.as_ref(), 100).unwrap();
        assert!(locked);
        let archive = reader.archive().clone();
        assert_eq!(archive.blocks.len(), 40, "every file is locked on its own");
        let one_key = cpu(|| read(&archive, 0, Password::new("pw")));
        let all = cpu(|| (0..40).for_each(|at| read(&archive, at, pw.clone())));
        assert!(all < one_key * 5, "{all:?} for 40 files, {one_key:?} for one key");
    }

    fn in_units_of_one_mib(dir: &Path, password: Option<&str>) -> (File, u64, Vec<u8>) {
        let path = dir.join("units.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        let mut methods = Vec::new();
        if let Some(pw) = password {
            methods.push(sevenz_rust2::encoder_options::AesEncoderOptions::new(pw.into()).into());
        }
        methods.push(sevenz_rust2::encoder_options::Lzma2Options::from_level_mt(1, 2, 1 << 20).into());
        w.set_content_methods(methods);
        let mut seed = 7u64;
        let data: Vec<u8> = (0..12 << 20)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                ((seed >> 24) & 0x1F) as u8
            })
            .collect();
        let (first, rest) = data.split_at(100_000);
        w.push_archive_entries(
            vec![
                sevenz_rust2::ArchiveEntry::new_file("first"),
                sevenz_rust2::ArchiveEntry::new_file("rest"),
            ],
            vec![first.into(), rest.into()],
        )
        .unwrap();
        w.finish().unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        (File::open(&path).unwrap(), len, first.to_vec())
    }

    #[test]
    fn only_the_units_a_read_needs_are_taken_from_a_large_7z() {
        let dir = tempfile::tempdir().unwrap();
        let (file, len, first) = in_units_of_one_mib(dir.path(), None);
        let mut out = Vec::new();
        copy_entry(file.try_clone().unwrap(), "first", &mut out, None).unwrap();
        assert!(out == first);
        let read_to = (&file).stream_position().unwrap();
        assert!(
            read_to < len / 4,
            "read up to {read_to} of {len} for the first entry"
        );
    }

    #[test]
    fn checking_a_password_reads_only_the_start_of_a_large_7z() {
        let dir = tempfile::tempdir().unwrap();
        let (file, len, _) = in_units_of_one_mib(dir.path(), Some("pw"));
        let pw = Password::new("pw");
        let (entries, locked) = index(
            file.try_clone().unwrap(),
            pw.as_ref(),
            100,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(locked);
        assert_eq!(entries.len(), 2);
        let read_to = (&file).stream_position().unwrap();
        assert!(
            read_to < len / 4,
            "read up to {read_to} of {len} to check the password"
        );
    }

    struct Failing(io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_data_failing_under_a_password_reads_as_a_wrong_password() {
        let dir = tempfile::tempdir().unwrap();
        let pw = Password::new("pw");
        let kind = |password: Option<&str>, err: io::ErrorKind| {
            let file = archive(dir.path(), password);
            let given = password.and(pw.as_ref());
            copy_entry(file, "a.txt", &mut Failing(err), given)
                .err()
                .map(|e| e.kind)
        };
        let itself = |err: io::ErrorKind| Some(from_io(err.into()).kind);
        assert_eq!(
            kind(Some("pw"), io::ErrorKind::InvalidData),
            Some(ErrorKind::WrongPassword)
        );
        assert_eq!(
            kind(Some("pw"), io::ErrorKind::BrokenPipe),
            itself(io::ErrorKind::BrokenPipe)
        );
        assert_eq!(
            kind(None, io::ErrorKind::InvalidData),
            itself(io::ErrorKind::InvalidData)
        );
    }
    fn solid(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("solid.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        w.set_content_methods(vec![
            sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into()
        ]);
        let entries = vec![
            sevenz_rust2::ArchiveEntry::new_file("a"),
            sevenz_rust2::ArchiveEntry::new_file("b"),
        ];
        let readers = vec![(&b"alpha"[..]).into(), (&b"beta"[..]).into()];
        w.push_archive_entries(entries, readers).unwrap();
        w.finish().unwrap();
        path
    }

    #[test]
    fn a_stopped_solid_read_keeps_no_spill_and_the_next_read_works() {
        let dir = tempfile::tempdir().unwrap();
        let path = solid(dir.path());
        let mut solid = Solid::open(File::open(&path).unwrap(), None).unwrap();
        let copy = |solid: &mut Solid, stop: bool| {
            let mut out = Vec::new();
            let stop = AtomicBool::new(stop);
            let how = Unpacking {
                dir: dir.path(),
                room: &Room::default(),
                password: None,
                stop: &stop,
            };
            let res = solid.copy("b", &mut out, || Ok(File::open(&path)?), &how);
            res.map(|()| out).map_err(|e| e.kind)
        };
        assert_eq!(copy(&mut solid, true), Err(ErrorKind::Canceled));
        assert!(solid.spilled.is_none(), "a stopped spill is not kept");
        assert_eq!(copy(&mut solid, false), Ok(b"beta".to_vec()));
        assert!(solid.spilled.is_some());
    }

    fn two_solid_blocks(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("blocks.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        w.set_content_methods(vec![
            sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into()
        ]);
        for (names, texts) in [(["a", "b"], ["alpha", "beta"]), (["c", "d"], ["gamma", "delta"])] {
            let entries = names
                .into_iter()
                .map(sevenz_rust2::ArchiveEntry::new_file)
                .collect();
            let readers = texts.into_iter().map(|t| t.as_bytes().into()).collect();
            w.push_archive_entries(entries, readers).unwrap();
        }
        w.finish().unwrap();
        path
    }

    #[test]
    fn a_read_from_another_solid_block_swaps_the_spill() {
        let dir = tempfile::tempdir().unwrap();
        let path = two_solid_blocks(dir.path());
        let mut solid = Solid::open(File::open(&path).unwrap(), None).unwrap();
        let mut read = |name: &str| {
            let mut out = Vec::new();
            let stop = AtomicBool::new(false);
            let how = Unpacking {
                dir: dir.path(),
                room: &Room::default(),
                password: None,
                stop: &stop,
            };
            solid
                .copy(name, &mut out, || Ok(File::open(&path)?), &how)
                .unwrap();
            let block = solid.spilled.as_ref().map(|s| s.index);
            (String::from_utf8(out).unwrap(), block)
        };
        assert_eq!(read("b"), ("beta".to_owned(), Some(0)));
        assert_eq!(read("d"), ("delta".to_owned(), Some(1)));
        assert_eq!(read("c"), ("gamma".to_owned(), Some(1)));
        assert_eq!(read("a"), ("alpha".to_owned(), Some(0)));
    }

    fn blobs() -> Vec<(String, Vec<u8>)> {
        (0..8u32)
            .map(|i| {
                let len = if i == 3 { 600_000 } else { 50_000 };
                let mut seed = 0x9E37_79B9_7F4A_7C15 ^ u64::from(i);
                let data = (0..len)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        ((seed >> 24) & 0xFF) as u8
                    })
                    .collect();
                (format!("f{i}"), data)
            })
            .collect()
    }

    struct Large {
        dir: tempfile::TempDir,
        path: std::path::PathBuf,
        blobs: Vec<(String, Vec<u8>)>,
        solid: Solid,
        password: Option<Password>,
        free: u64,
        opened: std::cell::Cell<u32>,
    }

    impl Large {
        fn new(written: Option<&str>, given: Option<&str>, damage: Option<usize>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("large.7z");
            let blobs = blobs();
            let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
            let mut methods = Vec::new();
            if let Some(pw) = written {
                methods.push(sevenz_rust2::encoder_options::AesEncoderOptions::new(pw.into()).into());
            }
            methods.push(sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into());
            w.set_content_methods(methods);
            w.set_encrypt_header(false);
            let entries = blobs
                .iter()
                .map(|(n, _)| sevenz_rust2::ArchiveEntry::new_file(n))
                .collect();
            let readers = blobs.iter().map(|(_, b)| b.as_slice().into()).collect();
            w.push_archive_entries(entries, readers).unwrap();
            w.finish().unwrap();
            if let Some(at) = damage {
                let mut bytes = std::fs::read(&path).unwrap();
                bytes[at] ^= 0xFF;
                std::fs::write(&path, bytes).unwrap();
            }
            let password = given.and_then(Password::new);
            let mut solid = Solid::open(File::open(&path).unwrap(), password.as_ref()).unwrap();
            solid.cap = 125_000;
            Self {
                dir,
                path,
                blobs,
                solid,
                password,
                free: 1 << 40,
                opened: std::cell::Cell::default(),
            }
        }

        fn read(&mut self, i: usize) -> Result<Vec<u8>> {
            let free = self.free;
            let room = Room::new(
                0,
                Arc::new(move |_| {
                    Ok(crate::sys::VfsInfo {
                        free,
                        total: 1 << 40,
                        used: 0,
                        read_only: false,
                        name_max: 255,
                    })
                }),
            );
            let how = Unpacking {
                dir: self.dir.path(),
                room: &room,
                password: self.password.as_ref(),
                stop: &AtomicBool::new(false),
            };
            let mut out = Vec::new();
            let open = || {
                self.opened.set(self.opened.get() + 1);
                Ok(File::open(&self.path)?)
            };
            self.solid.copy(&self.blobs[i].0, &mut out, open, &how)?;
            Ok(out)
        }

        fn reads(&mut self, i: usize) {
            let got = self.read(i).unwrap();
            assert!(got == self.blobs[i].1, "entry {i}: {} bytes", got.len());
        }
    }

    #[test]
    fn a_large_solid_block_is_unpacked_once_for_all_its_entries() {
        for password in [None, Some("pw")] {
            let mut large = Large::new(password, password, None);
            for i in [0, 1, 2, 3, 5, 4, 6, 7] {
                large.reads(i);
            }
            assert_eq!(large.opened.get(), 1);
            large.reads(0);
            assert_eq!(large.opened.get(), 2, "far back starts over");
        }
    }

    #[test]
    fn a_large_solid_block_unpacks_without_room_for_a_copy() {
        let mut large = Large::new(None, None, None);
        large.free = 0;
        for i in 0..8 {
            large.reads(i);
        }
        assert_eq!(large.opened.get(), 1);
    }

    #[test]
    fn damage_in_a_large_solid_block_fails_the_entries_from_there_on() {
        let mut large = Large::new(None, None, Some(400_000));
        let kinds: Vec<Option<ErrorKind>> = (0..8).map(|i| large.read(i).err().map(|e| e.kind)).collect();
        assert_eq!(kinds[..3], [None; 3]);
        assert_eq!(kinds[3..], [Some(ErrorKind::ProtocolError); 5]);
        assert_eq!(large.opened.get(), 1, "the damage is known after the first try");
        large.reads(1);
    }

    #[test]
    fn only_errors_the_data_causes_count_as_damage() {
        let pw = Password::new("pw");
        let kind = |e: io::Error, locked: bool| unpack_err(e, pw.as_ref().filter(|_| locked)).kind;
        let eio = || io::Error::from_raw_os_error(5);
        assert_eq!(kind(io::Error::other("bad"), false), ErrorKind::ProtocolError);
        assert_eq!(
            kind(io::ErrorKind::InvalidInput.into(), true),
            ErrorKind::ProtocolError
        );
        assert_eq!(
            kind(io::ErrorKind::InvalidData.into(), true),
            ErrorKind::WrongPassword
        );
        assert_eq!(kind(eio(), false), from_io(eio()).kind);
        assert_eq!(
            kind(io::ErrorKind::OutOfMemory.into(), false),
            ErrorKind::TooMuchMemory
        );
    }

    #[test]
    fn a_solid_read_stopped_before_it_starts_unpacks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = solid(dir.path());
        let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let room = {
            let probes = Arc::clone(&probes);
            Room::new(
                0,
                Arc::new(move |_| {
                    probes.fetch_add(1, Ordering::SeqCst);
                    Ok(crate::sys::VfsInfo {
                        free: 1 << 40,
                        total: 1 << 40,
                        used: 0,
                        read_only: false,
                        name_max: 255,
                    })
                }),
            )
        };
        let mut solid = Solid::open(File::open(&path).unwrap(), None).unwrap();
        let how = Unpacking {
            dir: dir.path(),
            room: &room,
            password: None,
            stop: &AtomicBool::new(true),
        };
        let res = solid.copy("b", &mut Vec::new(), || Ok(File::open(&path)?), &how);
        assert_eq!(res.err().map(|e| e.kind), Some(ErrorKind::Canceled));
        assert_eq!(probes.load(Ordering::SeqCst), 0, "nothing written to the spill");
    }

    #[test]
    fn skipping_the_members_before_the_wanted_one_stops_when_told_to() {
        let dir = tempfile::tempdir().unwrap();
        let path = solid(dir.path());
        let mut file = File::open(&path).unwrap();
        let archive = Archive::read(&mut file, key(None)).unwrap();
        let index = position(&archive, "b").unwrap();
        let res = copy_member(
            file,
            &archive,
            index,
            &mut Vec::new(),
            None,
            &AtomicBool::new(true),
        );
        assert_eq!(res.err().map(|e| e.kind), Some(ErrorKind::Canceled));
    }

    fn with_link(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("link.7z");
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        w.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("dir/a.txt"),
            Some(&b"alpha"[..]),
        )
        .unwrap();
        let mut link = sevenz_rust2::ArchiveEntry::new_file("ln");
        link.has_windows_attributes = true;
        link.windows_attributes = (0o120_777 << 16) | UNIX_EXTENSION;
        w.push_archive_entry(link, Some(&b"dir"[..])).unwrap();
        w.finish().unwrap();
        path
    }

    #[test]
    fn link_targets_are_read_while_indexing_unless_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let path = with_link(dir.path());
        let (raw, _) = index(File::open(&path).unwrap(), None, 10, &AtomicBool::new(false)).unwrap();
        let ln = raw.iter().find(|e| e.name == b"ln").unwrap();
        assert_eq!(ln.link.as_deref(), Some(&b"dir"[..]));
        let stopped = index(File::open(&path).unwrap(), None, 10, &AtomicBool::new(true));
        assert_eq!(stopped.err().map(|e| e.kind), Some(ErrorKind::Canceled));
    }

    #[test]
    fn a_7z_header_over_its_memory_limit_reads_as_too_much_memory() {
        let dir = tempfile::tempdir().unwrap();
        let path = solid(dir.path());
        let kind = |kib| {
            open_within(File::open(&path).unwrap(), None, kib)
                .err()
                .map(|e| e.kind)
        };
        assert_eq!(kind(0), Some(ErrorKind::TooMuchMemory));
        assert_eq!(kind(HEADER_MEMORY_KIB), None);
    }

    #[test]
    fn a_7z_with_more_entries_than_the_limit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = solid(dir.path());
        let kind = |limit| {
            index(File::open(&path).unwrap(), None, limit, &AtomicBool::new(false))
                .err()
                .map(|e| e.kind)
        };
        assert_eq!(kind(1), Some(ErrorKind::TooMuchMemory));
        assert_eq!(kind(2), None);
    }
}
