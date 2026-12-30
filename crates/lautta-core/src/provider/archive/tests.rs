// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use crate::num::Num as _;
use crate::provider::memory::MemoryProvider;
use crate::provider::{list_all, no_progress, read_all};
use std::io::Cursor;
use std::time::Duration;

fn vp(s: &str) -> VPath {
    VPath::parse(s.as_bytes()).unwrap_or_default()
}

fn noise(len: usize, mut seed: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 24) & 0xFF) as u8
        })
        .collect()
}

fn zip_bytes(files: &[(&str, &[u8])], method: zip::CompressionMethod) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(method)
        .unix_permissions(0o640);
    for (name, data) in files {
        if name.ends_with('/') {
            w.add_directory(*name, opts).unwrap();
        } else {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
    }
    w.finish().unwrap().into_inner()
}

fn tar_add(b: &mut tar::Builder<Vec<u8>>, name: &str, data: &[u8], kind: tar::EntryType) {
    let mut h = tar::Header::new_gnu();
    h.set_size(data.len() as u64);
    h.set_mode(0o644);
    h.set_mtime(1_700_000_000);
    h.set_entry_type(kind);
    h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    h.set_cksum();
    b.append(&h, data).unwrap();
}

fn tar_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let kind = if name.ends_with('/') {
            tar::EntryType::Directory
        } else {
            tar::EntryType::Regular
        };
        tar_add(&mut b, name, data, kind);
    }
    b.into_inner().unwrap()
}

fn compressed(comp: Compression, data: &[u8]) -> Vec<u8> {
    match comp {
        Compression::None => data.to_vec(),
        Compression::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        Compression::Bzip2 => {
            let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        Compression::Xz => {
            let mut e = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        Compression::Zstd => {
            ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
        }
    }
}

fn sevenz_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    for (name, data) in files {
        let is_dir = name.ends_with('/');
        let mut entry = sevenz_rust2::ArchiveEntry::new();
        entry.name = name.trim_end_matches('/').to_owned();
        entry.has_stream = !is_dir;
        entry.is_directory = is_dir;
        let reader = (!is_dir).then_some(*data);
        w.push_archive_entry(entry, reader).unwrap();
    }
    w.finish().unwrap().into_inner()
}

async fn open_named(name: &str, data: &[u8], cache: &Path) -> Result<ArchiveProvider> {
    let mem = MemoryProvider::default();
    mem.add_file(name, data, 0);
    ArchiveProvider::open(
        Arc::new(mem),
        vp(name),
        cache.to_path_buf(),
        Room::default(),
        None,
    )
    .await
}

async fn read_entry(p: &ArchiveProvider, path: &str) -> Vec<u8> {
    let h = p.open_read(&vp(path), Lane::Bulk).await.unwrap();
    read_all(h.as_ref(), 1 << 30).await.unwrap()
}

fn names(entries: &[Entry]) -> Vec<String> {
    let mut v: Vec<String> = entries.iter().map(Entry::display_name).collect();
    v.sort();
    v
}

const SAMPLE: [(&str, &[u8]); 3] = [
    ("top.txt", b"top level"),
    ("docs/readme.md", b"# hello"),
    ("docs/deep/er/file.bin", b"\x00\x01\x02\x03"),
];

#[tokio::test]
async fn zip_lists_with_implicit_directories_and_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&SAMPLE, zip::CompressionMethod::Deflated);
    let p = open_named("a.zip", &data, tmp.path()).await.unwrap();
    assert_eq!(p.format(), ArchiveFormat::Zip);
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(names(&root), ["docs", "top.txt"]);
    let docs = root.iter().find(|e| e.name == b"docs").unwrap();
    assert_eq!(docs.kind, Kind::Dir, "implicit directory");
    let inner = list_all(&p, &vp("docs"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&inner), ["deep", "readme.md"]);
    let st = p
        .stat(&vp("docs/readme.md"), false, Lane::Interactive)
        .await
        .unwrap();
    assert_eq!((st.kind, st.size, st.mode), (Kind::File, Some(7), Some(0o640)));
    assert!(st.modified.is_some());
    assert_eq!(read_entry(&p, "docs/deep/er/file.bin").await, [0, 1, 2, 3]);
    assert_eq!(read_entry(&p, "top.txt").await, b"top level");
}

#[tokio::test]
async fn zip_needs_only_ranged_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let blobs: Vec<Vec<u8>> = (0..40).map(|i| noise(100_000, 7 + i)).collect();
    let names_list: Vec<String> = (0..40).map(|i| format!("dir/f{i:02}.bin")).collect();
    let files: Vec<(&str, &[u8])> = names_list
        .iter()
        .zip(&blobs)
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let data = zip_bytes(&files, zip::CompressionMethod::Stored);
    let total_blocks = data.len() as u64 / BLOCK;
    assert!(total_blocks > 50);
    let p = open_named("big.zip", &data, tmp.path()).await.unwrap();
    let after_open = p.source_reads();
    assert!(
        after_open <= 3,
        "opening read {after_open} ranges of {total_blocks} blocks"
    );
    assert_eq!(
        list_all(&p, &vp("dir"), Lane::Interactive).await.unwrap().len(),
        40
    );
    assert_eq!(p.source_reads(), after_open, "listing is served from the index");
    assert_eq!(read_entry(&p, "dir/f20.bin").await, blobs[20]);
    let after_read = p.source_reads() - after_open;
    assert!(
        (1..=4).contains(&after_read),
        "one 100 kB entry cost {after_read} reads"
    );
}

#[tokio::test]
async fn zip_corruption_is_detected() {
    let tmp = tempfile::tempdir().unwrap();
    let mut data = zip_bytes(&[("f.txt", b"abcdefghij")], zip::CompressionMethod::Stored);
    let at = data.windows(10).position(|w| w == b"abcdefghij").unwrap();
    data[at + 3] ^= 0xFF;
    let p = open_named("c.zip", &data, tmp.path()).await.unwrap();
    let h = p.open_read(&vp("f.txt"), Lane::Bulk).await;
    assert_eq!(h.err().map(|e| e.kind), Some(ErrorKind::ProtocolError));
}

#[tokio::test]
async fn truncated_zip_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&SAMPLE, zip::CompressionMethod::Deflated);
    let err = open_named("t.zip", &data[..data.len() - 30], tmp.path())
        .await
        .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::ProtocolError));
}

#[tokio::test]
async fn plain_tar_is_indexed_through_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let big = noise(3_000_000, 3);
    let files: Vec<(&str, &[u8])> = vec![
        ("a/", b""),
        ("a/small.txt", b"small"),
        ("big.bin", &big),
        ("z/last.txt", b"last"),
    ];
    let data = tar_bytes(&files);
    let p = open_named("x.tar", &data, tmp.path()).await.unwrap();
    assert_eq!(p.format(), ArchiveFormat::Tar(Compression::None));
    assert!(p.source_reads() < 12, "headers only: {} reads", p.source_reads());
    assert_eq!(read_entry(&p, "a/small.txt").await, b"small");
    assert_eq!(read_entry(&p, "z/last.txt").await, b"last");
    let before = p.source_reads();
    assert!(read_entry(&p, "big.bin").await == big);
    let reads = p.source_reads() - before;
    assert!((1..=4).contains(&reads), "3 MB cost {reads} reads");
}

#[tokio::test]
async fn a_large_zip_entry_is_read_in_large_pieces() {
    let tmp = tempfile::tempdir().unwrap();
    let big = noise(3_000_000, 5);
    let data = zip_bytes(&[("big.jpg", &big)], zip::CompressionMethod::Deflated);
    let p = open_named("x.zip", &data, tmp.path()).await.unwrap();
    let before = p.source_reads();
    assert!(read_entry(&p, "big.jpg").await == big);
    let reads = p.source_reads() - before;
    assert!((1..=4).contains(&reads), "3 MB cost {reads} reads");
}

