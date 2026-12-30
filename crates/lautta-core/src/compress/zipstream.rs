// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{EntryMeta, MemberWriter};
use crate::entry::Kind;
use crate::num::Num as _;
use crate::password::Password;
use crate::zipaes::{self, AesField, Encryptor};
use jiff::tz::TimeZone;
use std::io::{self, Read, Write};
use std::time::SystemTime;

const LOCAL_SIG: u32 = 0x0403_4b50;
const DESCRIPTOR_SIG: u32 = 0x0807_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const LOCATOR64_SIG: u32 = 0x0706_4b50;
const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_DESCRIPTOR: u16 = 0x0008;
const FLAG_UTF8: u16 = 0x0800;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const U32_MAX: u64 = 0xFFFF_FFFF;
const VERSION_MADE_BY: u16 = (3 << 8) | 63;

struct Counting<W: Write> {
    inner: W,
    count: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.count = self.count.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct Member {
    name: Vec<u8>,
    flags: u16,
    method: u16,
    aes: Option<AesField>,
    dos: (u16, u16),
    unix_mtime: Option<u32>,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
    external_attrs: u32,
    local_zip64: bool,
}

pub(crate) struct ZipStream<W: Write> {
    out: Counting<W>,
    level: u32,
    password: Option<Password>,
    members: Vec<Member>,
    force_zip64: bool,
}

impl<W: Write> ZipStream<W> {
    pub fn new(sink: W, level: u32, password: Option<Password>) -> Self {
        Self {
            out: Counting {
                inner: sink,
                count: 0,
            },
            level,
            password,
            members: Vec::new(),
            force_zip64: false,
        }
    }

    #[cfg(test)]
    pub fn with_forced_zip64(mut self) -> Self {
        self.force_zip64 = true;
        self
    }

    fn put16(&mut self, v: u16) -> io::Result<()> {
        self.out.write_all(&v.to_le_bytes())
    }

    fn put32(&mut self, v: u32) -> io::Result<()> {
        self.out.write_all(&v.to_le_bytes())
    }

    fn put64(&mut self, v: u64) -> io::Result<()> {
        self.out.write_all(&v.to_le_bytes())
    }
}

pub(crate) fn dos_datetime(t: SystemTime) -> (u16, u16) {
    dos_datetime_in(&TimeZone::system(), t)
}

fn dos_datetime_in(tz: &TimeZone, t: SystemTime) -> (u16, u16) {
    let utc = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let offset = jiff::Timestamp::from_second(utc).map_or(0, |t| tz.to_offset(t).seconds());
    let secs = utc.saturating_add(i64::from(offset));
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    if y < 1980 {
        return ((1 << 5) | 1, 0);
    }
    let year = u16::try_from(y.saturating_sub(1980).min(127)).unwrap_or(0);
    let date = (year << 9) | (m.to_u16() << 5) | d.to_u16();
    let time =
        ((rem / 3600).to_u16() << 11) | (((rem % 3600) / 60).to_u16() << 5) | ((rem % 60) / 2).to_u16();
    (date, time)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = doe
        .saturating_sub(doe / 1460)
        .saturating_add(doe / 36_524)
        .saturating_sub(doe / 146_096)
        .checked_div(365)
        .unwrap_or(0);
    let doy = doe.saturating_sub(
        yoe.saturating_mul(365)
            .saturating_add(yoe / 4)
            .saturating_sub(yoe / 100),
    );
    let mp = doy
        .saturating_mul(5)
        .saturating_add(2)
        .checked_div(153)
        .unwrap_or(0);
    let d = doy
        .saturating_sub(
            mp.saturating_mul(153)
                .saturating_add(2)
                .checked_div(5)
                .unwrap_or(0),
        )
        .saturating_add(1)
        .to_u32();
    let m = (if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    })
    .to_u32();
    let y = yoe
        .saturating_add(era.saturating_mul(400))
        .saturating_add(i64::from(m <= 2));
    (y, m, d)
}

fn unix_secs(t: Option<SystemTime>) -> Option<u32> {
    let secs = t?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    u32::try_from(secs).ok()
}

fn external_attrs(kind: Kind, mode: Option<u32>) -> u32 {
    let (type_bits, default_mode, dos) = match kind {
        Kind::Dir => (0o040_000, 0o755, 0x10),
        Kind::Symlink => (0o120_000, 0o777, 0),
        _ => (0o100_000, 0o644, 0),
    };
    ((type_bits | (mode.unwrap_or(default_mode) & 0o7777)) << 16) | dos
}

