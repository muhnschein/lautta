// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::{
    clean, folder_cover, parse, read_audio, AudioTags, RangeReader, BLOCK, MAX_TEXT_CHARS, READ_BUDGET,
};
use crate::entry::{Entry, Kind};
use crate::num::Num as _;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
#[path = "../../tests/fixtures/audio.rs"]
#[allow(dead_code)]
mod fixtures;
use fixtures::{flac, jpeg, mp3, mp3_pictures};

fn tagged_mp3(cover: Option<&[u8]>) -> Vec<u8> {
    mp3(
        &[
            ("TIT2", "Harbour Lights"),
            ("TPE1", "The Ferry Pilots"),
            ("TALB", "Crossings"),
            ("TDRC", "2024-03-02"),
            ("TRCK", "3/11"),
        ],
        cover,
        8,
    )
}

fn ranged(data: &[u8], budget: u64) -> RangeReader<impl FnMut(u64, usize) -> io::Result<Vec<u8>> + '_> {
    RangeReader::new(data.len() as u64, budget, move |off, max| {
        let start = off.to_usize().min(data.len());
        Ok(data[start..(start + max).min(data.len())].to_vec())
    })
}

#[test]
fn mp3_tags_and_front_cover_are_read() {
    let art = jpeg(8, [200, 80, 40]);
    let read = read_audio(Cursor::new(tagged_mp3(Some(&art))), true).expect("parsed");
    assert_eq!(
        read.tags,
        AudioTags {
            title: Some("Harbour Lights".into()),
            artist: Some("The Ferry Pilots".into()),
            album: Some("Crossings".into()),
            year: Some(2024),
            track: Some(3),
            track_total: Some(11),
        }
    );
    assert_eq!(read.cover.as_deref(), Some(&art[..]));
}

#[test]
fn cover_is_left_out_when_not_wanted() {
    let read = read_audio(Cursor::new(tagged_mp3(Some(&jpeg(8, [1, 2, 3])))), false).expect("parsed");
    assert_eq!(read.cover, None);
    assert_eq!(read.tags.title.as_deref(), Some("Harbour Lights"));
}

#[test]
fn flac_vorbis_comments_and_picture_are_read() {
    let art = jpeg(8, [10, 200, 90]);
    let file = flac(
        &[
            "TITLE=Ice Road",
            "ARTIST=Lake Choir",
            "ALBUM=Winter",
            "DATE=1999",
            "TRACKNUMBER=7",
        ],
        Some(&art),
    );
    let read = read_audio(Cursor::new(file), true).expect("parsed");
    assert_eq!(read.tags.title.as_deref(), Some("Ice Road"));
    assert_eq!(read.tags.artist.as_deref(), Some("Lake Choir"));
    assert_eq!(read.tags.album.as_deref(), Some("Winter"));
    assert_eq!(read.tags.year, Some(1999));
    assert_eq!(read.tags.track, Some(7));
    assert_eq!(read.tags.track_total, None);
    assert_eq!(read.cover.as_deref(), Some(&art[..]));
}

#[test]
fn untagged_file_has_empty_tags_and_no_cover() {
    let read = read_audio(Cursor::new(mp3(&[], None, 8)), true).expect("parsed");
    assert_eq!(read.tags, AudioTags::default());
    assert_eq!(read.cover, None);
}

#[test]
fn not_audio_is_none() {
    assert_eq!(
        read_audio(Cursor::new(b"just some text, not audio".to_vec()), true),
        None
    );
}

#[test]
fn tag_text_is_plain_trimmed_and_capped() {
    assert_eq!(
        clean("  Harbour\u{0007} Lights \n"),
        Some("Harbour Lights".into())
    );
    assert_eq!(clean("\u{202E}evil\u{2066}"), Some("evil".into()));
    assert_eq!(clean(" \t\u{0000} "), None);
    assert_eq!(
        clean("emoji 👩\u{200D}🚀 stays"),
        Some("emoji 👩\u{200D}🚀 stays".into())
    );
    assert_eq!(
        clean(&"x".repeat(500)).map(|s| s.chars().count()),
        Some(MAX_TEXT_CHARS)
    );
    let read = read_audio(
        Cursor::new(mp3(&[("TIT2", "<b>bold</b>\u{001B}[31m")], None, 4)),
        false,
    )
    .unwrap();
    assert_eq!(
        read.tags.title.as_deref(),
        Some("<b>bold</b>[31m"),
        "markup kept as text"
    );
}