#[tokio::test]
async fn compressed_tars_download_index_and_stream() {
    for (comp, name) in [
        (Compression::Gzip, "x.tar.gz"),
        (Compression::Bzip2, "x.tar.bz2"),
        (Compression::Xz, "x.tar.xz"),
        (Compression::Zstd, "x.tar.zst"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let data = compressed(comp, &tar_bytes(&SAMPLE));
        let p = open_named(name, &data, &cache).await.unwrap();
        assert_eq!(p.format(), ArchiveFormat::Tar(comp), "{name}");
        assert_eq!(p.source_reads(), 0);
        assert_eq!(read_entry(&p, "docs/readme.md").await, b"# hello", "{name}");
        assert_eq!(read_entry(&p, "top.txt").await, b"top level", "{name}");
        assert_eq!(
            read_entry(&p, "docs/deep/er/file.bin").await,
            [0, 1, 2, 3],
            "{name}"
        );
        assert_eq!(
            std::fs::read_dir(&cache).unwrap().count(),
            1,
            "downloaded copy kept while open"
        );
        drop(p);
        assert_eq!(
            std::fs::read_dir(&cache).unwrap().count(),
            0,
            "cache file removed on close"
        );
    }
}

#[tokio::test]
async fn compressed_tar_is_recognised_without_tar_extension() {
    let tmp = tempfile::tempdir().unwrap();
    let data = compressed(Compression::Gzip, &tar_bytes(&SAMPLE));
    let p = open_named("backup.dat", &data, tmp.path()).await.unwrap();
    assert_eq!(p.format(), ArchiveFormat::Tar(Compression::Gzip));
}

#[tokio::test]
async fn single_compressed_files_open_as_one_file() {
    let text = noise(300_000, 11);
    for (comp, name, inner) in [
        (Compression::Gzip, "log.gz", "log"),
        (Compression::Bzip2, "notes.txt.bz2", "notes.txt"),
        (Compression::Xz, "dump.sql.xz", "dump.sql"),
        (Compression::Zstd, "data.json.zst", "data.json"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let p = open_named(name, &compressed(comp, &text), &cache).await.unwrap();
        assert_eq!(p.format(), ArchiveFormat::Single(comp), "{name}");
        let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
        assert_eq!(names(&root), [inner], "{name}");
        assert_eq!(root[0].size, Some(text.len() as u64), "{name}");
        assert_eq!(read_entry(&p, inner).await, text, "{name}");
        assert_eq!(read_entry(&p, inner).await, text, "{name}: read again");
        drop(p);
        assert_eq!(
            std::fs::read_dir(&cache).unwrap().count(),
            0,
            "cache file removed on close"
        );
    }
}

fn in_two_streams(comp: Compression, data: &[u8]) -> Vec<u8> {
    let (head, tail) = data.split_at(data.len() / 2);
    let mut out = compressed(comp, head);
    out.extend(compressed(comp, tail));
    out
}

#[tokio::test]
async fn files_compressed_in_several_streams_open_whole() {
    let text = noise(300_000, 7);
    let tar = tar_bytes(&[("a.bin", &text), ("b.txt", b"after the cut")]);
    for (comp, ext) in [
        (Compression::Gzip, "gz"),
        (Compression::Bzip2, "bz2"),
        (Compression::Xz, "xz"),
        (Compression::Zstd, "zst"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let p = open_named(&format!("log.{ext}"), &in_two_streams(comp, &text), tmp.path())
            .await
            .unwrap();
        assert_eq!(p.format(), ArchiveFormat::Single(comp), "{ext}");
        let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
        assert_eq!(root[0].size, Some(text.len() as u64), "{ext}");
        assert_eq!(read_entry(&p, "log").await, text, "{ext}");
        let p = open_named(&format!("t.tar.{ext}"), &in_two_streams(comp, &tar), tmp.path())
            .await
            .unwrap();
        assert_eq!(read_entry(&p, "b.txt").await, b"after the cut", "{ext}");
    }
}

#[tokio::test]
async fn a_damaged_later_part_is_never_left_out_in_silence() {
    let lines = b"line A\nline B\n";
    let tar = tar_bytes(&[("a.txt", b"aaaa"), ("b.txt", b"bbbb")]);
    for (comp, ext) in [
        (Compression::Gzip, "gz"),
        (Compression::Bzip2, "bz2"),
        (Compression::Xz, "xz"),
        (Compression::Zstd, "zst"),
    ] {
        for (name, whole, cut) in [
            (format!("log.{ext}"), &lines[..], 7),
            (format!("t.tar.{ext}"), &tar, 1024),
        ] {
            let first = compressed(comp, &whole[..cut]);
            let second = compressed(comp, &whole[cut..]);
            for at in [0, second.len() - 5] {
                let mut data = [&first[..], &second].concat();
                data[first.len() + at] ^= 1;
                let tmp = tempfile::tempdir().unwrap();
                let err = open_named(&name, &data, tmp.path()).await.err();
                assert_eq!(
                    err.map(|e| e.kind),
                    Some(ErrorKind::ProtocolError),
                    "{name} at {at} of its second part"
                );
            }
        }
    }
}

const PACKED_TARS: [(Compression, &str); 4] = [
    (Compression::Gzip, "t.tar.gz"),
    (Compression::Bzip2, "t.tar.bz2"),
    (Compression::Xz, "t.tar.xz"),
    (Compression::Zstd, "t.tar.zst"),
];

fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

#[tokio::test]
async fn a_packed_tar_that_does_not_match_its_checksum_is_refused() {
    let tar = tar_bytes(&[
        ("a.txt", b"first"),
        ("noise.bin", &noise(300_000, 7)),
        ("z.txt", b"last"),
    ]);
    for (comp, name) in PACKED_TARS {
        let good = match comp {
            Compression::Gzip => gzip_stored(&tar),
            _ => compressed(comp, &tar),
        };
        for at in [good.len() / 2, good.len() - 5] {
            let tmp = tempfile::tempdir().unwrap();
            let mut data = good.clone();
            data[at] ^= 0x55;
            data[at + 1] ^= 0xaa;
            let err = open_named(name, &data, tmp.path()).await.err();
            assert_eq!(
                err.map(|e| e.kind),
                Some(ErrorKind::ProtocolError),
                "{name} at {at} of {}",
                good.len()
            );
        }
    }
}

#[tokio::test]
async fn a_tar_with_a_garbled_header_counts_as_damaged() {
    let mut tar = tar_bytes(&[("a.txt", b"first"), ("z.txt", b"last")]);
    tar[1024 + 100..1536].fill(0xff);
    for (comp, name) in PACKED_TARS.into_iter().chain([(Compression::None, "t.tar")]) {
        let tmp = tempfile::tempdir().unwrap();
        let err = open_named(name, &compressed(comp, &tar), tmp.path()).await.err();
        assert_eq!(err.map(|e| e.kind), Some(ErrorKind::ProtocolError), "{name}");
    }
}

#[tokio::test]
async fn a_packed_tar_with_something_after_its_end_still_opens() {
    let tar = tar_bytes(&[("a.txt", b"first"), ("z.txt", b"last")]);
    for (comp, name, tail) in [
        (Compression::Gzip, "t.tar.gz", &[0u8; 512][..]),
        (Compression::Gzip, "t.tar.gz", b"signature"),
        (Compression::Gzip, "t.tar.gz", b"\x1fsignature"),
        (Compression::Gzip, "t.tar.gz", b"\x1f\x8b\x08signature"),
        (Compression::Bzip2, "t.tar.bz2", &[0u8; 512]),
        (Compression::Bzip2, "t.tar.bz2", b"signature"),
        (Compression::Bzip2, "t.tar.bz2", b"Backup signature"),
        (Compression::Bzip2, "t.tar.bz2", b"BZh9signature"),
        (Compression::Xz, "t.tar.xz", &[0u8; 512]),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut data = compressed(comp, &tar);
        data.extend_from_slice(tail);
        let p = open_named(name, &data, tmp.path()).await.unwrap();
        assert_eq!(read_entry(&p, "z.txt").await, b"last", "{name}");
    }
}

#[tokio::test]
async fn a_packed_tar_padded_by_more_than_the_header_limit_opens() {
    let mut tar = tar_bytes(&[("a.txt", b"first")]);
    tar.resize(tar.len() + 3_000_000, 0);
    let tmp = tempfile::tempdir().unwrap();
    let p = open_named("t.tar.gz", &compressed(Compression::Gzip, &tar), tmp.path())
        .await
        .unwrap();
    assert_eq!(read_entry(&p, "a.txt").await, b"first");
}

#[tokio::test]
async fn corrupt_single_compressed_file_fails_to_open() {
    let tmp = tempfile::tempdir().unwrap();
    let data = compressed(Compression::Gzip, &noise(100_000, 3));
    let err = open_named("log.gz", &data[..data.len() / 2], tmp.path())
        .await
        .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::ProtocolError));
}

#[test]
fn single_name_drops_only_the_compression_extension() {
    for (archive, inner) in [
        ("log.gz", "log"),
        ("A.TXT.GZ", "A.TXT"),
        ("x.gzip", "x"),
        ("x.bz2", "x"),
        ("x.xz", "x"),
        ("x.zst", "x"),
        ("x.zstd", "x"),
        (".gz", ".gz"),
        ("data", "data"),
        ("pic.svgz", "pic.svgz"),
    ] {
        assert_eq!(single_name(archive.as_bytes()), inner.as_bytes(), "{archive}");
    }
}

#[tokio::test]
async fn sevenz_lists_and_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let files: [(&str, &[u8]); 4] = [
        ("docs/", b""),
        ("docs/readme.md", b"# hello"),
        ("top.txt", b"top level"),
        ("empty.txt", b""),
    ];
    let data = sevenz_bytes(&files);
    let p = open_named("a.7z", &data, tmp.path()).await.unwrap();
    assert_eq!(p.format(), ArchiveFormat::SevenZ);
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(names(&root), ["docs", "empty.txt", "top.txt"]);
    assert_eq!(read_entry(&p, "docs/readme.md").await, b"# hello");
    assert_eq!(read_entry(&p, "top.txt").await, b"top level");
    assert!(read_entry(&p, "empty.txt").await.is_empty());
}

fn hostile_entries() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("../evil.txt", b"x"),
        ("/abs/evil.txt", b"x"),
        ("a/../../evil.txt", b"x"),
        ("C:/evil.txt", b"x"),
        ("win\\..\\evil.txt", b"x"),
        ("good/ok.txt", b"fine"),
        ("./dotted.txt", b"dot"),
    ]
}

fn assert_only_safe(p: &ArchiveProvider) {
    let paths: Vec<String> = p.entries().iter().map(|e| e.path.display()).collect();
    assert_eq!(paths, ["dotted.txt", "good", "good/ok.txt"]);
    assert_eq!(p.skipped_entries(), 5);
    let skipped: Vec<String> = p
        .skipped_names()
        .iter()
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect();
    assert_eq!(
        skipped,
        [
            "../evil.txt",
            "/abs/evil.txt",
            "a/../../evil.txt",
            "C:/evil.txt",
            "win\\..\\evil.txt"
        ]
    );
}

#[tokio::test]
async fn tar_path_traversal_entries_are_not_indexed() {
    let tmp = tempfile::tempdir().unwrap();
    let p = open_named("h.tar", &tar_bytes(&hostile_entries()), tmp.path())
        .await
        .unwrap();
    assert_only_safe(&p);
    let miss = p.open_read(&vp("evil.txt"), Lane::Bulk).await;
    assert_eq!(miss.err().map(|e| e.kind), Some(ErrorKind::NotFound));
    assert_eq!(read_entry(&p, "good/ok.txt").await, b"fine");
}

#[tokio::test]
async fn zip_path_traversal_entries_are_not_indexed() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&hostile_entries(), zip::CompressionMethod::Deflated);
    let p = open_named("h.zip", &data, tmp.path()).await.unwrap();
    assert_only_safe(&p);
}

