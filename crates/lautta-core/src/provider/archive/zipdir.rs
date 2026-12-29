// SPDX-License-Identifier: LGPL-2.1-or-later

use super::blocks::{from_io, BlockReader, BlockSource};
use super::{Loc, RawEntry};
use crate::entry::Kind;
use crate::error::{Error, ErrorKind, Result};
use crate::num::At as _;
use crate::password::Password;
use crate::zipaes::{self, AesField, Decryptor};
use crate::zipcrypto;
use jiff::tz::TimeZone;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
const EOCD_LEN: usize = 22;
const MAX_COMMENT: u64 = 65_535;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_FIXED: usize = 46;
const MAX_DIRECTORY: u64 = 256 * 1024 * 1024;
const FULL_CHECK_MAX: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipLoc {
    pub method: u16,
    pub flags: u16,
    pub crc: u32,
    pub compressed: u64,
    pub size: u64,
    pub header_offset: u64,
    pub aes: Option<AesField>,
}

const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_DESCRIPTOR: u16 = 0x0008;
const FLAG_STRONG: u16 = 0x0040;
const FLAG_UTF8: u16 = 0x0800;
const HOST_UNIX: u16 = 3;
const CP850: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ', 'ô', 'ö',
    'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', 'ø', '£', 'Ø', '×', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '®',
    '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', 'Á', 'Â', 'À', '©', '╣', '║', '╗', '╝', '¢', '¥',
    '┐', '└', '┴', '┬', '├', '─', '┼', 'ã', 'Ã', '╚', '╔', '╩', '╦', '╠', '═', '╬', '¤', 'ð', 'Ð', 'Ê', 'Ë',
    'È', 'ı', 'Í', 'Î', 'Ï', '┘', '┌', '█', '▄', '¦', 'Ì', '▀', 'Ó', 'ß', 'Ô', 'Ò', 'õ', 'Õ', 'µ', 'þ', 'Þ',
    'Ú', 'Û', 'Ù', 'ý', 'Ý', '¯', '´', '\u{ad}', '±', '‗', '¾', '¶', '§', '÷', '¸', '°', '¨', '·', '¹', '³',
    '²', '■', '\u{a0}',
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    Open,
    Aes(AesField),
    ZipCrypto,
    Strong,
}

impl ZipLoc {
    pub fn aes(&self) -> Option<AesField> {
        self.aes
            .filter(|_| self.flags & FLAG_ENCRYPTED != 0 && self.method == zipaes::METHOD)
    }

    pub fn lock(&self) -> Lock {
        if self.flags & FLAG_ENCRYPTED == 0 {
            Lock::Open
        } else if let Some(aes) = self.aes() {
            Lock::Aes(aes)
        } else if self.flags & FLAG_STRONG != 0 {
            Lock::Strong
        } else {
            Lock::ZipCrypto
        }
    }

    fn zipcrypto_check(&self, local_time: u16) -> u8 {
        if self.flags & FLAG_DESCRIPTOR != 0 {
            local_time.to_be_bytes()[0]
        } else {
            self.crc.to_be_bytes()[0]
        }
    }
}

fn corrupt(what: &str) -> Error {
    Error::new(ErrorKind::ProtocolError, format!("corrupt zip: {what}"))
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s.at(0), s.at(1)]))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s.at(0), s.at(1), s.at(2), s.at(3)]))
}

fn le64(b: &[u8], at: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(8)?)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Some(u64::from_le_bytes(a))
}

struct Directory {
    offset: u64,
    size: u64,
    count: u64,
}

pub fn read_entries(reader: &mut BlockReader, limit: usize) -> Result<Vec<RawEntry>> {
    let dir = locate_directory(reader)?;
    if dir.count > limit as u64 {
        return Err(super::tarfmt::too_many_entries());
    }
    if dir.size > MAX_DIRECTORY || dir.offset.checked_add(dir.size).is_none_or(|e| e > reader.size()) {
        return Err(corrupt("central directory out of range"));
    }
    let len = usize::try_from(dir.size).map_err(|_cause| corrupt("central directory too large"))?;
    let bytes = reader.read_exact_at(dir.offset, len).map_err(from_io)?;
    parse_directory(&bytes, dir.count)
}

fn locate_directory(reader: &mut BlockReader) -> Result<Directory> {
    let size = reader.size();
    if size < EOCD_LEN as u64 {
        return Err(corrupt("too small"));
    }
    let tail_len = size.min((EOCD_LEN as u64).saturating_add(MAX_COMMENT));
    let tail_start = size.saturating_sub(tail_len);
    let tail = reader
        .read_exact_at(tail_start, usize::try_from(tail_len).unwrap_or(0))
        .map_err(from_io)?;
    let at = tail
        .windows(4)
        .rposition(|w| w == EOCD_SIG)
        .filter(|p| p.saturating_add(EOCD_LEN) <= tail.len())
        .ok_or_else(|| corrupt("no end of central directory"))?;
    let eocd = tail.get(at..).unwrap_or_default();
    let count = u64::from(le16(eocd, 10).unwrap_or(0));
    let dir_size = u64::from(le32(eocd, 12).unwrap_or(0));
    let dir_offset = u64::from(le32(eocd, 16).unwrap_or(0));
    let needs64 = count == 0xFFFF || dir_size == 0xFFFF_FFFF || dir_offset == 0xFFFF_FFFF;
    if !needs64 {
        return Ok(Directory {
            offset: dir_offset,
            size: dir_size,
            count,
        });
    }
    locate_zip64(reader, tail_start.saturating_add(at as u64))
}