#[test]
fn bad_numbers_are_dropped() {
    let read = read_audio(
        Cursor::new(mp3(&[("TRCK", "0/0"), ("TDRC", "0000")], None, 4)),
        false,
    )
    .unwrap();
    assert_eq!(
        (read.tags.track, read.tags.track_total, read.tags.year),
        (None, None, None)
    );
}

#[test]
fn a_big_file_costs_only_its_tag_blocks() {
    let file = tagged_mp3(Some(&jpeg(64, [9, 9, 9])));
    let mut big = file;
    big.extend(std::iter::repeat_n(0u8, 20 * 1024 * 1024));
    let mut reader = ranged(&big, READ_BUDGET);
    let read = parse(&mut reader, true).expect("parsed");
    assert_eq!(read.tags.title.as_deref(), Some("Harbour Lights"));
    assert!(read.cover.is_some());
    assert!(
        reader.fetched() <= 4 * BLOCK,
        "fetched {} bytes",
        reader.fetched()
    );
}

#[test]
fn over_budget_read_fails_instead_of_fetching_more() {
    let art = vec![0xAB; 300 * 1024];
    let file = tagged_mp3(Some(&art));
    let mut reader = ranged(&file, 2 * BLOCK);
    assert_eq!(parse(&mut reader, true), None);
    assert!(reader.fetched() <= 2 * BLOCK);
}

#[test]
fn range_reader_reads_and_seeks_like_a_cursor() {
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let mut calls = 0;
    let mut r = RangeReader::new(data.len() as u64, u64::MAX, |off, max| {
        calls += 1;
        let s = off.to_usize();
        Ok(data[s..(s + max.min(1000)).min(data.len())].to_vec())
    });
    let mut buf = [0u8; 10];
    r.seek(SeekFrom::Start(70_000)).unwrap();
    r.read_exact(&mut buf).unwrap();
    assert_eq!(buf[..], data[70_000..70_010]);
    assert_eq!(r.seek(SeekFrom::End(-5)).unwrap(), 199_995);
    let mut tail = Vec::new();
    r.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, data[199_995..]);
    assert_eq!(r.seek(SeekFrom::Current(-100)).unwrap(), 199_900);
    r.seek(SeekFrom::Current(-300_000)).unwrap_err();
    assert_eq!(r.seek(SeekFrom::Start(500_000)).unwrap(), 500_000);
    assert_eq!(r.read(&mut buf).unwrap(), 0, "past the end reads nothing");
    assert_eq!(r.fetched(), BLOCK + (200_000 - 3 * BLOCK));
    r.seek(SeekFrom::Start(70_100)).unwrap();
    r.read_exact(&mut buf).unwrap();
    assert_eq!(
        r.fetched(),
        BLOCK + (200_000 - 3 * BLOCK),
        "kept block not fetched again"
    );
}

#[test]
fn range_reader_stops_at_an_early_end() {
    let data = vec![7u8; 1000];
    let mut r = RangeReader::new(5000, u64::MAX, |off, max| {
        let s = off.to_usize().min(data.len());
        Ok(data[s..(s + max).min(data.len())].to_vec())
    });
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    assert_eq!(all.len(), 1000);
}

#[test]
fn a_block_past_a_short_end_reads_as_end_of_file() {
    let data = [7u8; 10];
    let mut r = RangeReader::new(2 * BLOCK, u64::MAX, |off, max| {
        let s = off.to_usize().min(data.len());
        Ok(data[s..(s + max).min(data.len())].to_vec())
    });
    r.seek(SeekFrom::Start(BLOCK + 100)).unwrap();
    assert_eq!(r.read(&mut [0u8; 4]).unwrap(), 0);
    r.seek(SeekFrom::Start(5)).unwrap();
    assert_eq!(r.read(&mut [0u8; 4]).unwrap(), 4);
}

#[test]
fn a_server_that_claims_a_bigger_size_still_gives_tags_and_cover() {
    let art = jpeg(8, [200, 80, 40]);
    for frames in [8, 800] {
        let mut file = mp3(&[("TIT2", "Harbour Lights")], Some(&art), frames);
        let mut id3v1 = b"TAG".to_vec();
        id3v1.resize(33, 0);
        id3v1.extend_from_slice(b"The Ferry Pilots");
        id3v1.resize(128, 0);
        file.extend_from_slice(&id3v1);
        let claimed = file.len() as u64 + 30_000;
        let reader = RangeReader::new(claimed, READ_BUDGET, |off, max| {
            let start = off.to_usize().min(file.len());
            Ok(file[start..(start + max).min(file.len())].to_vec())
        });
        let read = read_audio(reader, true).expect("parsed");
        assert_eq!(
            read.tags.title.as_deref(),
            Some("Harbour Lights"),
            "{frames} frames"
        );
        assert_eq!(
            read.tags.artist.as_deref(),
            Some("The Ferry Pilots"),
            "{frames} frames"
        );
        assert_eq!(read.cover.as_deref(), Some(&art[..]), "{frames} frames");
    }
}