#[test]
fn sanitize_cases() {
    assert_eq!(sanitize(b"a/b"), Some(vp("a/b")));
    assert_eq!(sanitize(b"./a//b/"), Some(vp("a/b")));
    for bad in [&b"../a"[..], b"a/..", b"/a", b"a\\..\\b", b"c:\\x", b"a\0b"] {
        assert_eq!(sanitize(bad), None, "{}", String::from_utf8_lossy(bad));
    }
    assert_eq!(
        sanitize(b"..a/b..").map(|p| p.display()),
        Some("..a/b..".to_owned())
    );
}

#[test]
fn link_resolution_stays_inside() {
    assert_eq!(resolve_link(&vp("a/b"), b"../c"), Some(vp("a/c")));
    assert_eq!(resolve_link(&vp("a"), b"/etc/x"), Some(vp("etc/x")));
    assert_eq!(resolve_link(&vp("a"), b"../../x"), None);
    assert_eq!(resolve_link(&vp(""), b"./y/./z"), Some(vp("y/z")));
}

#[tokio::test]
async fn conflicting_entries_are_skipped_and_later_duplicates_win() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tar_bytes(&[
        ("dir/file", b"1"),
        ("dir", b"a file where a folder is"),
        ("same.txt", b"old"),
        ("same.txt", b"newer"),
        ("same.txt/child", b"under a file"),
    ]);
    let p = open_named("c.tar", &data, tmp.path()).await.unwrap();
    assert_eq!(p.skipped_entries(), 2);
    assert_eq!(p.skipped_names(), [b"dir".to_vec(), b"same.txt/child".to_vec()]);
    assert_eq!(read_entry(&p, "same.txt").await, b"newer");
    assert_eq!(read_entry(&p, "dir/file").await, b"1");
}

#[tokio::test]
async fn tar_times_out_of_range_list_without_time() {
    let mut b = tar::Builder::new(Vec::new());
    tar_add(&mut b, "ok.txt", b"1", tar::EntryType::Regular);
    let negative = [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x80, 0x0d, 0x5c, 0x80, 0x20,
    ];
    for (name, mtime) in [("negative.txt", negative), ("huge.txt", [0xff; 12])] {
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_entry_type(tar::EntryType::Regular);
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.as_old_mut().mtime = mtime;
        h.set_cksum();
        b.append(&h, &b"1"[..]).unwrap();
    }
    let tar = b.into_inner().unwrap();
    for (name, data) in [
        ("t.tar", tar.clone()),
        ("t.tar.gz", compressed(Compression::Gzip, &tar)),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let p = open_named(name, &data, tmp.path()).await.unwrap();
        let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
        let modified = |n: &str| root.iter().find(|e| e.name == n.as_bytes()).unwrap().modified;
        assert_eq!(
            modified("ok.txt"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "{name}"
        );
        assert_eq!(modified("negative.txt"), None, "{name}");
        assert_eq!(modified("huge.txt"), None, "{name}");
        assert_eq!(read_entry(&p, "negative.txt").await, b"1", "{name}");
    }
}

#[tokio::test]
async fn tar_symlinks_resolve_inside_the_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    tar_add(&mut b, "real/", b"", tar::EntryType::Directory);
    tar_add(&mut b, "real/f.txt", b"payload", tar::EntryType::Regular);
    for (name, target) in [("link", "real"), ("dangling", "nowhere"), ("escape", "../../x")] {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, name, target).unwrap();
    }
    let p = open_named("l.tar", &b.into_inner().unwrap(), tmp.path())
        .await
        .unwrap();
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    let find = |n: &str| root.iter().find(|e| e.name == n.as_bytes()).unwrap().clone();
    assert_eq!(find("link").target_kind, Kind::Dir);
    assert!(find("link").is_dir());
    assert!(find("dangling").flags.contains(EntryFlags::TARGET_UNKNOWN));
    assert!(find("escape").flags.contains(EntryFlags::TARGET_UNKNOWN));
    assert_eq!(p.read_link(&vp("link")).await.unwrap(), b"real");
    let st = p.stat(&vp("link"), true, Lane::Interactive).await.unwrap();
    assert_eq!((st.kind, st.name.as_slice()), (Kind::Dir, &b"link"[..]));
    let through = p.stat(&vp("link/f.txt"), false, Lane::Interactive).await.unwrap();
    assert_eq!((through.kind, through.size), (Kind::File, Some(7)));
    assert_eq!(
        p.read_link(&vp("real")).await.err().map(|e| e.kind),
        Some(ErrorKind::InvalidArgument)
    );
}

#[tokio::test]
async fn files_listed_through_a_folder_link_in_a_tar_open() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    tar_add(&mut b, "real/", b"", tar::EntryType::Directory);
    tar_add(&mut b, "real/f.txt", b"payload", tar::EntryType::Regular);
    tar_add(&mut b, "real/sub/g.txt", b"deeper", tar::EntryType::Regular);
    tar_add(&mut b, "deep/", b"", tar::EntryType::Directory);
    for (name, target) in [
        ("link", "real"),
        ("abs", "/real"),
        ("hop", "link"),
        ("deep/back", "../real"),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, name, target).unwrap();
    }
    let p = open_named("l.tar", &b.into_inner().unwrap(), tmp.path())
        .await
        .unwrap();
    let listed = list_all(&p, &vp("link"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&listed), ["f.txt", "sub"]);
    let opened = p.open_read(&vp("link/f.txt"), Lane::Bulk).await;
    assert!(opened.is_ok(), "listed but can't be opened: {:?}", opened.err());
    assert_eq!(read_entry(&p, "abs/sub/g.txt").await, b"deeper");
    assert_eq!(read_entry(&p, "hop/sub/g.txt").await, b"deeper");
    assert_eq!(read_entry(&p, "deep/back/f.txt").await, b"payload");
    let sub = list_all(&p, &vp("link/sub"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&sub), ["g.txt"]);
}

#[tokio::test]
async fn a_tar_link_loop_through_folders_stops() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    for (name, target) in [("a", "b/x"), ("b", "a/x")] {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, name, target).unwrap();
    }
    let p = open_named("loop.tar", &b.into_inner().unwrap(), tmp.path())
        .await
        .unwrap();
    let err = p.stat(&vp("a/y"), false, Lane::Interactive).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArgument);
}

#[tokio::test]
async fn tar_links_resolve_up_to_eight_hops() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    tar_add(&mut b, "real/f.txt", b"payload", tar::EntryType::Regular);
    for i in 1..=9 {
        let target = if i == 1 {
            "real".to_owned()
        } else {
            format!("l{}", i - 1)
        };
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, format!("l{i}"), target).unwrap();
    }
    let p = open_named("chain.tar", &b.into_inner().unwrap(), tmp.path())
        .await
        .unwrap();
    assert_eq!(read_entry(&p, "l8/f.txt").await, b"payload");
    let err = p
        .stat(&vp("l9/f.txt"), false, Lane::Interactive)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArgument);
}

#[tokio::test]
async fn a_tar_hard_link_reads_as_the_file_it_links_to() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    tar_add(&mut b, "a.txt", b"payload", tar::EntryType::Regular);
    tar_add(&mut b, "d/", b"", tar::EntryType::Directory);
    for (name, target) in [("b.txt", "a.txt"), ("lost.txt", "missing.txt"), ("d.lnk", "d")] {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Link);
        h.set_size(0);
        b.append_link(&mut h, name, target).unwrap();
    }
    let p = open_named("h.tar", &b.into_inner().unwrap(), tmp.path())
        .await
        .unwrap();
    let st = p.stat(&vp("b.txt"), true, Lane::Interactive).await.unwrap();
    assert_eq!((st.kind, st.size), (Kind::File, Some(7)));
    assert_eq!(read_entry(&p, "b.txt").await, b"payload");
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert_eq!(
        names(&root),
        ["a.txt", "b.txt", "d"],
        "links to nothing or to a folder are left out"
    );
}

#[tokio::test]
async fn read_only_and_capabilities() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&SAMPLE, zip::CompressionMethod::Deflated);
    let p = open_named("a.zip", &data, tmp.path()).await.unwrap();
    let caps = p.capabilities();
    assert!(caps.has(cap::READ_ONLY) && caps.has(cap::RANDOM_READ) && !caps.writable());
    let ro = |r: Result<()>| r.err().map(|e| e.kind);
    let want = Some(ErrorKind::ReadOnlyFilesystem);
    assert_eq!(ro(p.make_dir(&vp("n"), true).await), want);
    assert_eq!(ro(p.make_file(&vp("n")).await), want);
    assert_eq!(ro(p.remove_file(&vp("top.txt")).await), want);
    assert_eq!(ro(p.remove_dir(&vp("docs")).await), want);
    assert_eq!(
        ro(p.rename(&vp("top.txt"), &vp("t"), RenameMode::NoReplace).await),
        want
    );
    assert_eq!(ro(p.make_symlink(b"x", &vp("l")).await), want);
    assert_eq!(ro(p.make_hardlink(&vp("top.txt"), &vp("h")).await), want);
    assert_eq!(
        ro(p.set_attributes(&vp("top.txt"), AttributeChanges::default())
            .await),
        want
    );
    let copy = p
        .server_copy(&vp("top.txt"), &vp("c"), CopyOptions::default(), no_progress())
        .await;
    assert_eq!(ro(copy), want);
    assert_eq!(
        p.stat(&vp("missing"), false, Lane::Bulk)
            .await
            .err()
            .map(|e| e.kind),
        Some(ErrorKind::NotFound)
    );
    let (tx, _rx) = mpsc::channel(1);
    assert_eq!(
        p.list(&vp("top.txt"), Lane::Bulk, tx).await.err().map(|e| e.kind),
        Some(ErrorKind::NotADirectory)
    );
    assert_eq!(
        p.open_read(&vp("docs"), Lane::Bulk).await.err().map(|e| e.kind),
        Some(ErrorKind::IsADirectory)
    );
    p.space(&VPath::root()).await.unwrap_err();
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)]
async fn download_into_resumes_at_the_offset_like_local() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = noise(300_000, 11);
    let data = zip_bytes(&[("p.bin", &payload)], zip::CompressionMethod::Deflated);
    let p = open_named("a.zip", &data, tmp.path()).await.unwrap();
    let out_path = tmp.path().join("out.bin");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink: ProgressSink = {
        let seen = Arc::clone(&seen);
        Arc::new(move |done, total| seen.lock().unwrap().push((done, total)))
    };
    std::fs::write(&out_path, &payload[..1000]).unwrap();
    let out = std::fs::OpenOptions::new().write(true).open(&out_path).unwrap();
    p.download_into(
        &vp("p.bin"),
        OwnedFd::from(out),
        ReadOptions { offset: 1000 },
        sink,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&out_path).unwrap(), payload);
    {
        let seen = seen.lock().unwrap();
        assert!(seen.len() >= 2, "progress is reported while streaming");
        assert!(seen.iter().all(|&(done, _)| done > 1000), "{:?}", seen[0]);
        assert_eq!(seen.last().copied(), Some((300_000, Some(300_000))));
    }
    let fd = OwnedFd::from(File::create(&out_path).unwrap());
    let err = p
        .download_into(&vp("nothing"), fd, ReadOptions::default(), no_progress())
        .await
        .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NotFound));
}