fn timestamp_extra(mtime: Option<u32>) -> Vec<u8> {
    let Some(secs) = mtime else {
        return Vec::new();
    };
    let mut v = vec![0x55, 0x54, 5, 0, 1];
    v.extend_from_slice(&secs.to_le_bytes());
    v
}

fn io_invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

fn version_needed(m: &Member, zip64: bool) -> u16 {
    if m.aes.is_some() {
        51
    } else if zip64 {
        45
    } else {
        20
    }
}

fn extras(m: &Member) -> Vec<u8> {
    let mut extra = timestamp_extra(m.unix_mtime);
    if let Some(aes) = m.aes {
        extra.extend_from_slice(&aes.record());
    }
    extra
}

fn deflate_into<O: Write>(
    out: O,
    level: u32,
    data: &mut dyn Read,
    crc: &mut flate2::Crc,
) -> io::Result<(O, u64)> {
    let mut enc = flate2::write::DeflateEncoder::new(out, flate2::Compression::new(level));
    let mut buf = vec![0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let n = data.read(&mut buf)?;
        if n == 0 {
            break;
        }
        crc.update(buf.get(..n).unwrap_or_default());
        len = len.saturating_add(n as u64);
        enc.write_all(buf.get(..n).unwrap_or_default())?;
    }
    Ok((enc.finish()?, len))
}

impl<W: Write> ZipStream<W> {
    fn local_header(&mut self, m: &Member, descriptor: bool) -> io::Result<()> {
        let mut extra = extras(m);
        if m.local_zip64 {
            extra.extend_from_slice(&[1, 0, 16, 0]);
            extra.extend_from_slice(&[0u8; 16]);
        }
        let (crc, csize, usize_) = match (descriptor, m.local_zip64) {
            (false, _) => (m.crc, m.compressed.to_u32(), m.size.to_u32()),
            (true, false) => (0, 0, 0),
            (true, true) => (0, U32_MAX.to_u32(), U32_MAX.to_u32()),
        };
        self.put32(LOCAL_SIG)?;
        self.put16(version_needed(m, m.local_zip64))?;
        self.put16(m.flags)?;
        self.put16(m.method)?;
        self.put16(m.dos.1)?;
        self.put16(m.dos.0)?;
        self.put32(crc)?;
        self.put32(csize)?;
        self.put32(usize_)?;
        self.put16(u16::try_from(m.name.len()).map_err(|_cause| io_invalid("name too long"))?)?;
        self.put16(extra.len().to_u16())?;
        self.out.write_all(&m.name)?;
        self.out.write_all(&extra)
    }

    fn new_member(&mut self, meta: &EntryMeta, name: Vec<u8>, method: u16, descriptor: bool) -> Member {
        let mut flags = if std::str::from_utf8(&name).is_ok() {
            FLAG_UTF8
        } else {
            0
        };
        if descriptor {
            flags |= FLAG_DESCRIPTOR;
        }
        let aes = (self.password.is_some() && meta.kind != Kind::Dir).then(|| AesField::written(method));
        if aes.is_some() {
            flags |= FLAG_ENCRYPTED;
        }
        let large = meta.size.is_none_or(|s| s >= U32_MAX);
        let mtime = meta.mtime.unwrap_or(SystemTime::UNIX_EPOCH);
        Member {
            name,
            flags,
            method: if aes.is_some() { zipaes::METHOD } else { method },
            aes,
            dos: dos_datetime(mtime),
            unix_mtime: unix_secs(meta.mtime),
            crc: 0,
            compressed: 0,
            size: 0,
            offset: self.out.count,
            external_attrs: external_attrs(meta.kind, meta.mode),
            local_zip64: descriptor && (large || self.force_zip64),
        }
    }

    fn small_member(&mut self, meta: &EntryMeta, name: Vec<u8>, body: &[u8]) -> io::Result<()> {
        let mut m = self.new_member(meta, name, METHOD_STORED, false);
        let mut crc = flate2::Crc::new();
        crc.update(body);
        m.size = body.len() as u64;
        let password = self.password.clone().filter(|_| m.aes.is_some());
        if password.is_some() {
            m.compressed = m.size.saturating_add(zipaes::Strength::Aes256.overhead());
        } else {
            m.crc = crc.sum();
            m.compressed = m.size;
        }
        self.local_header(&m, false)?;
        match password {
            Some(pw) => {
                let mut enc = Encryptor::new(&mut self.out, &pw)?;
                enc.write_all(body)?;
                enc.finish()?;
            }
            None => self.out.write_all(body)?,
        }
        self.members.push(m);
        Ok(())
    }

