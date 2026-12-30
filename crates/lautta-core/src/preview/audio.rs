// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::{Entry, Kind};
use crate::num::At as _;
use crate::num::Num as _;
use lofty::config::{apply_global_options, GlobalOptions, ParseOptions, ParsingMode};
use lofty::file::FileType;
use lofty::picture::PictureType;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::Tag;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};

pub const READ_BUDGET: u64 = 16 * 1024 * 1024;
const BLOCK: u64 = 64 * 1024;
const END_PROBES: usize = 4;
const MAX_TEXT_CHARS: usize = 200;
const FOLDER_COVER_STEMS: [&str; 3] = ["cover", "folder", "front"];
const FOLDER_COVER_EXTS: [&str; 3] = ["jpg", "jpeg", "png"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<u16>,
    pub track: Option<u32>,
    pub track_total: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioRead {
    pub tags: AudioTags,
    pub cover: Option<Vec<u8>>,
}

pub fn read_audio<R: Read + Seek>(reader: R, want_cover: bool) -> Option<AudioRead> {
    crate::panics::catch(move || parse(reader, want_cover))
        .ok()
        .flatten()
}

fn parse<R: Read + Seek>(mut reader: R, want_cover: bool) -> Option<AudioRead> {
    apply_global_options(GlobalOptions::new().allocation_limit(READ_BUDGET.to_usize()));
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(want_cover)
        .parsing_mode(ParsingMode::BestAttempt);
    let mut head = Vec::new();
    (&mut reader).take(BLOCK).read_to_end(&mut head).ok()?;
    reader.rewind().ok()?;
    let probe = Probe::new(reader).options(options).guess_file_type().ok()?;
    if mpeg_guessed_from_junk(probe.file_type(), &head) {
        return None;
    }
    let file = probe.read().ok()?;
    let mut tags: Vec<&Tag> = file.primary_tag().into_iter().collect();
    tags.extend(
        file.tags()
            .iter()
            .filter(|t| Some(t.tag_type()) != file.primary_tag().map(Tag::tag_type)),
    );
    Some(AudioRead {
        tags: merged(&tags),
        cover: want_cover.then(|| cover(&tags)).flatten(),
    })
}

fn mpeg_guessed_from_junk(guess: Option<FileType>, head: &[u8]) -> bool {
    matches!(guess, Some(FileType::Mpeg | FileType::Aac))
        && !head.starts_with(b"ID3")
        && FileType::from_buffer(head).is_none()
        && !two_mpeg_frames_after_junk(head)
}

fn two_mpeg_frames_after_junk(head: &[u8]) -> bool {
    (0..head.len().min(ParseOptions::DEFAULT_MAX_JUNK_BYTES + 1)).any(|i| {
        mpeg_frame_len(head.get(i..).unwrap_or_default()).is_some_and(|len| {
            head.get(i.saturating_add(len)..)
                .and_then(mpeg_frame_len)
                .is_some()
        })
    })
}

const MPEG_KBPS: [[u16; 15]; 5] = [
    [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ],
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

fn mpeg_frame_len(header: &[u8]) -> Option<usize> {
    let &[0xFF, b1, b2, _, ..] = header else {
        return None;
    };
    let (version, layer) = ((b1 >> 3) & 3, (b1 >> 1) & 3);
    let (kbps, rate, padding) = (
        (b2 >> 4) as usize,
        ((b2 >> 2) & 3) as usize,
        ((b2 >> 1) & 1) as usize,
    );
    if b1 & 0xE0 != 0xE0 || version == 1 || layer == 0 || kbps == 0 || kbps == 15 || rate == 3 {
        return None;
    }
    let mpeg1 = version == 3;
    let table = match (mpeg1, layer) {
        (true, 3) => 0,
        (true, 2) => 1,
        (true, _) => 2,
        (false, 3) => 3,
        _ => 4,
    };
    let bits_per_second = (MPEG_KBPS.at(table).at(kbps) as usize).saturating_mul(1000);
    let hz = [44_100, 48_000, 32_000].at(rate) >> [2, 0, 1, 0].at(version as usize);
    Some(match layer {
        3 => bits_per_second
            .saturating_mul(12)
            .checked_div(hz)
            .unwrap_or(0)
            .saturating_add(padding)
            .saturating_mul(4),
        2 => bits_per_second
            .saturating_mul(144)
            .checked_div(hz)
            .unwrap_or(0)
            .saturating_add(padding),
        _ if mpeg1 => bits_per_second
            .saturating_mul(144)
            .checked_div(hz)
            .unwrap_or(0)
            .saturating_add(padding),
        _ => bits_per_second
            .saturating_mul(72)
            .checked_div(hz)
            .unwrap_or(0)
            .saturating_add(padding),
    })
}

fn merged(tags: &[&Tag]) -> AudioTags {
    let text = |get: fn(&Tag) -> Option<std::borrow::Cow<'_, str>>| tags.iter().find_map(|t| clean(&get(t)?));
    AudioTags {
        title: text(Accessor::title),
        artist: text(Accessor::artist),
        album: text(Accessor::album),
        year: tags
            .iter()
            .find_map(|t| t.date().map(|d| d.year).filter(|y| (1..=9999).contains(y))),
        track: tags.iter().find_map(|t| t.track().filter(|n| *n > 0)),
        track_total: tags.iter().find_map(|t| t.track_total().filter(|n| *n > 0)),
    }
}

fn cover(tags: &[&Tag]) -> Option<Vec<u8>> {
    let pictures = || {
        tags.iter()
            .flat_map(|t| t.pictures())
            .filter(|p| !p.data().is_empty())
    };
    pictures()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures().next())
        .map(|p| p.data().to_vec())
}

fn shown(c: char) -> bool {
    !c.is_control() && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

#[must_use]
pub fn clean(raw: &str) -> Option<String> {
    let kept: String = raw
        .trim()
        .chars()
        .filter(|c| shown(*c))
        .take(MAX_TEXT_CHARS)
        .collect();
    let kept = kept.trim();
    (!kept.is_empty()).then(|| kept.to_owned())
}

#[must_use]
pub fn folder_cover(entries: &[Entry]) -> Option<&Entry> {
    let rank = |e: &Entry| -> Option<usize> {
        if e.kind != Kind::File {
            return None;
        }
        let name = std::str::from_utf8(&e.name).ok()?.to_ascii_lowercase();
        let (stem, ext) = name.rsplit_once('.')?;
        FOLDER_COVER_EXTS.contains(&ext).then_some(())?;
        FOLDER_COVER_STEMS.iter().position(|s| *s == stem)
    };
    entries
        .iter()
        .filter_map(|e| Some((rank(e)?, e)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, e)| e)
}

#[derive(Debug)]
pub struct RangeReader<F> {
    fetch: F,
    size: u64,
    pos: u64,
    blocks: HashMap<u64, Vec<u8>>,
    budget: u64,
    fetched: u64,
}

impl<F: FnMut(u64, usize) -> io::Result<Vec<u8>>> RangeReader<F> {
    pub fn new(size: u64, budget: u64, fetch: F) -> Self {
        Self {
            fetch,
            size,
            pos: 0,
            blocks: HashMap::new(),
            budget,
            fetched: 0,
        }
    }

    pub fn fetched(&self) -> u64 {
        self.fetched
    }

    fn block(&mut self, index: u64) -> io::Result<&[u8]> {
        if !self.blocks.contains_key(&index) {
            let start = index.saturating_mul(BLOCK);
            let want = BLOCK.min(self.size.saturating_sub(start));
            if self.fetched.saturating_add(want) > self.budget {
                return Err(io::Error::other("audio read budget spent"));
            }
            let mut data = Vec::with_capacity(want.to_usize());
            while (data.len() as u64) < want {
                let chunk = (self.fetch)(
                    start.saturating_add(data.len() as u64),
                    want.saturating_sub(data.len() as u64).to_usize(),
                )?;
                if chunk.is_empty() {
                    break;
                }
                let room = want.saturating_sub(data.len() as u64).to_usize();
                data.extend_from_slice(chunk.get(..chunk.len().min(room)).unwrap_or_default());
            }
            self.fetched = self.fetched.saturating_add(data.len() as u64);
            if (data.len() as u64) < want {
                self.size = start.saturating_add(data.len() as u64);
            }
            self.blocks.insert(index, data);
        }
        Ok(self.blocks.get(&index).map_or(&[][..], Vec::as_slice))
    }

    fn settle_end(&mut self) -> io::Result<u64> {
        for _ in 0..END_PROBES {
            let Some(last) = self.size.checked_sub(1).map(|b| b / BLOCK) else {
                break;
            };
            self.block(last)?;
            if self.size > last.saturating_mul(BLOCK) {
                break;
            }
        }
        Ok(self.size)
    }
}

impl<F: FnMut(u64, usize) -> io::Result<Vec<u8>>> Read for RangeReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let pos = self.pos;
        let data = self.block(pos / BLOCK)?;
        let from = (pos % BLOCK) as usize;
        let n = data.get(from..).unwrap_or_default().read(buf)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }
}

impl<F: FnMut(u64, usize) -> io::Result<Vec<u8>>> Seek for RangeReader<F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) if d < 0 => self.settle_end()?.checked_add_signed(d),
            SeekFrom::End(d) => self.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
#[path = "audio_tests.rs"]
mod tests;