#[tokio::test]
async fn large_entries_go_to_an_unlinked_temp_file() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let size = MEMORY_LIMIT.to_usize() + 4096;
    let mut big = vec![0u8; size];
    big[size - 1] = 9;
    big[MEMORY_LIMIT.to_usize()] = 5;
    let data = zip_bytes(&[("big.bin", &big)], zip::CompressionMethod::Deflated);
    let p = open_named("a.zip", &data, &cache).await.unwrap();
    let h = p.open_read(&vp("big.bin"), Lane::Bulk).await.unwrap();
    assert_eq!(h.size(), Some(size as u64));
    assert_eq!(h.read_at(MEMORY_LIMIT, 3).await.unwrap(), [5, 0, 0]);
    assert_eq!(h.read_at(size as u64 - 1, 10).await.unwrap(), [9]);
    assert!(h.read_at(size as u64, 10).await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(&cache)
            .expect("the entry went through the cache")
            .count(),
        0,
        "no file left behind"
    );
}

#[tokio::test]
async fn checksum_is_sha256_of_the_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&SAMPLE, zip::CompressionMethod::Deflated);
    let p = open_named("a.zip", &data, tmp.path()).await.unwrap();
    let sum = p.checksum(&vp("top.txt"), "sha256").await.unwrap();
    assert_eq!(sum, Sha256::digest(b"top level").to_vec());
    let md5 = p.checksum(&vp("top.txt"), "md5").await;
    assert_eq!(md5.err().map(|e| e.kind), Some(ErrorKind::Unsupported));
}

#[tokio::test]
async fn big_listings_arrive_in_batches() {
    let tmp = tempfile::tempdir().unwrap();
    let owned: Vec<String> = (0..600).map(|i| format!("f{i:03}")).collect();
    let files: Vec<(&str, &[u8])> = owned.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let data = zip_bytes(&files, zip::CompressionMethod::Stored);
    let p = open_named("m.zip", &data, tmp.path()).await.unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let root = VPath::root();
    let lister = p.list(&root, Lane::Interactive, tx);
    let collect = async {
        let mut sizes = Vec::new();
        while let Some(b) = rx.recv().await {
            sizes.push(b.len());
        }
        sizes
    };
    let (res, sizes) = tokio::join!(lister, collect);
    res.unwrap();
    assert_eq!(sizes, [256, 256, 88]);
}

#[test]
fn detection_by_magic_and_extension() {
    let zip = zip_bytes(&SAMPLE, zip::CompressionMethod::Stored);
    assert_eq!(detect_format(&zip, b"x.bin"), Some(ArchiveFormat::Zip));
    assert_eq!(detect_format(b"PK\x05\x06", b"e"), Some(ArchiveFormat::Zip));
    let sz = sevenz_bytes(&[("a", b"b")]);
    assert_eq!(detect_format(&sz, b"x"), Some(ArchiveFormat::SevenZ));
    let tar = tar_bytes(&SAMPLE);
    assert_eq!(
        detect_format(&tar, b"x"),
        Some(ArchiveFormat::Tar(Compression::None))
    );
    assert_eq!(
        detect_format(&[0u8; 600], b"old.TAR"),
        Some(ArchiveFormat::Tar(Compression::None))
    );
    assert_eq!(detect_format(&[0u8; 600], b"old.bin"), None);
    for comp in [
        Compression::Gzip,
        Compression::Bzip2,
        Compression::Xz,
        Compression::Zstd,
    ] {
        let c = compressed(comp, &tar);
        assert_eq!(detect_format(&c, b"x"), Some(ArchiveFormat::Tar(comp)));
        let single = compressed(comp, b"plain text, no tar");
        assert_eq!(detect_format(&single, b"x"), Some(ArchiveFormat::Single(comp)));
        assert_eq!(
            detect_format(&single, b"x.tar.gz"),
            Some(ArchiveFormat::Tar(comp)),
            "tar extension wins over a head that is no tar"
        );
    }
    assert_eq!(detect_format(b"plain text", b"x.zip"), None);
    assert!(!is_archive(b"", b""));
    assert!(is_archive(&zip, b""));
}

#[test]
fn location_ids_are_stable_and_distinct() {
    let a = archive_location_id_str("srv:/a.zip");
    assert!(a.starts_with("arc-") && a.len() == 4 + 16);
    assert_eq!(a, archive_location_id_str("srv:/a.zip"));
    assert_ne!(a, archive_location_id_str("srv:/b.zip"));
    let uri = Uri::new("srv", vp("a.zip"));
    assert_eq!(
        archive_location_id(&uri),
        archive_location_id_str(&uri.to_string())
    );
}

#[tokio::test]
async fn unsupported_zip_method_and_encryption_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let central = [0x50, 0x4b, 0x01, 0x02];
    let mut data = zip_bytes(&[("f", b"hello")], zip::CompressionMethod::Stored);
    let cd = data.windows(4).rposition(|w| w == central).unwrap();
    data[cd + 8] |= 0x41;
    let p = open_named("e.zip", &data, tmp.path()).await.unwrap();
    let err = p.open_read(&vp("f"), Lane::Bulk).await.err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::UnknownPacking));
    let mut data = zip_bytes(&[("f", b"hello")], zip::CompressionMethod::Stored);
    let cd = data.windows(4).rposition(|w| w == central).unwrap();
    data[cd + 10] = 12;
    let p = open_named("m.zip", &data, tmp.path()).await.unwrap();
    let err = p.open_read(&vp("f"), Lane::Bulk).await.err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::UnknownPacking));
}

#[test]
fn file_range_reads_its_span_in_small_steps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, b"0123456789abcdef").unwrap();
    let mut range = FileRange::new(Arc::new(File::open(&path).unwrap()), 4, 9);
    let (mut out, mut buf) = (Vec::new(), [0u8; 2]);
    loop {
        let n = range.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, b"456789abc");
}

fn room_with(free: impl Fn(std::os::fd::BorrowedFd<'_>) -> u64 + Send + Sync + 'static) -> Room {
    Room::new(
        0,
        Arc::new(move |fd| {
            Ok(crate::sys::VfsInfo {
                free: free(fd),
                total: 1 << 40,
                used: 0,
                read_only: false,
                name_max: 255,
            })
        }),
    )
}

fn linked(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    rustix::fs::fstat(fd).is_ok_and(|s| s.st_nlink > 0)
}

fn left_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

async fn open_in_room(name: &str, data: &[u8], cache: &Path, room: Room) -> Result<ArchiveProvider> {
    let mem = MemoryProvider::default();
    mem.add_file(name, data, 0);
    ArchiveProvider::open(Arc::new(mem), vp(name), cache.to_path_buf(), room, None).await
}

#[tokio::test]
async fn large_entry_too_big_for_free_space_is_not_extracted() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let size = MEMORY_LIMIT + 4096;
    let big = vec![0u8; usize::try_from(size).unwrap()];
    let data = zip_bytes(&[("big.bin", &big)], zip::CompressionMethod::Deflated);
    let p = open_in_room("a.zip", &data, &cache, room_with(move |_| size - 1))
        .await
        .unwrap();
    let err = p.open_read(&vp("big.bin"), Lane::Bulk).await.err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    assert_eq!(left_in(&cache), 0);
    let p = open_in_room("a.zip", &data, &cache, room_with(move |_| size))
        .await
        .unwrap();
    assert_eq!(
        read_entry(&p, "big.bin").await.len() as u64,
        size,
        "exact fit extracts"
    );
}

#[tokio::test]
async fn download_into_refuses_an_entry_bigger_than_free_space() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&[("p.bin", &[7u8; 5000])], zip::CompressionMethod::Deflated);
    let p = open_in_room("a.zip", &data, tmp.path(), room_with(|_| 3999))
        .await
        .unwrap();
    let out = tempfile::tempfile().unwrap();
    let fd = OwnedFd::from(out.try_clone().unwrap());
    let err = p
        .download_into(&vp("p.bin"), fd, ReadOptions { offset: 1000 }, no_progress())
        .await
        .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    assert_eq!(out.metadata().unwrap().len(), 0, "nothing written");
    let p = open_in_room("a.zip", &data, tmp.path(), room_with(|_| 4000))
        .await
        .unwrap();
    let fd = OwnedFd::from(out.try_clone().unwrap());
    p.download_into(&vp("p.bin"), fd, ReadOptions { offset: 1000 }, no_progress())
        .await
        .unwrap();
    assert_eq!(out.metadata().unwrap().len(), 5000);
}