    fn file_member(&mut self, meta: &EntryMeta, data: &mut dyn Read) -> io::Result<()> {
        let mut m = self.new_member(meta, meta.path.clone(), METHOD_DEFLATE, true);
        self.local_header(&m, true)?;
        let start = self.out.count;
        let mut crc = flate2::Crc::new();
        let level = self.level;
        m.size = if let Some(pw) = self.password.clone() {
            let enc = Encryptor::new(&mut self.out, &pw)?;
            let (enc, len) = deflate_into(enc, level, data, &mut crc)?;
            enc.finish()?;
            len
        } else {
            let (_, len) = deflate_into(&mut self.out, level, data, &mut crc)?;
            m.crc = crc.sum();
            len
        };
        m.compressed = self.out.count.saturating_sub(start);
        if !m.local_zip64 && (m.size >= U32_MAX || m.compressed >= U32_MAX) {
            return Err(io_invalid("file grew past 4 GiB while being compressed"));
        }
        self.descriptor(&m)?;
        self.members.push(m);
        Ok(())
    }

    fn descriptor(&mut self, m: &Member) -> io::Result<()> {
        self.put32(DESCRIPTOR_SIG)?;
        self.put32(m.crc)?;
        if m.local_zip64 {
            self.put64(m.compressed)?;
            self.put64(m.size)
        } else {
            self.put32(m.compressed.to_u32())?;
            self.put32(m.size.to_u32())
        }
    }

    fn central_entry(&mut self, m: &Member) -> io::Result<()> {
        let big = |v: u64| v >= U32_MAX;
        let mut zip64 = Vec::new();
        for v in [m.size, m.compressed, m.offset] {
            if big(v) {
                zip64.extend_from_slice(&v.to_le_bytes());
            }
        }
        let mut extra = extras(m);
        if !zip64.is_empty() {
            extra.extend_from_slice(&[1, 0]);
            extra.extend_from_slice(&zip64.len().to_u16().to_le_bytes());
            extra.extend_from_slice(&zip64);
        }
        let clamp = |v: u64| if big(v) { U32_MAX.to_u32() } else { v.to_u32() };
        self.put32(CENTRAL_SIG)?;
        self.put16(VERSION_MADE_BY)?;
        self.put16(version_needed(m, m.local_zip64 || !zip64.is_empty()))?;
        self.put16(m.flags)?;
        self.put16(m.method)?;
        self.put16(m.dos.1)?;
        self.put16(m.dos.0)?;
        self.put32(m.crc)?;
        self.put32(clamp(m.compressed))?;
        self.put32(clamp(m.size))?;
        self.put16(m.name.len().to_u16())?;
        self.put16(extra.len().to_u16())?;
        self.put16(0)?;
        self.put16(0)?;
        self.put16(0)?;
        self.put32(m.external_attrs)?;
        self.put32(clamp(m.offset))?;
        self.out.write_all(&m.name)?;
        self.out.write_all(&extra)
    }

    fn end_of_directory(&mut self, start: u64, size: u64) -> io::Result<()> {
        let count = self.members.len() as u64;
        let needs64 = count >= 0xFFFF || start >= U32_MAX || size >= U32_MAX;
        if needs64 {
            let record_at = self.out.count;
            self.put32(EOCD64_SIG)?;
            self.put64(44)?;
            self.put16(VERSION_MADE_BY)?;
            self.put16(45)?;
            self.put32(0)?;
            self.put32(0)?;
            self.put64(count)?;
            self.put64(count)?;
            self.put64(size)?;
            self.put64(start)?;
            self.put32(LOCATOR64_SIG)?;
            self.put32(0)?;
            self.put64(record_at)?;
            self.put32(1)?;
        }
        self.put32(EOCD_SIG)?;
        self.put16(0)?;
        self.put16(0)?;
        let n16 = if needs64 { 0xFFFF } else { count.to_u16() };
        self.put16(n16)?;
        self.put16(n16)?;
        self.put32(if needs64 { U32_MAX.to_u32() } else { size.to_u32() })?;
        self.put32(if needs64 { U32_MAX.to_u32() } else { start.to_u32() })?;
        self.put16(0)
    }
}