fn locate_zip64(reader: &mut BlockReader, eocd_pos: u64) -> Result<Directory> {
    let loc_pos = eocd_pos
        .checked_sub(20)
        .ok_or_else(|| corrupt("no zip64 locator"))?;
    let loc = reader.read_exact_at(loc_pos, 20).map_err(from_io)?;
    if le32(&loc, 0) != Some(ZIP64_LOCATOR_SIG) {
        return Err(corrupt("no zip64 locator"));
    }
    let rec_pos = le64(&loc, 8).ok_or_else(|| corrupt("zip64 locator"))?;
    let rec = reader.read_exact_at(rec_pos, 56).map_err(from_io)?;
    if le32(&rec, 0) != Some(ZIP64_EOCD_SIG) {
        return Err(corrupt("bad zip64 end record"));
    }
    match (le64(&rec, 32), le64(&rec, 40), le64(&rec, 48)) {
        (Some(count), Some(size), Some(offset)) => Ok(Directory { offset, size, count }),
        _ => Err(corrupt("zip64 end record")),
    }
}

fn parse_directory(bytes: &[u8], count: u64) -> Result<Vec<RawEntry>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    for _ in 0..count {
        let (entry, next) = parse_central_entry(bytes, at)?;
        out.push(entry);
        at = next;
    }
    Ok(out)
}

fn parse_central_entry(b: &[u8], at: usize) -> Result<(RawEntry, usize)> {
    let bad = || corrupt("central directory entry");
    if le32(b, at) != Some(CENTRAL_SIG) {
        return Err(bad());
    }
    let made_by = le16(b, at.saturating_add(4)).ok_or_else(bad)?;
    let flags = le16(b, at.saturating_add(8)).ok_or_else(bad)?;
    let method = le16(b, at.saturating_add(10)).ok_or_else(bad)?;
    let dos_time = le16(b, at.saturating_add(12)).ok_or_else(bad)?;
    let dos_date = le16(b, at.saturating_add(14)).ok_or_else(bad)?;
    let crc = le32(b, at.saturating_add(16)).ok_or_else(bad)?;
    let mut compressed = u64::from(le32(b, at.saturating_add(20)).ok_or_else(bad)?);
    let mut size = u64::from(le32(b, at.saturating_add(24)).ok_or_else(bad)?);
    let name_len = usize::from(le16(b, at.saturating_add(28)).ok_or_else(bad)?);
    let extra_len = usize::from(le16(b, at.saturating_add(30)).ok_or_else(bad)?);
    let comment_len = usize::from(le16(b, at.saturating_add(32)).ok_or_else(bad)?);
    let attrs = le32(b, at.saturating_add(38)).ok_or_else(bad)?;
    let mut header_offset = u64::from(le32(b, at.saturating_add(42)).ok_or_else(bad)?);
    let name_at = at.saturating_add(CENTRAL_FIXED);
    let name = b.get(name_at..name_at.saturating_add(name_len)).ok_or_else(bad)?;
    let extra = b
        .get(name_at.saturating_add(name_len)..name_at.saturating_add(name_len).saturating_add(extra_len))
        .ok_or_else(bad)?;
    let next = name_at
        .saturating_add(name_len)
        .saturating_add(extra_len)
        .saturating_add(comment_len);
    if next > b.len() {
        return Err(bad());
    }
    let mut mtime = Some(dos_to_time(dos_date, dos_time));
    let mut aes = None;
    let mut unicode_name = None;
    for (id, data) in extra_fields(extra) {
        match id {
            0x0001 => apply_zip64(data, &mut size, &mut compressed, &mut header_offset),
            0x5455 => mtime = unix_mtime(data).or(mtime),
            zipaes::EXTRA_ID => aes = AesField::parse(data),
            0x7075 => unicode_name = unicode_name.or_else(|| name_field(data, name)),
            _ => {}
        }
    }
    let (kind, mode) = classify(made_by, attrs, name);
    let loc = ZipLoc {
        method,
        flags,
        crc,
        compressed,
        size,
        header_offset,
        aes,
    };
    let entry = RawEntry {
        name: unicode_name.unwrap_or_else(|| entry_name(made_by, flags, name)),
        kind,
        size: if kind == Kind::File || kind == Kind::Symlink {
            size
        } else {
            0
        },
        mtime,
        mode,
        link: None,
        loc: Loc::Zip(loc),
    };
    Ok((entry, next))
}

fn name_field(data: &[u8], name: &[u8]) -> Option<Vec<u8>> {
    let text = data.get(5..)?;
    let fits = data.at(0) == 1 && le32(data, 1) == Some(crc32fast::hash(name));
    (fits && !text.is_empty() && std::str::from_utf8(text).is_ok()).then(|| text.to_vec())
}

fn entry_name(made_by: u16, flags: u16, name: &[u8]) -> Vec<u8> {
    let raw = flags & FLAG_UTF8 != 0 || made_by >> 8 == HOST_UNIX || std::str::from_utf8(name).is_ok();
    if raw {
        return name.to_vec();
    }
    let text: String = name
        .iter()
        .map(|b| match b.checked_sub(0x80) {
            Some(high) => CP850.at(usize::from(high)),
            None => char::from(*b),
        })
        .collect();
    text.into_bytes()
}