#[tokio::test]
async fn download_into_stops_when_free_space_runs_out_while_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let size = 3 * crate::room::RECHECK_EVERY;
    let payload = vec![1u8; usize::try_from(size).unwrap()];
    let data = zip_bytes(&[("p.bin", &payload)], zip::CompressionMethod::Deflated);
    let probes = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&probes);
    let room = room_with(move |_| match seen.fetch_add(1, Ordering::SeqCst) {
        0 => u64::MAX,
        _ => 0,
    });
    let p = open_in_room("a.zip", &data, tmp.path(), room).await.unwrap();
    let out = tempfile::tempfile().unwrap();
    let fd = OwnedFd::from(out.try_clone().unwrap());
    let err = p
        .download_into(&vp("p.bin"), fd, ReadOptions::default(), no_progress())
        .await
        .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    assert_eq!(
        probes.load(Ordering::SeqCst),
        2,
        "checked before and once while writing"
    );
    assert!(out.metadata().unwrap().len() < size, "stopped early");
}

fn file_size(fd: std::os::fd::BorrowedFd<'_>) -> u64 {
    rustix::fs::fstat(fd).map_or(0, |s| s.st_size.unsigned_abs())
}

#[tokio::test]
async fn large_entry_stops_when_free_space_runs_out_at_the_end() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let size = MEMORY_LIMIT + 4096;
    let big = vec![3u8; usize::try_from(size).unwrap()];
    let data = zip_bytes(&[("big.bin", &big)], zip::CompressionMethod::Deflated);
    let room = room_with(|fd| {
        if file_size(fd) >= MEMORY_LIMIT {
            0
        } else {
            u64::MAX
        }
    });
    let p = open_in_room("a.zip", &data, &cache, room).await.unwrap();
    let err = p.open_read(&vp("big.bin"), Lane::Bulk).await.err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
}

#[tokio::test]
async fn compressed_tar_cache_download_stops_when_free_space_runs_out() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let data = compressed(Compression::Gzip, &tar_bytes(&[("n.bin", &noise(3 << 20, 5))]));
    assert!(data.len() > 2 << 20, "several download chunks");
    let probes = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&probes);
    let room = room_with(move |_| match seen.fetch_add(1, Ordering::SeqCst) {
        0 => u64::MAX,
        _ => 0,
    });
    let err = open_in_room("a.tar.gz", &data, &cache, room).await.err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    assert_eq!(left_in(&cache), 0, "no partial cache file left");
}

#[tokio::test]
async fn compressed_tar_is_not_cached_without_room() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let data = compressed(Compression::Gzip, &tar_bytes(&[("n.bin", &noise(3 << 20, 5))]));
    assert!(data.len() > 2 << 20, "several download chunks");
    let need = data.len() as u64;
    let err = open_in_room("a.tar.gz", &data, &cache, room_with(move |_| need - 1))
        .await
        .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    assert_eq!(left_in(&cache), 0, "no partial cache file left");
    open_in_room("a.tar.gz", &data, &cache, room_with(move |_| need))
        .await
        .unwrap();
}

#[tokio::test]
async fn compressed_tar_spill_stops_without_room() {
    let tmp = tempfile::tempdir().unwrap();
    let data = compressed(Compression::Gzip, &tar_bytes(&SAMPLE));
    let room = room_with(|fd| if linked(fd) { u64::MAX } else { 0 });
    let p = open_in_room("a.tar.gz", &data, tmp.path(), room).await.unwrap();
    let err = p.open_read(&vp("top.txt"), Lane::Bulk).await.err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::NoSpace));
    let p = open_in_room("a.tar.gz", &data, tmp.path(), room_with(|_| u64::MAX))
        .await
        .unwrap();
    assert_eq!(read_entry(&p, "top.txt").await, b"top level");
}

fn cache_names(cache: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn downloading_an_archive_removes_copies_no_process_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("archive-1-0"), b"left by a process that ended").unwrap();
    std::fs::write(cache.join("archive-2-0"), b"held by another process").unwrap();
    std::fs::write(cache.join("other"), b"not an archive copy").unwrap();
    let holder = File::open(cache.join("archive-2-0")).unwrap();
    holder.lock().unwrap();
    let first = open_named(
        "a.tar.gz",
        &compressed(Compression::Gzip, &tar_bytes(&SAMPLE)),
        &cache,
    )
    .await
    .unwrap();
    let after_first = cache_names(&cache);
    assert!(
        !after_first.contains(&"archive-1-0".to_owned()),
        "{after_first:?}"
    );
    assert!(after_first.contains(&"archive-2-0".to_owned()), "{after_first:?}");
    assert!(after_first.contains(&"other".to_owned()), "{after_first:?}");
    assert_eq!(after_first.len(), 3, "{after_first:?}");
    let second = open_named(
        "b.tar.xz",
        &compressed(Compression::Xz, &tar_bytes(&SAMPLE)),
        &cache,
    )
    .await
    .unwrap();
    assert_eq!(cache_names(&cache).len(), 4, "open copy of this process kept");
    assert_eq!(read_entry(&first, "top.txt").await, b"top level");
    assert_eq!(read_entry(&second, "docs/readme.md").await, b"# hello");
    drop((first, second, holder));
    assert_eq!(cache_names(&cache), ["archive-2-0", "other"]);
}

fn bytes_read_by_process() -> u64 {
    std::fs::read_to_string("/proc/self/io")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("rchar:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap()
}

fn measured_in_own_process(test: &str) -> bool {
    if std::env::var_os("LAUTTA_TEST_OWN_PROCESS").is_some() {
        return true;
    }
    let module = module_path!().split_once("::").unwrap().1;
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("{module}::{test}"), "--exact", "--test-threads=1"])
        .env("LAUTTA_TEST_OWN_PROCESS", "1")
        .output()
        .unwrap();
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{report}");
    assert!(report.contains("1 passed"), "{report}");
    false
}

fn solid_7z(blobs: &[Vec<u8>], names: &[String]) -> Vec<u8> {
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    w.set_content_methods(vec![
        sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into()
    ]);
    let entries = names
        .iter()
        .map(|n| sevenz_rust2::ArchiveEntry::new_file(n))
        .collect();
    let readers = blobs.iter().map(|b| b.as_slice().into()).collect();
    w.push_archive_entries(entries, readers).unwrap();
    w.finish().unwrap().into_inner()
}

#[tokio::test]
async fn reading_every_entry_of_a_solid_7z_reads_it_about_once() {
    if !measured_in_own_process("reading_every_entry_of_a_solid_7z_reads_it_about_once") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let blobs: Vec<Vec<u8>> = (0..100).map(|i| noise(20_000, 11 + i)).collect();
    let names: Vec<String> = (0..100).map(|i| format!("f{i:03}")).collect();
    let data = solid_7z(&blobs, &names);
    let p = open_named("solid.7z", &data, tmp.path()).await.unwrap();
    let before = bytes_read_by_process();
    for (name, want) in names.iter().zip(&blobs) {
        assert_eq!(&read_entry(&p, name).await, want, "{name}");
    }
    let read = bytes_read_by_process() - before;
    let unpacked: u64 = blobs.iter().map(|b| b.len() as u64).sum();
    assert!(
        read < 3 * (data.len() as u64 + unpacked),
        "reading {} entries of a {}-byte solid 7z read {read} bytes",
        names.len(),
        data.len()
    );
}

#[tokio::test]
async fn reading_every_entry_of_a_packed_tar_unpacks_it_about_once() {
    if !measured_in_own_process("reading_every_entry_of_a_packed_tar_unpacks_it_about_once") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let blobs: Vec<Vec<u8>> = (0..100).map(|i| noise(20_000, 23 + i)).collect();
    let names: Vec<String> = (0..100).map(|i| format!("f{i:03}")).collect();
    let files: Vec<(&str, &[u8])> = names
        .iter()
        .zip(&blobs)
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let data = compressed(Compression::Gzip, &tar_bytes(&files));
    let p = open_named("packed.tar.gz", &data, tmp.path()).await.unwrap();
    let before = bytes_read_by_process();
    for (name, want) in names.iter().zip(&blobs) {
        assert_eq!(&read_entry(&p, name).await, want, "{name}");
    }
    let read = bytes_read_by_process() - before;
    let unpacked: u64 = blobs.iter().map(|b| b.len() as u64).sum();
    assert!(
        read < 3 * (data.len() as u64 + unpacked),
        "reading {} entries of a {}-byte packed tar read {read} bytes",
        names.len(),
        data.len()
    );
}

fn full_disk() -> Room {
    Room::new(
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
    )
}

#[tokio::test]
async fn an_archive_on_the_phone_opens_in_place_without_a_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let gz = compressed(Compression::Gzip, &tar_bytes(&[("a.txt", b"alpha")]));
    for (name, data) in [("a.tar.gz", gz), ("a.7z", sevenz_bytes(&[("a.txt", b"alpha")]))] {
        std::fs::write(tmp.path().join(name), data).unwrap();
        let phone = Arc::new(crate::provider::local::LocalProvider::new(
            tmp.path().to_path_buf(),
        ));
        let p = ArchiveProvider::open(phone, vp(name), cache.clone(), full_disk(), None)
            .await
            .unwrap();
        assert_eq!(
            names(&list_all(&p, &VPath::root(), Lane::Bulk).await.unwrap()),
            ["a.txt"]
        );
        assert!(!cache.exists(), "{name}");
    }
}

#[tokio::test]
async fn a_locked_7z_on_a_server_asks_for_its_password_before_it_is_fetched() {
    let tmp = tempfile::tempdir().unwrap();
    for hidden_names in [false, true] {
        let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        w.set_content_methods(vec![
            sevenz_rust2::encoder_options::AesEncoderOptions::new("pw".into()).into(),
            sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into(),
        ]);
        w.set_encrypt_header(hidden_names);
        w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
            .unwrap();
        let server = MemoryProvider::default();
        server.add_file("locked.7z", &w.finish().unwrap().into_inner(), 0);
        let server: Arc<dyn Provider> = Arc::new(server);
        let open = |password: Option<&str>| {
            let password = password.and_then(Password::new);
            let cache = tmp.path().to_path_buf();
            let opening =
                ArchiveProvider::open(Arc::clone(&server), vp("locked.7z"), cache, full_disk(), password);
            async move { opening.await.err().map(|e| e.kind) }
        };
        assert_eq!(open(None).await, Some(ErrorKind::PasswordRequired));
        assert_eq!(open(Some("no")).await, Some(ErrorKind::WrongPassword));
        assert_eq!(
            open(Some("pw")).await,
            Some(ErrorKind::NoSpace),
            "fetched only once unlocked"
        );
    }
}