impl<W: Write + Send> MemberWriter for ZipStream<W> {
    fn member(&mut self, meta: &EntryMeta, data: &mut dyn Read) -> io::Result<()> {
        match meta.kind {
            Kind::Dir => {
                let mut name = meta.path.clone();
                name.push(b'/');
                self.small_member(meta, name, &[])
            }
            Kind::Symlink => {
                let target = meta.link.clone().unwrap_or_default();
                self.small_member(meta, meta.path.clone(), &target)
            }
            _ => self.file_member(meta, data),
        }
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        let start = self.out.count;
        let members = std::mem::take(&mut self.members);
        for m in &members {
            self.central_entry(m)?;
        }
        let size = self.out.count.saturating_sub(start);
        self.members = members;
        self.end_of_directory(start, size)?;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn dos_dates_match_known_instants() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_709_642_096);
        let (date, time) = dos_datetime_in(&TimeZone::UTC, t);
        assert_eq!((date >> 9) + 1980, 2024);
        assert_eq!((date >> 5) & 0xF, 3);
        assert_eq!(date & 0x1F, 5);
        assert_eq!((time >> 11, (time >> 5) & 0x3F, (time & 0x1F) * 2), (12, 34, 56));
        assert_eq!(
            dos_datetime_in(&TimeZone::UTC, SystemTime::UNIX_EPOCH),
            ((1 << 5) | 1, 0),
            "before 1980 clamps"
        );
        let far = SystemTime::UNIX_EPOCH + Duration::from_secs(5_000_000_000);
        assert_eq!(
            dos_datetime_in(&TimeZone::UTC, far).0 >> 9,
            127,
            "after 2107 clamps"
        );
    }

    #[test]
    fn dos_dates_across_the_whole_range() {
        let dos =
            |secs: u64| dos_datetime_in(&TimeZone::UTC, SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        let at = |y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16| {
            (((y - 1980) << 9) | (mo << 5) | d, (h << 11) | (mi << 5) | (s / 2))
        };
        assert_eq!(dos(328_350_896), at(1980, 5, 28, 8, 34, 56));
        assert_eq!(dos(920_246_398), at(1999, 2, 28, 23, 59, 58));
        assert_eq!(dos(951_825_600), at(2000, 2, 29, 12, 0, 0));
        assert_eq!(dos(4_103_677_810), at(2100, 1, 15, 6, 30, 10));
        assert_eq!(dos(4_107_542_400), at(2100, 3, 1, 0, 0, 0));
        assert_eq!(dos(4_354_819_198), at(2107, 12, 31, 23, 59, 58));
        assert_eq!(dos(171_590_400), ((1 << 5) | 1, 0), "1975 clamps");
    }

    #[test]
    fn dos_dates_are_the_local_time_the_reader_turns_back() {
        let summer = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        for (secs, want) in [
            (1_719_835_200, (((2024 - 1980) << 9) | (7 << 5) | 1, 14 << 11)),
            (1_704_110_400, (((2024 - 1980) << 9) | (1 << 5) | 1, 13 << 11)),
        ] {
            let t = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
            let (date, time) = dos_datetime_in(&summer, t);
            assert_eq!((date, time), want);
            assert_eq!(crate::provider::archive::dos_to_time_in(&summer, date, time), t);
        }
        let west = TimeZone::fixed(jiff::tz::offset(-5));
        assert_eq!(
            dos_datetime_in(&west, SystemTime::UNIX_EPOCH + Duration::from_hours(264_387)),
            (((2000 - 1980) << 9) | (2 << 5) | 0x1C, 22 << 11),
            "the day before, in the west"
        );
    }

    #[test]
    fn a_stored_date_reads_back_as_the_same_moment_on_the_same_phone() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_hours(477_732);
        let (date, time) = dos_datetime(t);
        assert_eq!(crate::provider::archive::dos_to_time(date, time), t);
    }

    fn end_record_of(start: u64, size: u64) -> Vec<u8> {
        let mut zip = ZipStream::new(Vec::new(), 6, None);
        zip.end_of_directory(start, size).unwrap();
        zip.out.inner
    }

    #[test]
    fn a_directory_starting_or_reaching_past_4_gib_gets_a_zip64_end_record() {
        let zip64 = EOCD64_SIG.to_le_bytes();
        assert_eq!(end_record_of(5 << 30, 100)[..4], zip64);
        assert_eq!(end_record_of(100, 5 << 30)[..4], zip64);
        assert_eq!(end_record_of(100, 100)[..4], EOCD_SIG.to_le_bytes());
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_787), (2024, 3, 5));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn external_attributes_carry_type_and_mode() {
        assert_eq!(external_attrs(Kind::File, Some(0o600)) >> 16, 0o100_600);
        assert_eq!(external_attrs(Kind::Dir, None) >> 16, 0o040_755);
        assert_eq!(external_attrs(Kind::Dir, None) & 0xFF, 0x10);
        assert_eq!(external_attrs(Kind::Symlink, None) >> 16, 0o120_777);
    }
}