#[test]
fn the_true_end_of_a_short_file_is_found_from_its_last_blocks() {
    let data = vec![3u8; (3 * BLOCK).to_usize() + 10];
    let mut probes = Vec::new();
    let mut r = RangeReader::new(5 * BLOCK - 7, u64::MAX, |off, max| {
        probes.push(off / BLOCK);
        let s = off.to_usize().min(data.len());
        Ok(data[s..(s + max).min(data.len())].to_vec())
    });
    assert_eq!(r.seek(SeekFrom::End(-4)).unwrap(), 3 * BLOCK + 6);
    let mut tail = Vec::new();
    r.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, [3u8; 4]);
    drop(r);
    probes.dedup();
    assert_eq!(probes, [4, 3], "blocks fetched");
}

#[test]
fn a_wildly_wrong_size_costs_only_a_few_probes() {
    let data = [3u8; 100];
    let mut probes = Vec::new();
    let mut r = RangeReader::new(1000 * BLOCK, u64::MAX, |off, max| {
        probes.push(off / BLOCK);
        let s = off.to_usize().min(data.len());
        Ok(data[s..(s + max).min(data.len())].to_vec())
    });
    assert_eq!(
        r.seek(SeekFrom::End(0)).unwrap(),
        1000 * BLOCK,
        "the length alone fetches nothing"
    );
    assert_eq!(r.seek(SeekFrom::End(-1)).unwrap(), 996 * BLOCK - 1);
    drop(r);
    assert_eq!(probes, [999, 998, 997, 996], "blocks fetched");
}

#[test]
fn range_reader_passes_fetch_errors_on() {
    let mut r = RangeReader::new(100, u64::MAX, |_, _| Err(io::Error::other("gone")));
    r.read(&mut [0u8; 4]).unwrap_err();
}

fn file(name: &str) -> Entry {
    Entry::new(name.as_bytes(), Kind::File)
}

#[test]
fn folder_cover_prefers_cover_then_folder_then_front() {
    let names = |es: &[Entry]| folder_cover(es).map(|e| String::from_utf8_lossy(&e.name).into_owned());
    let mut es = vec![file("song.mp3"), file("Front.PNG"), file("folder.jpeg")];
    assert_eq!(names(&es).as_deref(), Some("folder.jpeg"));
    es.push(file("COVER.JPG"));
    assert_eq!(names(&es).as_deref(), Some("COVER.JPG"));
    assert_eq!(names(&[file("Front.PNG")]).as_deref(), Some("Front.PNG"));
    assert_eq!(
        names(&[file("cover.gif"), file("covers.jpg"), file("cover")]),
        None
    );
    assert_eq!(
        names(&[Entry::new(b"cover.jpg", Kind::Dir)]),
        None,
        "folders never"
    );
}

#[test]
fn a_field_missing_from_the_main_tag_comes_from_another_tag() {
    let mut file = mp3(&[("TIT2", "Ice Road")], None, 8);
    let field = |s: &str, n: usize| {
        let mut f = s.as_bytes().to_vec();
        f.resize(n, 0);
        f
    };
    file.extend_from_slice(b"TAG");
    for part in [
        field("", 30),
        field("", 30),
        field("Winter", 30),
        field("1999", 4),
        field("", 30),
    ] {
        file.extend_from_slice(&part);
    }
    file.push(255);
    let read = read_audio(Cursor::new(file), false).expect("parsed");
    assert_eq!(read.tags.title.as_deref(), Some("Ice Road"), "main tag first");
    assert_eq!(read.tags.album.as_deref(), Some("Winter"));
    assert_eq!(read.tags.year, Some(1999));
}