#[tokio::test]
async fn folders_list_in_the_order_the_archive_stores_their_data() {
    let tmp = tempfile::tempdir().unwrap();
    let data = compressed(
        Compression::Gzip,
        &tar_bytes(&[
            ("a/", b""),
            ("empty/", b""),
            ("z.txt", b"1"),
            ("b/late.txt", b"2"),
            ("a/y.txt", b"3"),
            ("a/x.txt", b"4"),
            ("c.txt", b"5"),
            ("b/early.txt", b"6"),
        ]),
    );
    let p = open_named("order.tar.gz", &data, tmp.path()).await.unwrap();
    let names = |dir: &'static str| {
        let p = &p;
        async move {
            let found = crate::ops::plan::children(p, &vp(dir)).await.unwrap();
            let names = found
                .iter()
                .map(|e| String::from_utf8_lossy(&e.name).into_owned());
            names.collect::<Vec<_>>()
        }
    };
    assert_eq!(names("").await, ["z.txt", "b", "a", "c.txt", "empty"]);
    assert_eq!(names("a").await, ["y.txt", "x.txt"]);
    assert_eq!(names("b").await, ["late.txt", "early.txt"]);
}

#[tokio::test]
async fn a_damaged_solid_7z_still_reads_the_entries_before_the_damage() {
    let tmp = tempfile::tempdir().unwrap();
    let blobs: Vec<Vec<u8>> = (0..20).map(|i| noise(20_000, 50 + i)).collect();
    let names: Vec<String> = (0..20).map(|i| format!("f{i:03}")).collect();
    let mut data = solid_7z(&blobs, &names);
    let damaged = data.len() * 3 / 4;
    data[damaged] ^= 0xff;
    let p = open_named("damaged.7z", &data, tmp.path()).await.unwrap();
    let last = async {
        let h = p.open_read(&vp("f019"), Lane::Bulk).await?;
        read_all(h.as_ref(), 1 << 30).await
    };
    assert!(last.await.is_err(), "the last entry is damaged");
    assert_eq!(read_entry(&p, "f000").await, blobs[0]);
    assert_eq!(read_entry(&p, "f001").await, blobs[1]);
}

#[tokio::test]
async fn entries_of_a_non_solid_7z_are_read_without_a_copy() {
    if !measured_in_own_process("entries_of_a_non_solid_7z_are_read_without_a_copy") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let blobs: Vec<Vec<u8>> = (0..20).map(|i| noise(50_000, 90 + i)).collect();
    let names: Vec<String> = (0..20).map(|i| format!("f{i:03}")).collect();
    let files: Vec<(&str, &[u8])> = names
        .iter()
        .map(String::as_str)
        .zip(blobs.iter().map(Vec::as_slice))
        .collect();
    let data = sevenz_bytes(&files);
    let p = open_named("plain.7z", &data, tmp.path()).await.unwrap();
    let before = bytes_read_by_process();
    for (name, want) in names.iter().zip(&blobs) {
        assert_eq!(&read_entry(&p, name).await, want, "{name}");
    }
    let read = bytes_read_by_process() - before;
    assert!(
        read < data.len() as u64 * 3 / 2,
        "reading {} entries of a {}-byte non-solid 7z read {read} bytes",
        names.len(),
        data.len()
    );
}

fn tar_with_header_member(kind: tar::EntryType, data: &[u8]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_size(data.len() as u64);
    h.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"././@LongLink");
    h.set_cksum();
    b.append(&h, data).unwrap();
    tar_add(&mut b, "x", b"x", tar::EntryType::Regular);
    tar_add(&mut b, "y", b"y", tar::EntryType::Regular);
    b.into_inner().unwrap()
}

fn pax_path(value: &str) -> Vec<u8> {
    let body = format!(" path={value}\n");
    let mut len = body.len();
    while format!("{len}{body}").len() != len {
        len = format!("{len}{body}").len();
    }
    format!("{len}{body}").into_bytes()
}

#[tokio::test]
async fn tar_header_members_over_a_mebibyte_are_refused_before_they_are_read() {
    let tmp = tempfile::tempdir().unwrap();
    let huge = "a".repeat(1024 * 1024 + 1);
    for (kind, data) in [
        (tar::EntryType::GNULongName, huge.clone().into_bytes()),
        (tar::EntryType::GNULongLink, huge.clone().into_bytes()),
        (tar::EntryType::XHeader, pax_path(&huge)),
    ] {
        let tar = tar_with_header_member(kind, &data);
        for (name, bytes) in [
            ("x.tar", tar.clone()),
            ("x.tar.gz", compressed(Compression::Gzip, &tar)),
        ] {
            assert!(
                open_named(name, &bytes, tmp.path()).await.is_err(),
                "{kind:?} member of {} bytes in {name}",
                data.len()
            );
        }
    }
}

#[tokio::test]
async fn tar_names_from_header_members_apply_unless_their_folders_take_too_much_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let deep = format!("{}f", "d/".repeat(3000));
    let too_deep = format!("{}f", "e/".repeat(8000));
    for (kind, data, path, listed) in [
        (
            tar::EntryType::GNULongName,
            deep.clone().into_bytes(),
            &deep,
            true,
        ),
        (tar::EntryType::XHeader, pax_path(&deep), &deep, true),
        (
            tar::EntryType::GNULongName,
            too_deep.clone().into_bytes(),
            &too_deep,
            false,
        ),
        (tar::EntryType::XHeader, pax_path(&too_deep), &too_deep, false),
    ] {
        let tar = tar_with_header_member(kind, &data);
        for (name, bytes) in [
            ("x.tar", tar.clone()),
            ("x.tar.gz", compressed(Compression::Gzip, &tar)),
        ] {
            let p = open_named(name, &bytes, tmp.path()).await.unwrap();
            assert_eq!(
                p.stat(&vp(path), false, Lane::Interactive).await.is_ok(),
                listed,
                "{kind:?} name of {} bytes in {name}",
                path.len()
            );
            assert_eq!(read_entry(&p, "y").await, b"y");
        }
    }
}

#[tokio::test]
async fn compressed_tar_lists_entries_after_a_file_bigger_than_the_header_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let big = noise(3_000_000, 5);
    let tar = tar_bytes(&[("big.bin", &big), ("after.txt", b"after")]);
    let p = open_named("x.tar.gz", &compressed(Compression::Gzip, &tar), tmp.path())
        .await
        .unwrap();
    assert_eq!(read_entry(&p, "after.txt").await, b"after");
    assert_eq!(read_entry(&p, "big.bin").await, big);
}

#[tokio::test]
async fn a_zip_name_whose_folders_take_too_much_memory_is_skipped_and_the_rest_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let too_deep = format!("{}f", "a/".repeat(8000));
    let deep = format!("{}f", "b/".repeat(3000));
    let data = zip_bytes(
        &[
            (too_deep.as_str(), b"x"),
            (deep.as_str(), b"y"),
            ("top.txt", b"top"),
        ],
        zip::CompressionMethod::Stored,
    );
    let p = open_named("deep.zip", &data, tmp.path()).await.unwrap();
    assert_eq!(
        names(&list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap()),
        ["b", "top.txt"]
    );
    assert_eq!(read_entry(&p, &deep).await, b"y");
    assert_eq!(
        names(
            &list_all(&p, &vp(deep.get(..deep.len() - 2).unwrap()), Lane::Interactive)
                .await
                .unwrap()
        ),
        ["f"]
    );
}

#[tokio::test]
#[allow(clippy::verbose_file_reads)]
async fn a_zip_symlink_away_from_cached_blocks_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o640);
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..40 {
        if i == 20 {
            w.add_symlink("dir/link", "f05.bin", opts).unwrap();
        }
        w.start_file(format!("dir/f{i:02}.bin"), opts).unwrap();
        w.write_all(&noise(100_000, 7 + i)).unwrap();
    }
    let data = w.finish().unwrap().into_inner();
    let p = open_named("links.zip", &data, tmp.path()).await.unwrap();
    let entry = p.stat(&vp("dir/link"), true, Lane::Interactive).await.unwrap();
    assert_eq!(entry.size, Some(100_000));
    assert_eq!(read_entry(&p, "dir/link").await, noise(100_000, 12));
    let mut out = tempfile::tempfile().unwrap();
    p.download_into(
        &vp("dir/link"),
        out.try_clone().unwrap().into(),
        ReadOptions::default(),
        no_progress(),
    )
    .await
    .unwrap();
    let mut copied = Vec::new();
    out.rewind().unwrap();
    out.read_to_end(&mut copied).unwrap();
    assert_eq!(copied, noise(100_000, 12));
    assert_eq!(
        p.checksum(&vp("dir/link"), "sha256").await.unwrap(),
        p.checksum(&vp("dir/f05.bin"), "sha256").await.unwrap()
    );
}

#[tokio::test]
async fn a_zip_folder_entry_marked_as_a_regular_file_keeps_its_files() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o755);
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file("dir/", opts).unwrap();
    w.start_file("dir/a.txt", opts).unwrap();
    w.write_all(b"a").unwrap();
    let data = w.finish().unwrap().into_inner();
    let p = open_named("perms.zip", &data, tmp.path()).await.unwrap();
    assert_eq!(
        names(&list_all(&p, &vp("dir"), Lane::Interactive).await.unwrap()),
        ["a.txt"]
    );
}