fn extra_fields(mut extra: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    while let (Some(id), Some(len)) = (le16(extra, 0), le16(extra, 2)) {
        let end = 4 + usize::from(len);
        match extra.get(4..end) {
            Some(data) => out.push((id, data)),
            None => break,
        }
        extra = extra.get(end..).unwrap_or_default();
    }
    out
}

fn apply_zip64(data: &[u8], size: &mut u64, compressed: &mut u64, offset: &mut u64) {
    let mut at = 0;
    for slot in [size, compressed, offset] {
        if *slot == 0xFFFF_FFFF {
            match le64(data, at) {
                Some(v) => *slot = v,
                None => return,
            }
            at = at.saturating_add(8);
        }
    }
}

fn unix_mtime(data: &[u8]) -> Option<SystemTime> {
    let flags = *data.first()?;
    if flags & 1 == 0 {
        return None;
    }
    let secs = le32(data, 1)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(u64::from(secs)))
}

fn classify(made_by: u16, attrs: u32, name: &[u8]) -> (Kind, Option<u32>) {
    let host_unix = made_by >> 8 == HOST_UNIX;
    let unix_mode = attrs >> 16;
    if host_unix && unix_mode != 0 {
        let kind = match unix_mode & 0o170_000 {
            0o120_000 => Kind::Symlink,
            0o040_000 => Kind::Dir,
            0o100_000 | 0 if name.ends_with(b"/") => Kind::Dir,
            0o100_000 | 0 => Kind::File,
            _ => Kind::Special,
        };
        return (kind, Some(unix_mode & 0o7777));
    }
    if name.ends_with(b"/") || attrs & 0x10 != 0 {
        (Kind::Dir, None)
    } else {
        (Kind::File, None)
    }
}

pub fn dos_to_time(date: u16, time: u16) -> SystemTime {
    dos_to_time_in(&TimeZone::system(), date, time)
}

pub(crate) fn dos_to_time_in(tz: &TimeZone, date: u16, time: u16) -> SystemTime {
    let year = i64::from(date >> 9).saturating_add(1980);
    let month = i64::from((date >> 5) & 0xF).clamp(1, 12);
    let day = i64::from(date & 0x1F).max(1);
    let wall = days_from_civil(year, month, day)
        .saturating_mul(86_400)
        .saturating_add(i64::from(time >> 11).saturating_mul(3600))
        .saturating_add(i64::from((time >> 5) & 0x3F).saturating_mul(60))
        .saturating_add(i64::from(time & 0x1F).saturating_mul(2));
    let offset = jiff::Timestamp::from_second(wall).map_or(0, |t| tz.to_offset(t).seconds());
    let secs = wall.saturating_sub(i64::from(offset));
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(u64::try_from(secs).unwrap_or(0)))
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year.saturating_sub(1) } else { year };
    let era = y.div_euclid(400);
    let yoe = y.saturating_sub(era.saturating_mul(400));
    let mp = if month > 2 {
        month.saturating_sub(3)
    } else {
        month.saturating_add(9)
    };
    let doy = mp
        .saturating_mul(153)
        .saturating_add(2)
        .checked_div(5)
        .unwrap_or(0)
        .saturating_add(day)
        .saturating_sub(1);
    let doe = yoe
        .saturating_mul(365)
        .saturating_add(yoe / 4)
        .saturating_sub(yoe / 100)
        .saturating_add(doy);
    era.saturating_mul(146_097)
        .saturating_add(doe)
        .saturating_sub(719_468)
}

fn stored_data(src: &Arc<BlockSource>, loc: &ZipLoc) -> Result<(io::Take<BlockReader>, u16)> {
    let mut reader = src.reader();
    let head = reader.read_exact_at(loc.header_offset, 30).map_err(from_io)?;
    if le32(&head, 0) != Some(LOCAL_SIG) {
        return Err(corrupt("bad local header"));
    }
    let local_time = le16(&head, 10).unwrap_or(0);
    let name_len = u64::from(le16(&head, 26).unwrap_or(0));
    let extra_len = u64::from(le16(&head, 28).unwrap_or(0));
    let data_at = loc
        .header_offset
        .saturating_add(30)
        .saturating_add(name_len)
        .saturating_add(extra_len);
    if data_at.checked_add(loc.compressed).is_none_or(|e| e > src.size()) {
        return Err(corrupt("entry data out of range"));
    }
    reader.seek(SeekFrom::Start(data_at)).map_err(from_io)?;
    Ok((reader.take(loc.compressed), local_time))
}

fn needs_password(password: Option<&Password>) -> Result<&Password> {
    password.ok_or_else(|| Error::kind(ErrorKind::PasswordRequired))
}