#[test]
fn the_front_cover_wins_over_earlier_pictures() {
    let (back, front) = (jpeg(8, [1, 1, 1]), jpeg(8, [250, 250, 250]));
    let file = mp3_pictures(&[], &[(4, &back), (3, &front)], 8);
    let read = read_audio(Cursor::new(file), true).expect("parsed");
    assert_eq!(read.cover.as_deref(), Some(&front[..]));
    let only_back = mp3_pictures(&[], &[(4, &back)], 8);
    let read = read_audio(Cursor::new(only_back), true).expect("parsed");
    assert_eq!(read.cover.as_deref(), Some(&back[..]), "no front: first picture");
}

#[test]
fn a_few_megabyte_cover_fits_the_budget() {
    const BUDGET: u64 = 16 * 1024 * 1024;
    assert_eq!(READ_BUDGET, BUDGET);
    let mut art = jpeg(8, [9, 9, 9]);
    art.resize(3 * 1024 * 1024, 0);
    let file = tagged_mp3(Some(&art));
    let mut reader = ranged(&file, READ_BUDGET);
    let read = parse(&mut reader, true).expect("parsed");
    assert_eq!(read.cover.map(|c| c.len()), Some(art.len()));
}

#[test]
fn the_last_block_costs_only_its_own_bytes() {
    let data = vec![5u8; BLOCK.to_usize() + 10];
    let mut r = ranged(&data, BLOCK + 10);
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    assert_eq!(all, data, "whole file within a budget of its size");
    assert_eq!(r.fetched(), BLOCK + 10);
}

#[test]
fn fetches_never_ask_past_the_block_and_extra_bytes_are_dropped() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 253) as u8).collect();
    let mut asked = Vec::new();
    let mut r = RangeReader::new(data.len() as u64, u64::MAX, |off, max| {
        asked.push((off, max));
        let s = off.to_usize();
        let n = if max > 1000 { 1000 } else { max + 50 };
        Ok(data[s..(s + n).min(data.len())].to_vec())
    });
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    assert_eq!(all, data);
    assert_eq!(r.fetched(), data.len() as u64);
    drop(r);
    for (off, max) in asked {
        let block_end = (off / BLOCK + 1) * BLOCK;
        assert!(
            off + max as u64 <= block_end.min(data.len() as u64),
            "asked {off}+{max}"
        );
    }
}

fn ogg_page(flags: u8, sequence: u32, packets: &[&[u8]]) -> Vec<u8> {
    let mut lacing = Vec::new();
    for packet in packets {
        lacing.extend(std::iter::repeat_n(255u8, packet.len() / 255));
        lacing.push((packet.len() % 255).to_u8());
    }
    let mut page = b"OggS\x00".to_vec();
    page.push(flags);
    page.extend_from_slice(&0u64.to_le_bytes());
    page.extend_from_slice(&0x1234u32.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&[0; 4]);
    page.push(lacing.len().to_u8());
    page.extend_from_slice(&lacing);
    for packet in packets {
        page.extend_from_slice(packet);
    }
    page
}

fn ogg(first_packet: &[u8], packet: &[u8], per_page: usize, bytes: usize) -> Vec<u8> {
    let mut out = ogg_page(0x02, 0, &[first_packet]);
    let page = vec![packet; per_page];
    for sequence in 1..=(bytes / (packet.len() * per_page)).to_u32() {
        out.extend(ogg_page(0, sequence, &page));
    }
    out
}

fn noise(bytes: usize) -> Vec<u8> {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    (0..bytes)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ((state >> 24) & 0xFF) as u8
        })
        .collect()
}

#[test]
fn an_ogg_stream_without_a_tag_reader_costs_only_its_first_block() {
    const SIZE: usize = 20 * 1024 * 1024;
    let mut flac_frame = vec![0xFF, 0xF8, 0x69, 0x08, 0x00, 0x00];
    flac_frame.resize(254, 0x5A);
    let flac_in_ogg = ogg(
        b"\x7fFLAC\x01\x00\x00\x01fLaC\x00\x00\x00\x22",
        &flac_frame,
        254,
        SIZE,
    );
    let theora = ogg(
        b"\x80theora\x03\x02\x01\x00\x28\x00\x11",
        &noise(254 * 255),
        1,
        SIZE,
    );
    let costs: Vec<_> = [("FLAC in Ogg", flac_in_ogg), ("Theora", theora)]
        .into_iter()
        .map(|(name, file)| {
            let mut reader = ranged(&file, READ_BUDGET);
            let unread = parse(&mut reader, true).is_none();
            (name, unread, reader.fetched())
        })
        .collect();
    assert!(
        costs
            .iter()
            .all(|(_, unread, fetched)| *unread && *fetched <= BLOCK),
        "(file, unread, bytes fetched): {costs:?}"
    );
}