fn xz_needing_dictionary(data: &[u8], bits: u8) -> Vec<u8> {
    let mut xz = compressed(Compression::Xz, data);
    let start = 12;
    let size = (usize::from(xz[start]) + 1) * 4;
    let flags = xz[start + 1];
    let mut at = start + 2;
    for present in [flags & 0x40 != 0, flags & 0x80 != 0] {
        if present {
            while xz[at] & 0x80 != 0 {
                at += 1;
            }
            at += 1;
        }
    }
    assert_eq!(&xz[at..at + 2], &[0x21, 0x01], "one LZMA2 filter");
    xz[at + 2] = bits;
    let mut crc = flate2::Crc::new();
    crc.update(&xz[start..start + size - 4]);
    xz[start + size - 4..start + size].copy_from_slice(&crc.sum().to_le_bytes());
    xz
}

#[tokio::test]
async fn xz_that_needs_more_memory_than_allowed_is_refused() {
    let text = noise(10_000, 5);
    let tar = tar_bytes(&SAMPLE);
    for (name, data) in [
        ("big.txt.xz", xz_needing_dictionary(&text, 36)),
        ("big.tar.xz", xz_needing_dictionary(&tar, 36)),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let Err(err) = open_named(name, &data, tmp.path()).await else {
            panic!("{name}: opened although its dictionary is 1 GiB");
        };
        assert_eq!(err.kind, ErrorKind::TooMuchMemory, "{name}: {err:?}");
    }
    let tmp = tempfile::tempdir().unwrap();
    let p = open_named("fine.txt.xz", &xz_needing_dictionary(&text, 26), tmp.path())
        .await
        .unwrap();
    assert_eq!(
        read_entry(&p, "fine.txt").await,
        text,
        "a 32 MiB dictionary is fine"
    );
}

#[tokio::test]
async fn zstd_that_needs_more_memory_than_allowed_is_refused() {
    let two_gib_window = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0xa8, 0x01, 0x00, 0x00];
    for name in ["big.txt.zst", "big.tar.zst"] {
        let tmp = tempfile::tempdir().unwrap();
        let Err(err) = open_named(name, &two_gib_window, tmp.path()).await else {
            panic!("{name}: opened although its window is 2 GiB");
        };
        assert_eq!(err.kind, ErrorKind::TooMuchMemory, "{name}: {err:?}");
    }
    let one_kib_window = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00, 0x01, 0x00, 0x00];
    let tmp = tempfile::tempdir().unwrap();
    let p = open_named("fine.txt.zst", &one_kib_window, tmp.path())
        .await
        .unwrap();
    assert!(
        read_entry(&p, "fine.txt").await.is_empty(),
        "a 1 KiB window is fine"
    );
}

fn sevenz_with_dictionary(data: &[u8], dictionary: u32) -> Vec<u8> {
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    let mut lzma = sevenz_rust2::encoder_options::Lzma2Options::from_level(1);
    lzma.set_dictionary_size(dictionary);
    w.set_content_methods(vec![lzma.into()]);
    w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(data))
        .unwrap();
    w.finish().unwrap().into_inner()
}

#[tokio::test]
async fn sevenz_that_needs_more_memory_than_allowed_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let Err(err) = open_named("big.7z", &sevenz_with_dictionary(b"alpha", 768 << 20), tmp.path()).await
    else {
        panic!("opened although its dictionary is 768 MiB");
    };
    assert_eq!(err.kind, ErrorKind::TooMuchMemory, "{err:?}");
    let p = open_named("fine.7z", &sevenz_with_dictionary(b"alpha", 32 << 20), tmp.path())
        .await
        .unwrap();
    assert_eq!(read_entry(&p, "a.txt").await, b"alpha");
}

#[test]
fn indexing_stops_when_its_open_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("zeros.bz2");
    std::fs::write(&path, compressed(Compression::Bzip2, &vec![0u8; 1 << 20])).unwrap();
    let guard = StopOnDrop(Arc::new(AtomicBool::new(false)));
    let stop = Arc::clone(&guard.0);
    drop(guard);
    let Err(err) = index_file(
        ArchiveFormat::Single(Compression::Bzip2),
        File::open(&path).unwrap(),
        b"zeros.bz2",
        None,
        &stop,
    ) else {
        panic!("indexed although its open was dropped");
    };
    assert_eq!(err.kind, ErrorKind::Canceled, "{err:?}");
}

#[tokio::test]
async fn only_so_many_skipped_names_are_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..MAX_SKIPPED_NAMES + 5).map(|i| format!("../e{i}")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let p = open_named("many.tar", &tar_bytes(&entries), tmp.path())
        .await
        .unwrap();
    assert_eq!(p.skipped_entries(), MAX_SKIPPED_NAMES + 5);
    assert_eq!(p.skipped_names().len(), MAX_SKIPPED_NAMES);
}

#[tokio::test]
async fn listing_through_a_zip_folder_link_away_from_cached_blocks_lists_its_files() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o640);
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file("dir/a.txt", opts).unwrap();
    w.write_all(b"in the folder").unwrap();
    for i in 0..40 {
        if i == 20 {
            w.add_symlink("ln", "dir", opts).unwrap();
        }
        w.start_file(format!("pad{i:02}.bin"), opts).unwrap();
        w.write_all(&noise(100_000, 3 + i)).unwrap();
    }
    let data = w.finish().unwrap().into_inner();
    let p = open_named("links.zip", &data, tmp.path()).await.unwrap();
    let through = list_all(&p, &vp("ln"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&through), ["a.txt"]);
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    let ln = root.iter().find(|e| e.name == b"ln").unwrap();
    assert_eq!((ln.kind, ln.target_kind), (Kind::Symlink, Kind::Dir));
    assert!(!ln.flags.contains(EntryFlags::TARGET_UNKNOWN));
}

#[tokio::test]
async fn a_7z_folder_link_shows_and_lists_as_a_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    w.push_archive_entry(
        sevenz_rust2::ArchiveEntry::new_file("dir/a.txt"),
        Some(&b"alpha"[..]),
    )
    .unwrap();
    let mut link = sevenz_rust2::ArchiveEntry::new_file("ln");
    link.has_windows_attributes = true;
    link.windows_attributes = (0o120_777 << 16) | 0x8000;
    w.push_archive_entry(link, Some(&b"dir"[..])).unwrap();
    let data = w.finish().unwrap().into_inner();
    let p = open_named("links.7z", &data, tmp.path()).await.unwrap();
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    let ln = root.iter().find(|e| e.name == b"ln").unwrap();
    assert_eq!((ln.kind, ln.target_kind), (Kind::Symlink, Kind::Dir));
    let through = list_all(&p, &vp("ln"), Lane::Interactive).await.unwrap();
    assert_eq!(names(&through), ["a.txt"]);
    let stat = p.stat(&vp("ln"), false, Lane::Interactive).await.unwrap();
    assert_eq!(stat.target_kind, Kind::Dir);
}

fn zip_declaring(count: u64) -> Vec<u8> {
    let mut data = b"PK\x03\x04".to_vec();
    data.resize(30, 0);
    let record = data.len() as u64;
    data.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
    data.extend_from_slice(&44u64.to_le_bytes());
    data.extend_from_slice(&[45, 0, 45, 0]);
    data.extend_from_slice(&[0; 8]);
    data.extend_from_slice(&count.to_le_bytes());
    data.extend_from_slice(&count.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&record.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(b"PK\x05\x06");
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(&[0xff; 4]);
    data.extend_from_slice(&[0xff; 8]);
    data.extend_from_slice(&[0; 2]);
    data
}

#[tokio::test]
async fn a_zip_declaring_more_entries_than_a_tar_may_hold_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let open = |count: u64| {
        let data = zip_declaring(count);
        let cache = tmp.path().to_path_buf();
        async move { open_named("many.zip", &data, &cache).await.err().map(|e| e.kind) }
    };
    let over = tarfmt::MAX_ENTRIES as u64 + 1;
    assert_eq!(open(over).await, Some(ErrorKind::TooMuchMemory));
    assert_eq!(
        open(over - 1).await,
        Some(ErrorKind::ProtocolError),
        "at the limit the directory is read, and this one holds no entries"
    );
}

#[tokio::test]
async fn an_aborted_download_into_stops_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = noise(8 << 20, 5);
    let p = Arc::new(
        open_in_room(
            "big.tar",
            &tar_bytes(&[("big.bin", &payload)]),
            tmp.path(),
            room_with(|_| u64::MAX),
        )
        .await
        .unwrap(),
    );
    let (mut reader, writer) = io::pipe().unwrap();
    let task = tokio::spawn({
        let p = Arc::clone(&p);
        async move {
            p.download_into(
                &vp("big.bin"),
                writer.into(),
                ReadOptions::default(),
                no_progress(),
            )
            .await
        }
    });
    let first = tokio::task::spawn_blocking(move || {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).unwrap();
        reader
    });
    let mut reader = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("writing starts")
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let drained = tokio::task::spawn_blocking(move || io::copy(&mut reader, &mut io::sink()).unwrap());
    let got = tokio::time::timeout(Duration::from_secs(10), drained)
        .await
        .expect("the write end closes once stopped")
        .unwrap();
    assert!(
        got < payload.len() as u64 / 4,
        "{got} of {} bytes written after the abort",
        payload.len()
    );
}

#[tokio::test]
async fn listing_7z_links_unpacks_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("dir/a.txt"), Some(&b"a"[..]))
        .unwrap();
    let mut link = sevenz_rust2::ArchiveEntry::new_file("ln");
    link.has_windows_attributes = true;
    link.windows_attributes = (0o120_777 << 16) | 0x8000;
    w.push_archive_entry(link, Some(&b"dir"[..])).unwrap();
    let p = open_named("links.7z", &w.finish().unwrap().into_inner(), tmp.path())
        .await
        .unwrap();
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    assert!(root.iter().any(|e| e.name == b"ln" && e.target_kind == Kind::Dir));
    assert!(
        p.inner.solid.lock().unwrap().is_none(),
        "7z link target known from its index"
    );
}