pub fn check_password(
    src: &Arc<BlockSource>,
    entries: &[RawEntry],
    password: Option<&Password>,
) -> Result<bool> {
    let zips = || {
        entries.iter().filter_map(|e| match &e.loc {
            Loc::Zip(z) => Some(z),
            _ => None,
        })
    };
    if let Some((loc, aes)) = zips().find_map(|z| z.aes().map(|aes| (z, aes))) {
        Decryptor::new(
            stored_data(src, loc)?.0,
            loc.compressed,
            needs_password(password)?,
            aes.strength,
        )?;
        return Ok(true);
    }
    let Some(loc) = zips()
        .filter(|z| z.lock() == Lock::ZipCrypto)
        .min_by_key(|z| (!decodable(z.method), z.compressed))
    else {
        return Ok(false);
    };
    let (raw, local_time) = stored_data(src, loc)?;
    let dec = zipcrypto::Decryptor::new(raw, needs_password(password)?, loc.zipcrypto_check(local_time))?;
    if loc.compressed > FULL_CHECK_MAX || !decodable(loc.method) {
        return Ok(true);
    }
    let mut entry = Checked::new(decode(loc.method, Box::new(dec))?, loc, None);
    match io::copy(&mut entry, &mut io::sink()) {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Err(Error::kind(ErrorKind::WrongPassword))
        }
        Err(e) => Err(from_io(e)),
    }
}

fn decodable(method: u16) -> bool {
    matches!(method, 0 | 8)
}

fn decode(method: u16, data: Box<dyn Read + Send>) -> Result<Box<dyn Read + Send>> {
    match method {
        0 => Ok(data),
        8 => Ok(Box::new(flate2::read::DeflateDecoder::new(data))),
        m => Err(Error::new(ErrorKind::UnknownPacking, format!("zip method {m}"))),
    }
}

struct Shared<R: Read>(Arc<Mutex<Decryptor<R>>>);

impl<R: Read> Read for Shared<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).read(out)
    }
}

type Finish = Box<dyn FnMut() -> io::Result<()> + Send>;

pub fn open_entry(
    src: &Arc<BlockSource>,
    loc: &ZipLoc,
    password: Option<&Password>,
) -> Result<Box<dyn Read + Send>> {
    let (mut raw, local_time) = stored_data(src, loc)?;
    raw.get_mut().take_out(loc.compressed);
    let (method, data, finish): (u16, Box<dyn Read + Send>, Option<Finish>) = match loc.lock() {
        Lock::Aes(aes) => {
            let dec = Decryptor::new(raw, loc.compressed, needs_password(password)?, aes.strength)?;
            let dec = Arc::new(Mutex::new(dec));
            let tail = Arc::clone(&dec);
            let finish: Finish =
                Box::new(move || tail.lock().unwrap_or_else(PoisonError::into_inner).finish());
            (aes.method, Box::new(Shared(dec)), Some(finish))
        }
        Lock::ZipCrypto => {
            let check = loc.zipcrypto_check(local_time);
            let dec = zipcrypto::Decryptor::new(raw, needs_password(password)?, check)?;
            (loc.method, Box::new(dec), None)
        }
        Lock::Strong => {
            return Err(Error::new(
                ErrorKind::UnknownPacking,
                "zip entry uses PKWARE strong encryption",
            ))
        }
        Lock::Open => (loc.method, Box::new(raw), None),
    };
    Ok(Box::new(Checked::new(decode(method, data)?, loc, finish)))
}

struct Checked {
    inner: io::Take<Box<dyn Read + Send>>,
    crc: flate2::Crc,
    len: u64,
    expect_crc: Option<u32>,
    expect_len: u64,
    finish: Option<Finish>,
}

impl Checked {
    fn new(inner: Box<dyn Read + Send>, loc: &ZipLoc, finish: Option<Finish>) -> Self {
        Self {
            inner: inner.take(loc.size),
            crc: flate2::Crc::new(),
            len: 0,
            expect_crc: loc.aes().is_none_or(AesField::has_crc).then_some(loc.crc),
            expect_len: loc.size,
            finish,
        }
    }
}