#[test]
fn an_mp3_that_starts_with_a_frame_keeps_its_id3v1_tags() {
    let mut file = mp3(&[], None, 8).split_off(10);
    let mut id3v1 = b"TAG".to_vec();
    id3v1.extend_from_slice(b"Harbour Lights");
    id3v1.resize(128, 0);
    file.extend_from_slice(&id3v1);
    let read = read_audio(Cursor::new(file), false).expect("parsed");
    assert_eq!(read.tags.title.as_deref(), Some("Harbour Lights"));
}

fn padded_mp3(junk: &[u8]) -> Vec<u8> {
    let mut file = junk.to_vec();
    file.extend(mp3(&[], None, 8).split_off(10));
    let mut id3v1 = b"TAG".to_vec();
    id3v1.extend_from_slice(b"Harbour Lights");
    id3v1.resize(128, 0);
    file.extend_from_slice(&id3v1);
    file
}

#[test]
fn an_mp3_with_junk_before_its_first_frame_keeps_its_id3v1_tags() {
    for (name, junk) in [
        ("one zero", vec![0]),
        ("zeros", vec![0; 1000]),
        ("text", b"junk ".repeat(200)),
    ] {
        let file = padded_mp3(&junk);
        let mut reader = ranged(&file, READ_BUDGET);
        let read = parse(&mut reader, false);
        assert_eq!(
            read.and_then(|r| r.tags.title).as_deref(),
            Some("Harbour Lights"),
            "{name}"
        );
    }
}

#[test]
fn noise_with_one_mpeg_frame_header_costs_only_its_first_block() {
    let mut file = noise(20 * 1024 * 1024);
    file[100..104].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
    let mut reader = ranged(&file, READ_BUDGET);
    let unread = parse(&mut reader, false).is_none();
    assert!(
        unread && reader.fetched() <= BLOCK,
        "unread {unread}, fetched {}",
        reader.fetched()
    );
}

#[test]
fn mpeg_frame_lengths_follow_version_layer_bitrate_and_rate() {
    let cases: [([u8; 4], Option<usize>); 17] = [
        ([0xFF, 0xFB, 0x90, 0x64], Some(417)),
        ([0xFF, 0xF7, 0x10, 0x64], Some(68)),
        ([0xFF, 0xF5, 0x10, 0x64], Some(52)),
        ([0xFF, 0xF3, 0x92, 0x64], Some(262)),
        ([0xFF, 0xFB, 0x92, 0x64], Some(418)),
        ([0xFF, 0xFD, 0x90, 0x64], Some(522)),
        ([0xFF, 0xFD, 0x92, 0x64], Some(523)),
        ([0xFF, 0xFF, 0x90, 0x64], Some(312)),
        ([0xFF, 0xFF, 0x92, 0x64], Some(316)),
        ([0xFF, 0xF3, 0x90, 0x64], Some(261)),
        ([0xFF, 0xE3, 0x94, 0x64], Some(480)),
        ([0xFF, 0xEB, 0x90, 0x64], None),
        ([0xFF, 0xF9, 0x90, 0x64], None),
        ([0xFF, 0xFB, 0x00, 0x64], None),
        ([0xFF, 0xFB, 0xF0, 0x64], None),
        ([0xFF, 0xFB, 0x9C, 0x64], None),
        ([0xFF, 0x1B, 0x90, 0x64], None),
    ];
    for (header, want) in cases {
        assert_eq!(super::mpeg_frame_len(&header), want, "{header:02X?}");
    }
    assert_eq!(
        super::mpeg_frame_len(&[0xFE, 0xFB, 0x90, 0x64]),
        None,
        "no sync byte"
    );
    assert_eq!(
        super::mpeg_frame_len(&[0xFF, 0xFB, 0x90]),
        None,
        "header cut short"
    );
}

#[test]
fn two_frames_count_after_up_to_1024_bytes_of_junk_and_not_after_more() {
    let frame = |n: usize| {
        let mut f = vec![0xFF, 0xFB, 0x90, 0x64];
        f.resize(n, 0);
        f
    };
    let after = |junk: usize| [vec![0; junk], frame(417), frame(417)].concat();
    assert!(super::two_mpeg_frames_after_junk(&after(1024)));
    assert!(!super::two_mpeg_frames_after_junk(&after(1025)));
}