fn solid_7z_with_links_first(big: &[u8]) -> Vec<u8> {
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    w.set_content_methods(vec![
        sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into()
    ]);
    let link = |name: &str| {
        let mut e = sevenz_rust2::ArchiveEntry::new_file(name);
        e.has_windows_attributes = true;
        e.windows_attributes = (0o120_777 << 16) | 0x8000;
        e
    };
    let entries = vec![
        link("l1"),
        link("l2"),
        sevenz_rust2::ArchiveEntry::new_file("big"),
    ];
    let blobs: [&[u8]; 3] = [b"one", b"two", big];
    let readers = blobs.iter().map(|b| (*b).into()).collect();
    w.push_archive_entries(entries, readers).unwrap();
    w.finish().unwrap().into_inner()
}

#[test]
fn listing_a_solid_7z_reads_every_link_in_its_block() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("links.7z");
    std::fs::write(&path, solid_7z_with_links_first(&noise(70_000, 5))).unwrap();
    let (entries, _) = sevenz::index(File::open(&path).unwrap(), None, 100, &AtomicBool::new(false)).unwrap();
    let links: Vec<Option<&[u8]>> = entries.iter().map(|e| e.link.as_deref()).collect();
    assert_eq!(links, [Some(&b"one"[..]), Some(&b"two"[..]), None]);
}

#[tokio::test]
async fn zip_folders_share_one_memory_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let deep: Vec<String> = (0..6)
        .map(|i| format!("{}f", format!("c{i}/").repeat(2000)))
        .collect();
    let files: Vec<(&str, &[u8])> = deep.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let p = open_named(
        "deep.zip",
        &zip_bytes(&files, zip::CompressionMethod::Stored),
        tmp.path(),
    )
    .await
    .unwrap();
    assert_eq!(
        names(&list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap()),
        ["c0", "c1", "c2", "c3", "c4"]
    );
}

#[tokio::test]
async fn zip_link_targets_up_to_4_kib_are_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file("file.txt", opts).unwrap();
    w.write_all(b"data").unwrap();
    let longest = format!("{}file.txt", "./".repeat(2044));
    assert_eq!(longest.len(), 4096);
    w.add_symlink("longest", longest.as_str(), opts).unwrap();
    w.add_symlink("too_long", format!("./{longest}").as_str(), opts)
        .unwrap();
    let p = open_named("links.zip", &w.finish().unwrap().into_inner(), tmp.path())
        .await
        .unwrap();
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    let target = |name: &[u8]| {
        let e = root.iter().find(|e| e.name == name).unwrap();
        (e.target_kind, e.flags.contains(EntryFlags::TARGET_UNKNOWN))
    };
    assert_eq!(target(b"longest"), (Kind::File, false));
    assert_eq!(target(b"too_long"), (Kind::Unknown, true));
}

struct Trickle(Vec<u8>);

#[async_trait]
impl ReadHandle for Trickle {
    fn size(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let start = usize::try_from(offset).unwrap().min(self.0.len());
        let end = start.saturating_add(max.min(1800)).min(self.0.len());
        Ok(self.0[start..end].to_vec())
    }
}

#[tokio::test]
async fn the_first_block_is_read_whole_from_a_server_that_sends_little_at_a_time() {
    let data = noise(20_000, 3);
    let got = read_block(&Trickle(data.clone()), 5000, 3000).await.unwrap();
    assert_eq!(got, data[5000..8000]);
}

fn sink_reports(skip: u64, writes: &[usize]) -> Vec<u64> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let progress: ProgressSink = Arc::new(move |done, total| {
        assert_eq!(total, Some(1_000_000));
        log.lock().unwrap().push(done);
    });
    let mut sink = SinkWriter::new(Vec::new(), skip, 1_000_000, progress);
    for &n in writes {
        assert_eq!(sink.write(&vec![0u8; n]).unwrap(), n);
    }
    sink.finish().unwrap();
    Arc::try_unwrap(seen).unwrap().into_inner().unwrap()
}

#[test]
fn download_progress_is_reported_every_64_kib_and_at_the_end() {
    assert_eq!(sink_reports(0, &[10_000; 10]), [70_000, 100_000]);
    assert_eq!(sink_reports(0, &[70_000, 70_000, 1]), [70_000, 140_000, 140_001]);
    assert_eq!(sink_reports(20_000, &[10_000; 10]), [90_000, 100_000]);
}

#[derive(Default)]
struct Flushes(usize);

impl Write for Flushes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0 += 1;
        Ok(())
    }
}

#[test]
fn download_writers_pass_flush_on() {
    let mut sink = SinkWriter::new(Flushes::default(), 0, 0, no_progress());
    sink.flush().unwrap();
    assert_eq!(sink.inner.0, 1);
    let mut out = Flushes::default();
    StopWriter::new(&mut out, &AtomicBool::new(false))
        .flush()
        .unwrap();
    assert_eq!(out.0, 1);
}

#[tokio::test]
async fn a_small_entry_opens_with_its_size() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&[("a.txt", b"hello")], zip::CompressionMethod::Deflated);
    let p = open_named("a.zip", &data, tmp.path()).await.unwrap();
    let h = p.open_read(&vp("a.txt"), Lane::Interactive).await.unwrap();
    assert_eq!(h.size(), Some(5));
}

#[tokio::test]
async fn uploading_into_an_archive_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let data = zip_bytes(&[("a.txt", b"hello")], zip::CompressionMethod::Stored);
    let p = open_named("a.zip", &data, tmp.path()).await.unwrap();
    let src = tempfile::tempfile().unwrap();
    let err = p
        .upload_from(src.into(), &vp("b.txt"), WriteOptions::default(), no_progress())
        .await
        .err()
        .map(|e| e.kind);
    assert_eq!(err, Some(ErrorKind::ReadOnlyFilesystem));
}

#[tokio::test]
async fn a_link_reached_through_a_linked_folder_gives_its_target() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    tar_add(&mut b, "real/a", b"one", tar::EntryType::Regular);
    for (name, target) in [("real/link", "a"), ("alias", "real")] {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, name, target).unwrap();
    }
    let p = open_named("x.tar", &b.into_inner().unwrap(), tmp.path())
        .await
        .unwrap();
    assert_eq!(p.read_link(&vp("alias/link")).await.unwrap(), b"a");
    assert_eq!(p.read_link(&vp("alias")).await.unwrap(), b"real");
    let err = p.read_link(&vp("alias/a")).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArgument);
}

#[tokio::test]
async fn a_7z_with_one_name_twice_gives_the_content_of_the_entry_it_lists() {
    let tmp = tempfile::tempdir().unwrap();
    let solid = |files: &[(&str, &[u8])]| {
        let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        let entries = files
            .iter()
            .map(|(n, _)| sevenz_rust2::ArchiveEntry::new_file(n))
            .collect();
        w.push_archive_entries(entries, files.iter().map(|(_, d)| (*d).into()).collect())
            .unwrap();
        w.finish().unwrap().into_inner()
    };
    for (first, last) in [(&b"first, long"[..], &b"last"[..]), (b"first", b"last, longer")] {
        let files = [("a.txt", first), ("b.txt", b"other"), ("a.txt", last)];
        for data in [sevenz_bytes(&files), solid(&files)] {
            let p = open_named("x.7z", &data, tmp.path()).await.unwrap();
            let listed = p.stat(&vp("a.txt"), false, Lane::Bulk).await.unwrap();
            assert_eq!(listed.size, Some(last.len() as u64));
            assert_eq!(read_entry(&p, "a.txt").await, last);
            assert_eq!(read_entry(&p, "b.txt").await, b"other");
        }
    }
}

fn tar_with_sparse_files() -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::GNUSparse);
    h.set_path("gnu.img").unwrap();
    h.set_size(512);
    let gnu = h.as_gnu_mut().unwrap();
    gnu.set_real_size(65536);
    gnu.sparse[0].set_offset(65024);
    gnu.sparse[0].set_length(512);
    h.set_cksum();
    b.append(&h, &[7u8; 512][..]).unwrap();
    b.append_pax_extensions([
        ("GNU.sparse.major", &b"1"[..]),
        ("GNU.sparse.minor", b"0"),
        ("GNU.sparse.name", b"pax.img"),
        ("GNU.sparse.realsize", b"65536"),
    ])
    .unwrap();
    tar_add(
        &mut b,
        "GNUSparseFile.0/pax.img",
        &[7; 1024],
        tar::EntryType::Regular,
    );
    b.append_pax_extensions([("GNU.sparse.size", &b"65536"[..]), ("GNU.sparse.numblocks", b"1")])
        .unwrap();
    tar_add(&mut b, "old.img", &[7; 512], tar::EntryType::Regular);
    b.append_pax_extensions([("comment", &b"plain"[..])]).unwrap();
    tar_add(&mut b, "plain.txt", b"plain", tar::EntryType::Regular);
    b.into_inner().unwrap()
}

#[tokio::test]
async fn sparse_files_in_a_tar_are_listed_but_never_read_as_something_else() {
    let tmp = tempfile::tempdir().unwrap();
    let tar = tar_with_sparse_files();
    for (name, data) in [
        ("x.tar", tar.clone()),
        ("x.tar.gz", compressed(Compression::Gzip, &tar)),
    ] {
        let p = open_named(name, &data, tmp.path()).await.unwrap();
        let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
        assert_eq!(names(&root), ["gnu.img", "old.img", "pax.img", "plain.txt"]);
        for sparse in ["gnu.img", "old.img", "pax.img"] {
            let read = match p.open_read(&vp(sparse), Lane::Bulk).await {
                Ok(h) => read_all(h.as_ref(), 1 << 20).await.map(|_| ()),
                Err(e) => Err(e),
            };
            assert_eq!(
                read.map_err(|e| e.kind),
                Err(ErrorKind::UnknownPacking),
                "{sparse}"
            );
        }
        assert_eq!(read_entry(&p, "plain.txt").await, b"plain");
    }
}