impl Read for Checked {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        if n > 0 {
            self.crc.update(out.get(..n).unwrap_or_default());
            self.len = self.len.saturating_add(n as u64);
            return Ok(n);
        }
        let more = self.inner.limit() == 0 && self.inner.get_mut().read(&mut [0u8; 1])? > 0;
        if let Some(finish) = self.finish.as_mut() {
            finish()?;
        }
        let crc_ok = self.expect_crc.is_none_or(|c| c == self.crc.sum());
        if more || self.len != self.expect_len || !crc_ok {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zip entry checksum mismatch",
            ));
        }
        Ok(0)
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::num::Num as _;
    use jiff::tz::{offset, TimeZone};

    #[test]
    fn dos_time_conversion() {
        let date = ((2024 - 1980) << 9) | (3 << 5) | 5;
        let time = (12 << 11) | (34 << 5) | (56 / 2);
        let secs = |tz: &TimeZone| {
            dos_to_time_in(tz, date.to_u16(), time.to_u16())
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        };
        assert_eq!(secs(&TimeZone::fixed(offset(0))), 1_709_642_096);
        assert_eq!(secs(&TimeZone::fixed(offset(1))), 1_709_642_096 - 3600);
        assert_eq!(secs(&TimeZone::fixed(offset(-5))), 1_709_642_096 + 5 * 3600);
    }

    #[test]
    fn classify_by_unix_mode_and_name() {
        assert_eq!(classify(3 << 8, 0o120_777 << 16, b"l").0, Kind::Symlink);
        assert_eq!(classify(3 << 8, 0o040_755 << 16, b"d").0, Kind::Dir);
        assert_eq!(classify(3 << 8, 0o100_644 << 16, b"f"), (Kind::File, Some(0o644)));
        assert_eq!(classify(0, 0, b"dir/").0, Kind::Dir);
        assert_eq!(classify(0, 0x10, b"dir").0, Kind::Dir);
        assert_eq!(classify(0, 0, b"file").0, Kind::File);
    }

    #[test]
    fn zip64_field_replaces_only_marked_values() {
        let mut data = Vec::new();
        data.extend_from_slice(&5_000_000_000u64.to_le_bytes());
        data.extend_from_slice(&7u64.to_le_bytes());
        let (mut size, mut comp, mut off) = (0xFFFF_FFFF, 10, 0xFFFF_FFFF);
        apply_zip64(&data, &mut size, &mut comp, &mut off);
        assert_eq!((size, comp, off), (5_000_000_000, 10, 7));
    }

    #[test]
    fn extra_field_walker_stops_on_truncation() {
        let extra = [1, 0, 2, 0, 9, 9, 7, 0, 5, 0, 1];
        let fields = extra_fields(&extra);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].0, 1);
    }

    #[test]
    fn entries_past_4_gib_pass_the_size_check() {
        const LEN: u64 = (1 << 32) + 3;
        let mib = vec![0u8; 1 << 20];
        let mut crc = crc32fast::Hasher::new();
        let mut chunk = crc32fast::Hasher::new();
        chunk.update(&mib);
        for _ in 0..LEN >> 20 {
            crc.combine(&chunk);
        }
        crc.update(&mib[..3]);
        let loc = ZipLoc {
            method: 0,
            flags: 0,
            crc: crc.finalize(),
            compressed: LEN,
            size: LEN,
            header_offset: 0,
            aes: None,
        };
        let mut r = Checked::new(Box::new(io::repeat(0).take(LEN)), &loc, None);
        let mut buf = vec![0u8; 1 << 20];
        let mut total = 0u64;
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => total += n as u64,
                Err(e) => panic!("after {total} bytes: {e}"),
            }
        }
        assert_eq!(total, LEN);
    }

    #[test]
    fn garbage_directory_is_rejected_not_panicking() {
        assert!(parse_directory(&[1, 2, 3], 1).is_err());
        let mut b = CENTRAL_SIG.to_le_bytes().to_vec();
        b.extend_from_slice(&[0u8; 60]);
        b[28] = 0xFF;
        assert!(parse_directory(&b, 1).is_err());
    }

    #[test]
    fn a_unix_entry_named_with_a_slash_is_a_folder() {
        assert_eq!(classify(3 << 8, 0o755 << 16, b"dir/"), (Kind::Dir, Some(0o755)));
        assert_eq!(
            classify(3 << 8, 0o100_755 << 16, b"dir/"),
            (Kind::Dir, Some(0o755))
        );
        assert_eq!(classify(3 << 8, 0o755 << 16, b"file"), (Kind::File, Some(0o755)));
        assert_eq!(classify(3 << 8, 0o120_777 << 16, b"link/").0, Kind::Symlink);
    }

    #[derive(Clone)]
    struct Member {
        name: Vec<u8>,
        made_by: u16,
        flags: u16,
        method: u16,
        time: u16,
        date: u16,
        crc: u32,
        compressed: u32,
        size: u32,
        extra: Vec<u8>,
        comment: Vec<u8>,
        attrs: u32,
        data: Vec<u8>,
    }

    fn member(name: &str, data: &[u8]) -> Member {
        Member {
            name: name.as_bytes().to_vec(),
            made_by: 0,
            flags: 0,
            method: 0,
            time: 0,
            date: (1 << 5) | 1,
            crc: crc32fast::hash(data),
            compressed: data.len().to_u32(),
            size: data.len().to_u32(),
            extra: Vec::new(),
            comment: Vec::new(),
            attrs: 0,
            data: data.to_vec(),
        }
    }

    fn sealed(name: &str, password: &[u8], plain: &[u8]) -> Member {
        let mut m = member(name, plain);
        m.data = zipcrypto::tests::encrypt(password, m.crc.to_be_bytes()[0], plain);
        m.flags = FLAG_ENCRYPTED;
        m.compressed = m.data.len().to_u32();
        m
    }

    fn put16(out: &mut Vec<u8>, v: u16) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn put32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn central(members: &[Member]) -> (Vec<u8>, Vec<u8>) {
        let mut body = Vec::new();
        let mut dir = Vec::new();
        for m in members {
            let offset = body.len().to_u32();
            put32(&mut body, LOCAL_SIG);
            put16(&mut body, 20);
            put16(&mut body, m.flags);
            put16(&mut body, m.method);
            put16(&mut body, m.time);
            put16(&mut body, m.date);
            put32(&mut body, m.crc);
            put32(&mut body, m.compressed);
            put32(&mut body, m.size);
            put16(&mut body, m.name.len().to_u16());
            put16(&mut body, 0);
            body.extend_from_slice(&m.name);
            body.extend_from_slice(&m.data);
            put32(&mut dir, CENTRAL_SIG);
            put16(&mut dir, m.made_by);
            put16(&mut dir, 20);
            put16(&mut dir, m.flags);
            put16(&mut dir, m.method);
            put16(&mut dir, m.time);
            put16(&mut dir, m.date);
            put32(&mut dir, m.crc);
            put32(&mut dir, m.compressed);
            put32(&mut dir, m.size);
            put16(&mut dir, m.name.len().to_u16());
            put16(&mut dir, m.extra.len().to_u16());
            put16(&mut dir, m.comment.len().to_u16());
            put16(&mut dir, 0);
            put16(&mut dir, 0);
            put32(&mut dir, m.attrs);
            put32(&mut dir, offset);
            dir.extend_from_slice(&m.name);
            dir.extend_from_slice(&m.extra);
            dir.extend_from_slice(&m.comment);
        }
        (body, dir)
    }

    fn end_record(count: u16, size: u32, offset: u32) -> Vec<u8> {
        let mut e = EOCD_SIG.to_vec();
        put16(&mut e, 0);
        put16(&mut e, 0);
        put16(&mut e, count);
        put16(&mut e, count);
        put32(&mut e, size);
        put32(&mut e, offset);
        put16(&mut e, 0);
        e
    }

    fn zip_of(members: &[Member]) -> Vec<u8> {
        let (mut out, dir) = central(members);
        let offset = out.len().to_u32();
        out.extend_from_slice(&dir);
        out.extend_from_slice(&end_record(members.len().to_u16(), dir.len().to_u32(), offset));
        out
    }

    fn zip64_of(members: &[Member], marked: [bool; 3]) -> Vec<u8> {
        let (mut out, dir) = central(members);
        let offset = out.len() as u64;
        out.extend_from_slice(&dir);
        let record_at = out.len() as u64;
        put32(&mut out, ZIP64_EOCD_SIG);
        out.extend_from_slice(&44u64.to_le_bytes());
        put16(&mut out, 45);
        put16(&mut out, 45);
        put32(&mut out, 0);
        put32(&mut out, 0);
        out.extend_from_slice(&(members.len() as u64).to_le_bytes());
        out.extend_from_slice(&(members.len() as u64).to_le_bytes());
        out.extend_from_slice(&(dir.len() as u64).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        put32(&mut out, ZIP64_LOCATOR_SIG);
        put32(&mut out, 0);
        out.extend_from_slice(&record_at.to_le_bytes());
        put32(&mut out, 1);
        let [count, size, at] = marked;
        out.extend_from_slice(&end_record(
            if count { 0xFFFF } else { members.len().to_u16() },
            if size { 0xFFFF_FFFF } else { dir.len().to_u32() },
            if at { 0xFFFF_FFFF } else { offset.to_u32() },
        ));
        out
    }

    struct Sparse {
        size: u64,
        tail: Vec<u8>,
        fail: std::ops::Range<u64>,
    }

    #[async_trait::async_trait]
    impl crate::provider::ReadHandle for Sparse {
        fn size(&self) -> Option<u64> {
            Some(self.size)
        }

        async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
            if self.fail.contains(&offset) {
                return Err(Error::kind(ErrorKind::ConnectionLost));
            }
            let end = self.size.min(offset + max as u64);
            let tail_at = self.size - self.tail.len() as u64;
            Ok((offset..end)
                .map(|at| {
                    at.checked_sub(tail_at)
                        .map_or(0, |i| self.tail[usize::try_from(i).unwrap()])
                })
                .collect())
        }
    }

    struct Opened {
        _rt: tokio::runtime::Runtime,
        src: Arc<BlockSource>,
    }

    impl Opened {
        fn entries(&self) -> Result<Vec<RawEntry>> {
            read_entries(&mut self.src.reader(), 1000)
        }

        fn loc(&self, at: usize) -> ZipLoc {
            match self.entries().unwrap().swap_remove(at).loc {
                Loc::Zip(z) => z,
                _ => panic!("not a zip entry"),
            }
        }

        #[allow(clippy::unwrap_in_result)]
        fn check(&self, password: &str) -> Result<bool> {
            let pw = Password::new(password).unwrap();
            check_password(&self.src, &self.entries().unwrap(), Some(&pw))
        }
    }

    fn opened_sparse(size: u64, tail: &[u8], fail: std::ops::Range<u64>) -> Opened {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let handle = Sparse {
            size,
            tail: tail.to_vec(),
            fail,
        };
        let src = BlockSource::new(Arc::new(handle), rt.handle().clone(), size, None);
        Opened { _rt: rt, src }
    }

    fn opened(bytes: &[u8]) -> Opened {
        opened_sparse(bytes.len() as u64, bytes, 0..0)
    }

    fn names(entries: &[RawEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| String::from_utf8_lossy(&e.name).into_owned())
            .collect()
    }

    #[test]
    fn an_empty_zip_opens_with_no_entries() {
        let bytes = zip_of(&[]);
        assert_eq!(bytes.len(), EOCD_LEN);
        assert!(opened(&bytes).entries().unwrap().is_empty());
    }

    #[test]
    fn an_end_record_cut_short_is_not_read() {
        let mut bytes = vec![0u8; 30];
        bytes.extend_from_slice(&EOCD_SIG);
        bytes.extend_from_slice(&[0u8; 4]);
        assert!(opened(&bytes).entries().is_err());
    }

    #[test]
    fn each_zip64_marker_alone_leads_to_the_zip64_record() {
        let members = [member("a.txt", b"alpha"), member("b.txt", b"beta")];
        for marked in [[true, false, false], [false, true, false], [false, false, true]] {
            let entries = opened(&zip64_of(&members, marked)).entries().unwrap();
            assert_eq!(names(&entries), ["a.txt", "b.txt"], "{marked:?}");
        }
    }

    #[test]
    fn a_central_directory_over_a_mebibyte_opens() {
        let members: Vec<Member> = (0..18)
            .map(|i| Member {
                comment: vec![b'c'; 60_000],
                ..member(&format!("f{i}"), b"x")
            })
            .collect();
        let entries = opened(&zip_of(&members)).entries().unwrap();
        assert_eq!(entries.len(), 18);
    }

    #[test]
    fn a_central_directory_over_256_mib_is_refused_before_it_is_read() {
        const SIZE: u64 = 300 << 20;
        let o = opened_sparse(SIZE, &end_record(1, 257 << 20, 0), 0..0);
        assert!(o.entries().is_err());
        assert!(o.src.read_count() <= 2, "read {} blocks", o.src.read_count());
    }

    #[test]
    fn a_central_directory_past_the_end_is_out_of_range() {
        let mut bytes = vec![0u8; 100];
        bytes.extend_from_slice(&end_record(1, 1000, 10));
        let Err(err) = opened(&bytes).entries() else {
            panic!("opened a directory past the end");
        };
        assert!(err.message.contains("out of range"), "{err:?}");
    }

    #[test]
    fn entries_after_one_with_extra_fields_and_a_comment_are_found() {
        let first = Member {
            extra: vec![0xFE, 0xCA, 3, 0, 1, 2, 3],
            comment: b"a note".to_vec(),
            ..member("first", b"1")
        };
        let entries = opened(&zip_of(&[first, member("second", b"2")]))
            .entries()
            .unwrap();
        assert_eq!(names(&entries), ["first", "second"]);
    }

    #[test]
    fn zip64_extra_field_gives_the_real_size() {
        let mut extra = vec![1, 0, 16, 0];
        extra.extend_from_slice(&5_000_000_000u64.to_le_bytes());
        extra.extend_from_slice(&4_000_000_000u64.to_le_bytes());
        let big = Member {
            size: 0xFFFF_FFFF,
            compressed: 0xFFFF_FFFF,
            extra,
            ..member("big", b"")
        };
        let entries = opened(&zip_of(&[big])).entries().unwrap();
        assert_eq!(entries[0].size, 5_000_000_000);
    }

    fn mtime_with_unix_field(flags: u8) -> Option<SystemTime> {
        let mut extra = vec![0x55, 0x54, 5, 0, flags];
        extra.extend_from_slice(&1_600_000_000u32.to_le_bytes());
        let m = Member {
            extra,
            ..member("t", b"")
        };
        opened(&zip_of(&[m])).entries().unwrap()[0].mtime
    }

    #[test]
    fn unix_time_field_sets_the_time_only_when_it_has_a_modified_time() {
        let unix = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        assert_eq!(mtime_with_unix_field(1), Some(unix));
        assert_eq!(mtime_with_unix_field(3), Some(unix));
        let dos = Some(dos_to_time((1 << 5) | 1, 0));
        assert_eq!(mtime_with_unix_field(0), dos);
        assert_eq!(mtime_with_unix_field(2), dos);
    }

    fn listed_name(m: Member) -> Vec<u8> {
        opened(&zip_of(&[m])).entries().unwrap()[0].name.clone()
    }

    fn named(raw: &[u8]) -> Member {
        Member {
            name: raw.to_vec(),
            ..member("", b"")
        }
    }

    fn with_unicode_name(raw: &[u8], version: u8, crc: u32, text: &[u8]) -> Member {
        let mut extra = Vec::new();
        put16(&mut extra, 0x7075);
        put16(&mut extra, 5 + text.len().to_u16());
        extra.push(version);
        put32(&mut extra, crc);
        extra.extend_from_slice(text);
        Member { extra, ..named(raw) }
    }

    #[test]
    fn names_from_windows_are_read_in_its_western_code_page() {
        assert_eq!(
            listed_name(named(b"Stra\xe1e \x84\x94\x81.txt")),
            "Straße äöü.txt".as_bytes()
        );
        assert_eq!(listed_name(named(b"\x90t\x82 \xff")), "Été \u{a0}".as_bytes());
        assert_eq!(listed_name(named(b"\x80\x7f")), "Ç\u{7f}".as_bytes());
    }

    #[test]
    fn names_that_say_their_encoding_or_read_as_utf8_stay() {
        assert_eq!(listed_name(named("Straße".as_bytes())), "Straße".as_bytes());
        let marked = Member {
            flags: FLAG_UTF8,
            ..named(b"a\x81")
        };
        assert_eq!(listed_name(marked), b"a\x81");
        let unix = Member {
            made_by: HOST_UNIX << 8 | 0x1E,
            ..named(b"a\x81")
        };
        assert_eq!(listed_name(unix), b"a\x81");
        let windows = Member {
            made_by: 10 << 8 | HOST_UNIX,
            ..named(b"a\x81")
        };
        assert_eq!(listed_name(windows), "aü".as_bytes());
    }

    #[test]
    fn a_stored_unicode_name_wins_only_when_it_belongs_to_the_name() {
        let raw = b"\x81ber";
        let crc = crc32fast::hash(raw);
        let real = "über ☂".as_bytes();
        assert_eq!(listed_name(with_unicode_name(raw, 1, crc, real)), real);
        let old = "über".as_bytes();
        assert_eq!(
            listed_name(with_unicode_name(raw, 1, crc ^ 1, real)),
            old,
            "renamed since"
        );
        assert_eq!(
            listed_name(with_unicode_name(raw, 2, crc, real)),
            old,
            "unknown version"
        );
        assert_eq!(listed_name(with_unicode_name(raw, 1, crc, b"")), old, "empty");
        assert_eq!(
            listed_name(with_unicode_name(raw, 1, crc, b"\xff")),
            old,
            "not UTF-8"
        );
        let mut short = named(raw);
        short.extra = [0x75, 0x70, 3, 0, 1, 2, 3].to_vec();
        assert_eq!(listed_name(short), old, "cut short");
    }

    #[test]
    fn only_files_and_links_keep_their_stored_size() {
        let unix = |kind: u32| Member {
            made_by: 3 << 8,
            attrs: kind << 16,
            size: 7,
            ..member("x", b"")
        };
        let entries = opened(&zip_of(&[unix(0o040_755), unix(0o120_777), unix(0o100_644)]))
            .entries()
            .unwrap();
        let got: Vec<(Kind, u64)> = entries.iter().map(|e| (e.kind, e.size)).collect();
        assert_eq!(got, [(Kind::Dir, 0), (Kind::Symlink, 7), (Kind::File, 7)]);
    }

    #[test]
    fn unix_bits_count_only_from_a_unix_host_with_a_mode() {
        assert_eq!(classify(3 << 8, 0x10, b"d"), (Kind::Dir, None));
        assert_eq!(classify(0, 0o100_644 << 16, b"f"), (Kind::File, None));
    }

    #[test]
    fn dos_dates_across_the_whole_range_convert() {
        let utc = TimeZone::fixed(offset(0));
        let secs = |y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16| {
            let date = ((y - 1980) << 9) | (mo << 5) | d;
            let time = (h << 11) | (mi << 5) | (s / 2);
            dos_to_time_in(&utc, date, time)
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        };
        assert_eq!(secs(1980, 1, 1, 0, 0, 0), 315_532_800);
        assert_eq!(secs(1999, 2, 28, 23, 59, 58), 920_246_398);
        assert_eq!(secs(2000, 2, 29, 12, 0, 0), 951_825_600);
        assert_eq!(secs(2100, 1, 15, 6, 30, 10), 4_103_677_810);
        assert_eq!(secs(2107, 12, 31, 23, 59, 58), 4_354_819_198);
    }

    #[test]
    fn aes_field_counts_only_on_an_encrypted_aes_entry() {
        let aes = AesField::written(8);
        let loc = |flags: u16, method: u16| ZipLoc {
            method,
            flags,
            crc: 0,
            compressed: 0,
            size: 0,
            header_offset: 0,
            aes: Some(aes),
        };
        assert_eq!(loc(FLAG_ENCRYPTED, zipaes::METHOD).aes(), Some(aes));
        assert_eq!(loc(0, zipaes::METHOD).aes(), None);
        assert_eq!(loc(FLAG_ENCRYPTED, 8).aes(), None);
        assert_eq!(loc(2, zipaes::METHOD).aes(), None);
    }

    #[test]
    fn entry_data_running_past_the_end_fails_to_open() {
        let mut m = member("cut", b"0123456789");
        m.compressed = 1000;
        let o = opened(&zip_of(&[m]));
        assert!(open_entry(&o.src, &o.loc(0), None).is_err());
    }

    fn passing_wrong_password(right: &str, check: u8) -> String {
        (0..u32::MAX)
            .map(|i| format!("wrong{i}"))
            .find(|guess| {
                let head = zipcrypto::tests::encrypt(right.as_bytes(), check, b"");
                let pw = Password::new(guess).unwrap();
                zipcrypto::Decryptor::new(&head[..], &pw, check).is_ok()
            })
            .unwrap()
    }

    #[test]
    fn a_wrong_password_passing_the_header_check_fails_on_a_small_entry() {
        let plain = noise(4096);
        let m = sealed("s", b"right", &plain);
        let guess = passing_wrong_password("right", m.crc.to_be_bytes()[0]);
        let o = opened(&zip_of(&[m]));
        assert!(o.check("right").unwrap());
        assert_eq!(o.check(&guess).unwrap_err().kind, ErrorKind::WrongPassword);
    }

    #[test]
    fn an_entry_packed_in_an_unknown_way_is_checked_by_its_header_only() {
        let mut m = sealed("packed", b"right", b"bzip2 data we cannot unpack");
        m.method = 12;
        assert!(opened(&zip_of(&[m])).check("right").unwrap());
    }

    #[test]
    fn the_password_check_prefers_an_entry_it_can_unpack() {
        let plain = noise(4096);
        let mut b = sealed("b", b"right", &plain);
        let guess = passing_wrong_password("right", b.crc.to_be_bytes()[0]);
        b.name = b"b".to_vec();
        let mut a = sealed("a", guess.as_bytes(), b"tiny");
        a.method = 12;
        let o = opened(&zip_of(&[a, b]));
        assert_eq!(o.check(&guess).unwrap_err().kind, ErrorKind::WrongPassword);
    }

    #[test]
    fn a_read_failure_during_the_password_check_is_not_a_wrong_password() {
        let block = super::super::BLOCK;
        let plain = noise(200_000);
        let bytes = zip_of(&[sealed("s", b"right", &plain)]);
        assert!(bytes.len() as u64 > 3 * block);
        let o = opened_sparse(bytes.len() as u64, &bytes, block..2 * block);
        assert_eq!(o.check("right").unwrap_err().kind, ErrorKind::ConnectionLost);
    }

    fn noise(len: usize) -> Vec<u8> {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                ((seed >> 24) & 0xFF) as u8
            })
            .collect()
    }
}
