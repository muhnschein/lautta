// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::zipstream::ZipStream;
use super::*;
use crate::provider::archive::ArchiveFormat;
use crate::provider::memory::MemoryProvider;
use crate::provider::{list_all, read_all, ReadHandle, StaticResolver};
use crate::room::{Need, Room, PHONE};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

fn vp(s: &str) -> VPath {
    VPath::parse(s.as_bytes()).unwrap_or_default()
}

fn uri(loc: &str, path: &str) -> Uri {
    Uri::new(loc, vp(path))
}

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    #[allow(clippy::unwrap_in_result)]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sink for SharedBuf {}

impl SharedBuf {
    fn bytes(&self) -> Vec<u8> {
        self.0.lock().unwrap().clone()
    }
}

struct BrokenPipe {
    limit: usize,
    written: usize,
}

impl Sink for BrokenPipe {}

impl Write for BrokenPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written + buf.len() > self.limit {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        self.written += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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

struct Fixture {
    mem: MemoryProvider,
    resolver: StaticResolver,
    big: Vec<u8>,
}

fn fixture() -> Fixture {
    let mem = MemoryProvider::default();
    let big = noise(700_000, 5);
    mem.add_file("proj/readme.txt", b"hello zip and tar", 1_709_642_096_000);
    mem.add_file("proj/src/main.rs", b"fn main() {}\n", 1_709_642_096_000);
    mem.add_file("proj/src/lib.rs", b"", 1_709_642_096_000);
    mem.add_file("proj/data/big.bin", &big, 1_709_642_096_000);
    mem.add_file("proj/ünï cödé.txt", "unicode".as_bytes(), 0);
    mem.add_dir("proj/empty");
    mem.add_symlink("proj/link", "src/main.rs");
    mem.add_file("single.txt", b"just one", 0);
    let resolver = StaticResolver::default().with("mem", Arc::new(mem.clone()));
    Fixture { mem, resolver, big }
}

async fn run(f: &Fixture, sources: &[Uri], kind: ArchiveKind) -> (Vec<u8>, CompressStats) {
    let sink = SharedBuf::default();
    let stats = compress(&f.resolver, sources, sink.clone(), &CompressOptions::new(kind))
        .await
        .unwrap();
    (sink.bytes(), stats)
}

async fn reopen(name: &str, bytes: &[u8], cache: &Path) -> ArchiveProvider {
    let mem = MemoryProvider::default();
    mem.add_file(name, bytes, 0);
    ArchiveProvider::open(
        Arc::new(mem),
        vp(name),
        cache.to_path_buf(),
        Room::default(),
        None,
    )
    .await
    .unwrap()
}

fn tar_members(bytes: &[u8]) -> Vec<(String, tar::EntryType, Vec<u8>, Option<String>)> {
    tar_members_of(flate2::read::GzDecoder::new(bytes))
}

fn tar_members_of(r: impl Read) -> Vec<(String, tar::EntryType, Vec<u8>, Option<String>)> {
    let mut archive = tar::Archive::new(r);
    let mut out = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut e = entry.unwrap();
        let path = e.path().unwrap().to_string_lossy().into_owned();
        let kind = e.header().entry_type();
        let link = e.link_name().unwrap().map(|l| l.to_string_lossy().into_owned());
        let mut data = Vec::new();
        e.read_to_end(&mut data).unwrap();
        out.push((path, kind, data, link));
    }
    out
}

const EXPECTED_ORDER: [&str; 10] = [
    "proj",
    "proj/data",
    "proj/data/big.bin",
    "proj/empty",
    "proj/link",
    "proj/readme.txt",
    "proj/src",
    "proj/src/lib.rs",
    "proj/src/main.rs",
    "proj/ünï cödé.txt",
];

#[tokio::test]
async fn zip_is_readable_by_the_zip_crate() {
    let f = fixture();
    let (bytes, stats) = run(&f, &[uri("mem", "proj")], ArchiveKind::Zip).await;
    assert_eq!(
        (stats.files, stats.dirs, stats.symlinks, stats.skipped),
        (5, 4, 1, 0),
    );
    assert_eq!(stats.bytes, 17 + 13 + 700_000 + 7);
    let mut z = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
    let names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    let mut want: Vec<String> = EXPECTED_ORDER.iter().map(|n| (*n).to_owned()).collect();
    for n in ["proj", "proj/data", "proj/empty", "proj/src"] {
        let at = want.iter().position(|w| w == n).unwrap();
        want[at].push('/');
    }
    assert_eq!(names, want, "deterministic, parents first, folders end with /");
    let mut read = |name: &str| {
        let mut out = Vec::new();
        z.by_name(name).unwrap().read_to_end(&mut out).unwrap();
        out
    };
    assert_eq!(read("proj/readme.txt"), b"hello zip and tar");
    assert_eq!(
        read("proj/data/big.bin"),
        f.big,
        "multi-chunk file survives, CRC verified by the reader"
    );
    assert_eq!(read("proj/src/lib.rs"), b"");
    assert_eq!(read("proj/ünï cödé.txt"), b"unicode");
    assert_eq!(read("proj/link"), b"src/main.rs", "a link's data is its target");
    assert_eq!(
        z.by_name("proj/readme.txt")
            .unwrap()
            .unix_mode()
            .map(|m| m & 0o170_000),
        Some(0o100_000)
    );
    assert_eq!(
        z.by_name("proj/link").unwrap().unix_mode().map(|m| m & 0o170_000),
        Some(0o120_000)
    );
    assert!(z.by_name("proj/empty/").unwrap().is_dir());
}

#[tokio::test]
async fn zip_round_trips_through_the_archive_provider() {
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let (bytes, _) = run(
        &f,
        &[uri("mem", "proj"), uri("mem", "single.txt")],
        ArchiveKind::Zip,
    )
    .await;
    let p = reopen("out.zip", &bytes, tmp.path()).await;
    assert_eq!(p.format(), ArchiveFormat::Zip);
    let root = list_all(&p, &VPath::root(), Lane::Interactive).await.unwrap();
    let mut names: Vec<String> = root.iter().map(Entry::display_name).collect();
    names.sort();
    assert_eq!(names, ["proj", "single.txt"]);
    let h = p.open_read(&vp("proj/data/big.bin"), Lane::Bulk).await.unwrap();
    assert_eq!(read_all(h.as_ref(), 1 << 30).await.unwrap(), f.big);
    let st = p.stat(&vp("proj/readme.txt"), false, Lane::Bulk).await.unwrap();
    assert_eq!(
        st.modified.map(crate::entry::system_time_to_ms),
        Some(1_709_642_096_000)
    );
    assert_eq!(st.mode, Some(0o644));
    let link = p.stat(&vp("proj/link"), false, Lane::Bulk).await.unwrap();
    assert_eq!(link.kind, Kind::Symlink);
    assert_eq!(p.read_link(&vp("proj/link")).await.unwrap(), b"src/main.rs");
    assert_eq!(
        p.stat(&vp("proj/empty"), false, Lane::Bulk).await.unwrap().kind,
        Kind::Dir
    );
}

#[tokio::test]
async fn tar_gz_is_readable_by_the_tar_crate_and_stores_links() {
    let f = fixture();
    let (bytes, stats) = run(&f, &[uri("mem", "proj")], ArchiveKind::TarGz).await;
    assert_eq!((stats.files, stats.dirs, stats.symlinks), (5, 4, 1));
    let members = tar_members(&bytes);
    let paths: Vec<&str> = members.iter().map(|m| m.0.trim_end_matches('/')).collect();
    assert_eq!(paths, EXPECTED_ORDER);
    let find = |p: &str| members.iter().find(|m| m.0.trim_end_matches('/') == p).unwrap();
    assert_eq!(find("proj/data/big.bin").2, f.big);
    assert_eq!(find("proj/readme.txt").2, b"hello zip and tar");
    assert_eq!(find("proj/ünï cödé.txt").2, b"unicode");
    assert_eq!(find("proj/empty").1, tar::EntryType::Directory);
    let link = find("proj/link");
    assert_eq!(link.1, tar::EntryType::Symlink);
    assert_eq!(link.3.as_deref(), Some("src/main.rs"));
    assert!(link.2.is_empty());
}

#[tokio::test]
async fn tar_gz_round_trips_through_the_archive_provider() {
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let (bytes, _) = run(&f, &[uri("mem", "proj")], ArchiveKind::TarGz).await;
    let p = reopen("out.tar.gz", &bytes, tmp.path()).await;
    assert_eq!(
        p.format(),
        ArchiveFormat::Tar(crate::provider::archive::Compression::Gzip)
    );
    let h = p.open_read(&vp("proj/src/main.rs"), Lane::Bulk).await.unwrap();
    assert_eq!(read_all(h.as_ref(), 1 << 20).await.unwrap(), b"fn main() {}\n");
    assert_eq!(p.read_link(&vp("proj/link")).await.unwrap(), b"src/main.rs");
    let st = p.stat(&vp("proj/readme.txt"), false, Lane::Bulk).await.unwrap();
    assert_eq!(
        st.modified.map(crate::entry::system_time_to_ms),
        Some(1_709_642_096_000)
    );
}

#[tokio::test]
async fn long_names_survive_in_tar_and_zip() {
    let f = fixture();
    let long = format!("{}/{}.txt", "d".repeat(80), "f".repeat(120));
    f.mem.add_file(&format!("deep/{long}"), b"deep data", 0);
    let tmp = tempfile::tempdir().unwrap();
    for (kind, name) in [(ArchiveKind::TarGz, "l.tar.gz"), (ArchiveKind::Zip, "l.zip")] {
        let (bytes, _) = run(&f, &[uri("mem", "deep")], kind).await;
        let p = reopen(name, &bytes, tmp.path()).await;
        let h = p
            .open_read(&vp(&format!("deep/{long}")), Lane::Bulk)
            .await
            .unwrap();
        assert_eq!(
            read_all(h.as_ref(), 1 << 20).await.unwrap(),
            b"deep data",
            "{name}"
        );
    }
}

#[tokio::test]
async fn single_files_and_multiple_locations() {
    let f = fixture();
    let other = MemoryProvider::default();
    other.add_file("docs/note.md", b"# n", 0);
    let resolver = f.resolver.clone().with("other", Arc::new(other));
    let sink = SharedBuf::default();
    let sources = [uri("mem", "single.txt"), uri("other", "docs")];
    let stats = compress(
        &resolver,
        &sources,
        sink.clone(),
        &CompressOptions::new(ArchiveKind::Zip),
    )
    .await
    .unwrap();
    assert_eq!((stats.files, stats.dirs), (2, 1));
    let mut z = zip::ZipArchive::new(io::Cursor::new(sink.bytes())).unwrap();
    let names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    assert_eq!(names, ["single.txt", "docs/", "docs/note.md"]);
    let mut out = String::new();
    z.by_name("docs/note.md")
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert_eq!(out, "# n");
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)]
async fn progress_counts_bytes_and_uses_the_hint() {
    let f = fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut opts = CompressOptions::new(ArchiveKind::Zip);
    opts.total_hint = Some(700_037);
    opts.progress = {
        let seen = Arc::clone(&seen);
        Arc::new(move |done, total| seen.lock().unwrap().push((done, total)))
    };
    compress(
        &f.resolver,
        &[uri("mem", "proj/data"), uri("mem", "proj/readme.txt")],
        SharedBuf::default(),
        &opts,
    )
    .await
    .unwrap();
    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 4, "several chunks: {seen:?}");
    assert!(seen.windows(2).all(|w| w[0].0 < w[1].0), "strictly increasing");
    assert_eq!(seen.last().copied(), Some((700_017, Some(700_037))));
}

#[tokio::test]
async fn bad_selections_are_rejected() {
    let f = fixture();
    let opts = CompressOptions::new(ArchiveKind::Zip);
    let run = |sources: Vec<Uri>| {
        let resolver = f.resolver.clone();
        let opts = opts.clone();
        async move {
            compress(&resolver, &sources, SharedBuf::default(), &opts)
                .await
                .err()
                .map(|e| e.kind)
        }
    };
    assert_eq!(run(vec![]).await, Some(ErrorKind::InvalidArgument));
    assert_eq!(
        run(vec![Uri::root("mem")]).await,
        Some(ErrorKind::InvalidArgument)
    );
    assert_eq!(
        run(vec![uri("mem", "single.txt"), uri("mem", "proj/readme.txt")]).await,
        None
    );
    f.mem.add_file("proj/single.txt", b"x", 0);
    assert_eq!(
        run(vec![uri("mem", "single.txt"), uri("mem", "proj/single.txt")]).await,
        Some(ErrorKind::AlreadyExists)
    );
    assert_eq!(run(vec![uri("mem", "nope")]).await, Some(ErrorKind::NotFound));
    assert_eq!(run(vec![uri("elsewhere", "x")]).await, Some(ErrorKind::NotFound));
}

#[tokio::test]
async fn source_errors_propagate_with_their_kind() {
    let f = fixture();
    f.mem.fail_next(
        "open_read",
        "proj/readme.txt",
        Error::new(ErrorKind::PermissionDenied, "no"),
    );
    let err = compress(
        &f.resolver,
        &[uri("mem", "proj")],
        SharedBuf::default(),
        &CompressOptions::new(ArchiveKind::Zip),
    )
    .await
    .err();
    assert_eq!(err.map(|e| e.kind), Some(ErrorKind::PermissionDenied));
}

#[tokio::test]
async fn a_failing_sink_ends_the_run_with_its_error() {
    let f = fixture();
    for kind in [
        ArchiveKind::Zip,
        ArchiveKind::SevenZ,
        ArchiveKind::TarXz,
        ArchiveKind::TarGz,
    ] {
        let sink = BrokenPipe {
            limit: 100_000,
            written: 0,
        };
        let err = compress(
            &f.resolver,
            &[uri("mem", "proj")],
            sink,
            &CompressOptions::new(kind),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(err.kind, ErrorKind::Io, "{kind:?}: {err}");
        assert_ne!(err.message, WRITER_GONE, "the sink's own error is reported");
    }
}

struct FailingFlush;

impl Sink for FailingFlush {}

impl Write for FailingFlush {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

#[tokio::test]
async fn a_failing_last_flush_fails_the_run() {
    let f = fixture();
    for kind in [
        ArchiveKind::Zip,
        ArchiveKind::SevenZ,
        ArchiveKind::TarXz,
        ArchiveKind::TarGz,
    ] {
        let err = compress(
            &f.resolver,
            &[uri("mem", "proj")],
            FailingFlush,
            &CompressOptions::new(kind),
        )
        .await
        .err();
        assert_eq!(err.map(|e| e.kind), Some(ErrorKind::Io), "{kind:?}");
    }
}

#[test]
fn zip_writer_handles_unknown_sizes_and_forced_zip64() {
    for force in [false, true] {
        let sink = SharedBuf::default();
        let mut zip = ZipStream::new(sink.clone(), 6, None);
        if force {
            zip = zip.with_forced_zip64();
        }
        let mut w: Box<dyn MemberWriter> = Box::new(zip);
        let meta = |name: &str, kind: Kind, size: Option<u64>| EntryMeta {
            path: name.as_bytes().to_vec(),
            kind,
            size,
            mtime: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_709_642_096)),
            mode: Some(0o640),
            link: None,
        };
        w.member(
            &meta("unknown.bin", Kind::File, None),
            &mut io::Cursor::new(vec![7u8; 5000]),
        )
        .unwrap();
        w.member(
            &meta("known.txt", Kind::File, Some(3)),
            &mut io::Cursor::new(b"abc".to_vec()),
        )
        .unwrap();
        w.member(&meta("d", Kind::Dir, None), &mut io::empty()).unwrap();
        w.finish().unwrap();
        let mut z = zip::ZipArchive::new(io::Cursor::new(sink.bytes())).unwrap();
        let mut data = Vec::new();
        z.by_name("unknown.bin").unwrap().read_to_end(&mut data).unwrap();
        assert_eq!(data, vec![7u8; 5000], "force={force}");
        let mut data = Vec::new();
        z.by_name("known.txt").unwrap().read_to_end(&mut data).unwrap();
        assert_eq!(data, b"abc");
        assert_eq!(
            z.by_name("known.txt").unwrap().unix_mode().map(|m| m & 0o777),
            Some(0o640)
        );
        assert!(z.by_name("d/").unwrap().is_dir());
        let zip64 = |name: &[u8], want: bool| {
            assert_eq!(
                version_needed(&sink.bytes(), name),
                if want { 45 } else { 20 },
                "force={force}"
            );
        };
        zip64(b"unknown.bin", true);
        zip64(b"known.txt", force);
        zip64(b"d/", false);
    }
}

#[test]
fn zip_writer_records_files_past_4_gib() {
    const LEN: u64 = (1 << 32) + 3;
    let meta = |name: &str, size: u64| EntryMeta {
        path: name.as_bytes().to_vec(),
        kind: Kind::File,
        size: Some(size),
        mtime: None,
        mode: None,
        link: None,
    };
    let sink = SharedBuf::default();
    let mut w: Box<dyn MemberWriter> = Box::new(ZipStream::new(sink.clone(), 1, None));
    w.member(&meta("big", LEN), &mut io::repeat(0).take(LEN)).unwrap();
    w.finish().unwrap();
    let bytes = sink.bytes();
    let mut z = zip::ZipArchive::new(io::Cursor::new(bytes.clone())).unwrap();
    let big = z.by_index_raw(0).unwrap();
    assert_eq!(big.size(), LEN);
    let at = usize::try_from(big.data_start().unwrap() + big.compressed_size()).unwrap();
    assert_eq!(bytes[at..at + 4], *b"PK\x07\x08");
    let size = u64::from_le_bytes(bytes[at + 16..at + 24].try_into().unwrap());
    assert_eq!(size, LEN, "zip64 descriptor");

    let mut w = ZipStream::new(io::sink(), 1, None);
    let grew = w.member(&meta("grew", 3), &mut io::repeat(0).take(LEN));
    assert_eq!(grew.map_err(|e| e.kind()).err(), Some(io::ErrorKind::InvalidData));
}

fn version_needed(zip: &[u8], name: &[u8]) -> u16 {
    let u16_at = |at: usize| u16::from_le_bytes([zip[at], zip[at + 1]]);
    (0..zip.len() - 46)
        .filter(|&at| zip[at..at + 4] == *b"PK\x01\x02")
        .find(|&at| zip.get(at + 46..at + 46 + usize::from(u16_at(at + 28))) == Some(name))
        .map(|at| u16_at(at + 6))
        .expect("central entry")
}

#[tokio::test]
async fn forced_zip64_archives_open_with_our_reader_too() {
    let sink = SharedBuf::default();
    let mut w: Box<dyn MemberWriter> = Box::new(ZipStream::new(sink.clone(), 1, None).with_forced_zip64());
    let meta = EntryMeta {
        path: b"a.txt".to_vec(),
        kind: Kind::File,
        size: Some(4),
        mtime: None,
        mode: None,
        link: None,
    };
    w.member(&meta, &mut io::Cursor::new(b"data".to_vec())).unwrap();
    w.finish().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let p = reopen("z64.zip", &sink.bytes(), tmp.path()).await;
    let h = p.open_read(&vp("a.txt"), Lane::Bulk).await.unwrap();
    assert_eq!(read_all(h.as_ref(), 100).await.unwrap(), b"data");
}

#[tokio::test]
async fn many_small_files_stream_through_a_small_queue() {
    let mem = MemoryProvider::default();
    for i in 0..300 {
        mem.add_file(&format!("many/f{i:03}.txt"), format!("file {i}").as_bytes(), 0);
    }
    let resolver = StaticResolver::default().with("mem", Arc::new(mem));
    let sink = SharedBuf::default();
    let stats = compress(
        &resolver,
        &[uri("mem", "many")],
        sink.clone(),
        &CompressOptions::new(ArchiveKind::TarGz),
    )
    .await
    .unwrap();
    assert_eq!((stats.files, stats.dirs), (300, 1));
    let members = tar_members(&sink.bytes());
    assert_eq!(members.len(), 301);
    assert_eq!(members[300].2, b"file 299");
}

#[tokio::test]
async fn extract_plan_lists_parents_first_with_relative_paths() {
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let (bytes, _) = run(&f, &[uri("mem", "proj")], ArchiveKind::Zip).await;
    let p = reopen("out.zip", &bytes, tmp.path()).await;
    let whole = extract_plan(&p, &VPath::root()).unwrap();
    assert_eq!(whole.len(), 10);
    assert_eq!(
        whole[0],
        ExtractItem {
            path: vp("proj"),
            kind: Kind::Dir,
            size: 0
        }
    );
    let below = extract_plan(&p, &vp("proj/src")).unwrap();
    let rel: Vec<(String, Kind, u64)> = below.iter().map(|i| (i.path.display(), i.kind, i.size)).collect();
    assert_eq!(
        rel,
        [
            ("lib.rs".to_owned(), Kind::File, 0),
            ("main.rs".to_owned(), Kind::File, 13)
        ]
    );
    let one = extract_plan(&p, &vp("proj/readme.txt")).unwrap();
    assert_eq!(
        one,
        [ExtractItem {
            path: vp("readme.txt"),
            kind: Kind::File,
            size: 17
        }]
    );
    assert_eq!(
        extract_plan(&p, &vp("missing")).err().map(|e| e.kind),
        Some(ErrorKind::NotFound)
    );
    assert!(extract_plan(&p, &vp("proj/empty")).unwrap().is_empty());
}

#[tokio::test]
async fn tar_xz_is_readable_by_the_tar_and_xz_crates() {
    let f = fixture();
    let (bytes, stats) = run(&f, &[uri("mem", "proj")], ArchiveKind::TarXz).await;
    assert_eq!((stats.files, stats.dirs, stats.symlinks), (5, 4, 1));
    assert_eq!(&bytes[..6], b"\xfd7zXZ\0", "xz stream");
    let members = tar_members_of(lzma_rust2::XzReader::new(&bytes[..], false));
    let paths: Vec<&str> = members.iter().map(|m| m.0.trim_end_matches('/')).collect();
    assert_eq!(paths, EXPECTED_ORDER);
    let find = |p: &str| members.iter().find(|m| m.0.trim_end_matches('/') == p).unwrap();
    assert_eq!(find("proj/data/big.bin").2, f.big);
    assert_eq!(find("proj/link").3.as_deref(), Some("src/main.rs"));

    let tmp = tempfile::tempdir().unwrap();
    let p = reopen("out.tar.xz", &bytes, tmp.path()).await;
    assert_eq!(
        p.format(),
        ArchiveFormat::Tar(crate::provider::archive::Compression::Xz)
    );
    let h = p.open_read(&vp("proj/readme.txt"), Lane::Bulk).await.unwrap();
    assert_eq!(read_all(h.as_ref(), 1 << 20).await.unwrap(), b"hello zip and tar");
}

#[tokio::test]
async fn sevenz_round_trips_with_folders_links_modes_and_times() {
    let f = fixture();
    let (bytes, stats) = run(&f, &[uri("mem", "proj")], ArchiveKind::SevenZ).await;
    assert_eq!((stats.files, stats.dirs, stats.symlinks), (5, 4, 1));
    assert_eq!(&bytes[..6], b"7z\xbc\xaf\x27\x1c", "7z signature");
    let tmp = tempfile::tempdir().unwrap();
    let p = reopen("out.7z", &bytes, tmp.path()).await;
    assert_eq!(p.format(), ArchiveFormat::SevenZ);
    let all = p.entries();
    let mut paths: Vec<String> = all
        .iter()
        .map(|e| String::from_utf8_lossy(e.path.as_bytes()).into_owned())
        .collect();
    paths.sort();
    assert_eq!(paths, EXPECTED_ORDER);
    for (path, data) in [
        ("proj/data/big.bin", f.big.clone()),
        ("proj/readme.txt", b"hello zip and tar".to_vec()),
        ("proj/src/lib.rs", Vec::new()),
        ("proj/ünï cödé.txt", b"unicode".to_vec()),
    ] {
        let h = p.open_read(&vp(path), Lane::Bulk).await.unwrap();
        assert_eq!(read_all(h.as_ref(), 1 << 20).await.unwrap(), data, "{path}");
    }
    let kind = |path: &str| all.iter().find(|e| e.path == vp(path)).unwrap().kind;
    assert_eq!(kind("proj/empty"), Kind::Dir);
    assert_eq!(kind("proj/link"), Kind::Symlink);
    assert_eq!(p.read_link(&vp("proj/link")).await.unwrap(), b"src/main.rs");
    let st = p.stat(&vp("proj/readme.txt"), false, Lane::Bulk).await.unwrap();
    assert_eq!(
        st.modified.map(crate::entry::system_time_to_ms),
        Some(1_709_642_096_000)
    );
    assert_eq!(st.mode, Some(0o644));
    let dir = p.stat(&vp("proj/src"), false, Lane::Bulk).await.unwrap();
    assert_eq!(dir.mode, Some(0o755));
    let raw =
        sevenz_rust2::Archive::read(&mut io::Cursor::new(&bytes), &sevenz_rust2::Password::empty()).unwrap();
    for e in &raw.files {
        assert_eq!(
            e.windows_attributes & SEVENZ_DIRECTORY != 0,
            e.is_directory,
            "{}",
            e.name
        );
    }
    assert!(raw.files.iter().any(|e| e.is_directory));
}

#[tokio::test]
async fn sevenz_goes_straight_into_a_file_and_spools_for_a_pipe() {
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let mut opts = CompressOptions::new(ArchiveKind::SevenZ);
    opts.spool_dir = Some(tmp.path().join("spool"));

    let file = std::fs::File::create(tmp.path().join("direct.7z")).unwrap();
    compress(&f.resolver, &[uri("mem", "single.txt")], file, &opts)
        .await
        .unwrap();
    assert!(!tmp.path().join("spool").exists(), "a file needs no spool");
    let direct = std::fs::read(tmp.path().join("direct.7z")).unwrap();

    let sink = SharedBuf::default();
    compress(&f.resolver, &[uri("mem", "single.txt")], sink.clone(), &opts)
        .await
        .unwrap();
    assert!(tmp.path().join("spool").is_dir(), "a pipe is spooled");
    assert_eq!(
        std::fs::read_dir(tmp.path().join("spool")).unwrap().count(),
        0,
        "spool file leaves nothing"
    );
    assert_eq!(sink.bytes(), direct, "same archive either way");
    let p = reopen("s.7z", &direct, tmp.path()).await;
    let h = p.open_read(&vp("single.txt"), Lane::Bulk).await.unwrap();
    assert_eq!(read_all(h.as_ref(), 1 << 20).await.unwrap(), b"just one");
}

#[tokio::test]
async fn a_spooled_sevenz_stops_before_it_fills_the_phone() {
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let mut opts = CompressOptions::new(ArchiveKind::SevenZ);
    opts.spool_dir = Some(tmp.path().join("spool"));
    opts.room = Room::new(
        100,
        Arc::new(|_| {
            Ok(crate::sys::VfsInfo {
                free: 50,
                total: 10_000,
                used: 9_950,
                read_only: false,
                name_max: 255,
            })
        }),
    );
    let file = std::fs::File::create(tmp.path().join("direct.7z")).unwrap();
    compress(&f.resolver, &[uri("mem", "single.txt")], file, &opts)
        .await
        .unwrap();
    let Err(err) = compress(
        &f.resolver,
        &[uri("mem", "single.txt")],
        SharedBuf::default(),
        &opts,
    )
    .await
    else {
        panic!("spooled although no room was left");
    };
    assert_eq!(err.kind, ErrorKind::NoSpace, "{err:?}");
    assert_eq!(std::fs::read_dir(tmp.path().join("spool")).unwrap().count(), 0);
}

#[tokio::test]
async fn a_spooled_sevenz_that_runs_out_of_room_midway_says_no_space() {
    let f = fixture();
    f.mem.add_file("huge.bin", &noise(6 << 20, 9), 0);
    let tmp = tempfile::tempdir().unwrap();
    let mut opts = CompressOptions::new(ArchiveKind::SevenZ);
    opts.spool_dir = Some(tmp.path().join("spool"));
    let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&probes);
    opts.room = Room::new(
        100,
        Arc::new(move |_| {
            let free = if seen.fetch_add(1, Ordering::Relaxed) == 0 {
                1 << 30
            } else {
                0
            };
            Ok(crate::sys::VfsInfo {
                free,
                total: 1 << 40,
                used: 0,
                read_only: false,
                name_max: 255,
            })
        }),
    );
    let Err(err) = compress(
        &f.resolver,
        &[uri("mem", "huge.bin")],
        SharedBuf::default(),
        &opts,
    )
    .await
    else {
        panic!("spooled past the reserve");
    };
    assert!(
        probes.load(Ordering::Relaxed) >= 2,
        "checked again while spooling"
    );
    assert_eq!(err.kind, ErrorKind::NoSpace, "{err:?}");
}

#[tokio::test]
async fn a_pipe_is_no_seekable_file() {
    let (_read, write) = rustix::pipe::pipe().unwrap();
    assert!(std::fs::File::from(write).into_spool().is_err());
    let tmp = tempfile::tempfile().unwrap();
    tmp.into_spool().unwrap();
}

#[test]
fn sevenz_dictionary_fits_the_file() {
    assert_eq!(sevenz_dict(Some(0)), 64 << 10);
    assert_eq!(sevenz_dict(Some(100)), 64 << 10);
    assert_eq!(sevenz_dict(Some(65_537)), 128 << 10);
    assert_eq!(sevenz_dict(Some(1 << 20)), 1 << 20);
    assert_eq!(sevenz_dict(Some(5 << 20)), 8 << 20);
    assert_eq!(sevenz_dict(Some(9 << 20)), 8 << 20);
    assert_eq!(sevenz_dict(Some(u64::MAX)), 8 << 20);
    assert_eq!(sevenz_dict(None), 8 << 20);
}

#[test]
fn only_tar_needs_sizes_up_front() {
    assert!(ArchiveKind::TarGz.needs_size());
    assert!(ArchiveKind::TarXz.needs_size());
    assert!(!ArchiveKind::Zip.needs_size());
    assert!(!ArchiveKind::SevenZ.needs_size());
}

#[tokio::test]
async fn tar_streams_files_of_known_size_in_chunks() {
    let f = fixture();
    for kind in [ArchiveKind::TarXz, ArchiveKind::TarGz] {
        let calls = Arc::new(Mutex::new(0usize));
        let mut opts = CompressOptions::new(kind);
        opts.progress = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_, _| *calls.lock().unwrap() += 1)
        };
        compress(
            &f.resolver,
            &[uri("mem", "proj/data/big.bin")],
            SharedBuf::default(),
            &opts,
        )
        .await
        .unwrap();
        assert!(
            *calls.lock().unwrap() >= 3,
            "{kind:?}: read in chunks, not spooled"
        );
    }
}

mod passwords;

#[tokio::test]
async fn a_member_that_cannot_be_read_is_named_in_the_error() {
    for (op, path) in [
        ("open_read", "proj/src/main.rs"),
        ("list", "proj/src"),
        ("read_link", "proj/link"),
    ] {
        let f = fixture();
        f.mem
            .fail_next(op, path, Error::new(ErrorKind::PermissionDenied, "denied"));
        let err = compress(
            &f.resolver,
            &[uri("mem", "proj")],
            SharedBuf::default(),
            &CompressOptions::new(ArchiveKind::Zip),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied, "{op}");
        assert_eq!(err.subject, Some(uri("mem", path)), "{op}");
    }
}

#[tokio::test]
async fn a_source_that_cannot_be_reached_is_named_in_the_error() {
    let f = fixture();
    f.mem
        .fail_next("stat", "single.txt", Error::kind(ErrorKind::ConnectionLost));
    let err = compress(
        &f.resolver,
        &[uri("mem", "single.txt")],
        SharedBuf::default(),
        &CompressOptions::new(ArchiveKind::TarGz),
    )
    .await
    .unwrap_err();
    assert_eq!(err.subject, Some(uri("mem", "single.txt")));
}

#[tokio::test]
async fn a_server_folder_that_leads_back_into_a_folder_above_it_is_left_out() {
    let mem = MemoryProvider::default().hiding_links();
    mem.add_file("s/a/x", b"1", 0);
    mem.add_symlink("s/a/up", "..");
    mem.add_symlink("s/a/me", ".");
    mem.add_file("s/b", b"22", 0);
    let resolver = StaticResolver::default().with("mem", Arc::new(mem));
    for source in ["s", "s/a"] {
        let sink = SharedBuf::default();
        let stats = compress(
            &resolver,
            &[uri("mem", source)],
            sink.clone(),
            &CompressOptions::new(ArchiveKind::Zip),
        )
        .await
        .unwrap();
        let mut z = zip::ZipArchive::new(io::Cursor::new(sink.bytes())).unwrap();
        let names: Vec<String> = (0..z.len())
            .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        let expected: &[&str] = if source == "s" {
            &["s/", "s/a/", "s/a/x", "s/b"]
        } else {
            &["a/", "a/x"]
        };
        assert_eq!(names, expected, "{source}");
        assert_eq!(stats.skipped, 2, "{source}");
    }
}

#[tokio::test]
async fn the_same_listing_in_a_sibling_is_compressed_in_full() {
    let mem = MemoryProvider::default().hiding_links();
    for dir in ["s/one", "s/two", "s/one/again"] {
        mem.add_file(&format!("{dir}/x"), b"1", 0);
        mem.add_file(&format!("{dir}/y"), b"1", 0);
    }
    let resolver = StaticResolver::default().with("mem", Arc::new(mem));
    let sink = SharedBuf::default();
    let stats = compress(
        &resolver,
        &[uri("mem", "s")],
        sink.clone(),
        &CompressOptions::new(ArchiveKind::Zip),
    )
    .await
    .unwrap();
    assert_eq!((stats.dirs, stats.files, stats.skipped), (4, 6, 0));
}

#[tokio::test]
async fn compressing_many_picked_items_looks_at_the_folder_above_them_once() {
    for (what, looks) in [("file", 0), ("dir", 1)] {
        let mem = MemoryProvider::default().hiding_links();
        for n in 0..5 {
            mem.add_file(&format!("s/file{n}"), b"1", 0);
            mem.add_file(&format!("s/dir{n}/x"), b"1", 0);
        }
        let resolver = StaticResolver::default().with("mem", Arc::new(mem.clone()));
        let picked: Vec<Uri> = (0..5).map(|n| uri("mem", &format!("s/{what}{n}"))).collect();
        let opts = CompressOptions::new(ArchiveKind::Zip);
        compress(&resolver, &picked, SharedBuf::default(), &opts)
            .await
            .unwrap();
        let looked = mem.calls().iter().filter(|c| *c == "list s").count();
        assert_eq!(looked, looks, "{what}");
    }
}

#[derive(Clone)]
struct IntoServer {
    mem: MemoryProvider,
    at: &'static str,
    buf: SharedBuf,
}

impl Write for IntoServer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.buf.write(buf)?;
        self.mem.add_file(self.at, &self.buf.bytes(), 0);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sink for IntoServer {}

#[tokio::test]
async fn a_loop_back_into_the_folder_the_archive_goes_to_leaves_out_the_archive_too() {
    let mem = MemoryProvider::default().hiding_links();
    mem.add_file("s/x/f", &noise(400_000, 7), 0);
    mem.add_symlink("s/x/up", "..");
    mem.add_file("s/other", b"22", 0);
    let resolver = StaticResolver::default().with("mem", Arc::new(mem.clone()));
    let sink = IntoServer {
        mem,
        at: "s/x.zip",
        buf: SharedBuf::default(),
    };
    let opts = CompressOptions {
        writing: vec![b"x.zip".to_vec(), b".x.zip.lautta-part".to_vec()],
        ..CompressOptions::new(ArchiveKind::Zip)
    };
    let stats = compress(&resolver, &[uri("mem", "s/x")], sink.clone(), &opts)
        .await
        .unwrap();
    let mut z = zip::ZipArchive::new(io::Cursor::new(sink.buf.bytes())).unwrap();
    let names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    assert_eq!(names, ["x/", "x/f"]);
    assert_eq!(stats.skipped, 1);
}

#[tokio::test]
async fn links_that_do_not_tell_where_they_lead_go_in_as_what_they_show() {
    let mem = MemoryProvider::default().with_untold_links();
    mem.add_file("s/own", b"1", 0);
    mem.add_file("shared/x", b"22", 0);
    mem.add_symlink("s/linked", "../shared");
    mem.add_symlink("s/note", "own");
    mem.add_symlink("s/up", "../s");
    let resolver = StaticResolver::default().with("mem", Arc::new(mem));
    let sink = SharedBuf::default();
    let opts = CompressOptions::new(ArchiveKind::Zip);
    let stats = compress(&resolver, &[uri("mem", "s")], sink.clone(), &opts)
        .await
        .unwrap();
    let mut z = zip::ZipArchive::new(io::Cursor::new(sink.bytes())).unwrap();
    let mut names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["s/", "s/linked/", "s/linked/x", "s/note", "s/own"]);
    assert_eq!((stats.symlinks, stats.skipped), (0, 1));
}

fn zip_of(metas: &[(EntryMeta, Vec<u8>)]) -> Vec<u8> {
    let sink = SharedBuf::default();
    let mut w: Box<dyn MemberWriter> = Box::new(ZipStream::new(sink.clone(), 6, None));
    for (meta, data) in metas {
        w.member(meta, &mut io::Cursor::new(data.clone())).unwrap();
    }
    w.finish().unwrap();
    sink.bytes()
}

fn file_meta(name: &str, secs: u64) -> EntryMeta {
    EntryMeta {
        path: name.as_bytes().to_vec(),
        kind: Kind::File,
        size: None,
        mtime: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
        mode: None,
        link: None,
    }
}

#[test]
fn streamed_zip_members_say_their_sizes_follow_the_data() {
    let bytes = zip_of(&[(file_meta("a.txt", 1_700_000_000), b"first member".to_vec())]);
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    assert_eq!(flags, 0x0808, "data descriptor and UTF-8 name");
}

#[tokio::test]
async fn zip_members_keep_their_time_to_the_second() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = zip_of(&[(file_meta("odd.txt", 1_700_000_001), b"x".to_vec())]);
    let p = reopen("t.zip", &bytes, tmp.path()).await;
    let e = p.stat(&vp("odd.txt"), true, Lane::Interactive).await.unwrap();
    assert_eq!(
        e.modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_001))
    );
}

#[tokio::test]
async fn a_zip_of_65535_members_opens() {
    let dir = |i: usize| EntryMeta {
        path: format!("d{i}").into_bytes(),
        kind: Kind::Dir,
        size: None,
        mtime: None,
        mode: None,
        link: None,
    };
    let metas: Vec<(EntryMeta, Vec<u8>)> = (0..0xFFFF).map(|i| (dir(i), Vec::new())).collect();
    let bytes = zip_of(&metas);
    assert_eq!(
        zip::ZipArchive::new(io::Cursor::new(bytes.clone()))
            .unwrap()
            .len(),
        0xFFFF
    );
    let tmp = tempfile::tempdir().unwrap();
    let p = reopen("many.zip", &bytes, tmp.path()).await;
    let last = p.stat(&vp("d65534"), true, Lane::Interactive).await.unwrap();
    assert_eq!(last.kind, Kind::Dir);
}

#[tokio::test]
async fn tar_keeps_modes_and_counts_what_it_leaves_out() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("f.txt"), b"data").unwrap();
    std::fs::create_dir(src.join("d")).unwrap();
    std::fs::set_permissions(
        src.join("f.txt"),
        std::os::unix::fs::PermissionsExt::from_mode(0o640),
    )
    .unwrap();
    std::fs::set_permissions(src.join("d"), std::os::unix::fs::PermissionsExt::from_mode(0o750)).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        src.join("fifo"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let local = crate::provider::local::LocalProvider::new(tmp.path().to_path_buf());
    let resolver = StaticResolver::default().with("loc", Arc::new(local));
    let sink = SharedBuf::default();
    let stats = compress(
        &resolver,
        &[uri("loc", "src")],
        sink.clone(),
        &CompressOptions::new(ArchiveKind::TarGz),
    )
    .await
    .unwrap();
    assert_eq!(stats.skipped, 1);
    let bytes = sink.bytes();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
    let mut modes: Vec<(String, u32)> = archive
        .entries()
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.path().unwrap().to_string_lossy().into_owned(),
                e.header().mode().unwrap(),
            )
        })
        .collect();
    modes.sort();
    assert_eq!(
        modes,
        [
            ("src".to_owned(), 0o755),
            ("src/d".to_owned(), 0o750),
            ("src/f.txt".to_owned(), 0o640)
        ]
    );
}

#[tokio::test]
async fn compress_reads_and_reports_in_256_kib_steps() {
    let f = fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut opts = CompressOptions::new(ArchiveKind::Zip);
    opts.progress = {
        let seen = Arc::clone(&seen);
        Arc::new(move |done, _| seen.lock().unwrap().push(done))
    };
    compress(
        &f.resolver,
        &[uri("mem", "proj/data/big.bin")],
        SharedBuf::default(),
        &opts,
    )
    .await
    .unwrap();
    let mut steps = seen.lock().unwrap().clone();
    steps.dedup();
    assert_eq!(steps, [262_144, 524_288, 700_000]);
}

struct Unsized(MemoryProvider);

struct UnsizedHandle(Box<dyn ReadHandle>);

#[async_trait::async_trait]
impl ReadHandle for UnsizedHandle {
    fn size(&self) -> Option<u64> {
        None
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        self.0.read_at(offset, max).await
    }
}

fn without_size(mut e: Entry) -> Entry {
    e.size = None;
    e
}

#[async_trait::async_trait]
impl Provider for Unsized {
    fn capabilities(&self) -> crate::entry::Capabilities {
        self.0.capabilities()
    }

    async fn list(&self, dir: &VPath, lane: Lane, out: mpsc::Sender<Vec<Entry>>) -> Result<()> {
        let (tx, mut rx) = mpsc::channel(4);
        let inner = self.0.list(dir, lane, tx);
        let forward = async {
            while let Some(batch) = rx.recv().await {
                out.send(batch.into_iter().map(without_size).collect()).await.ok();
            }
        };
        let (res, ()) = tokio::join!(inner, forward);
        res
    }

    async fn stat(&self, path: &VPath, follow: bool, lane: Lane) -> Result<Entry> {
        self.0.stat(path, follow, lane).await.map(without_size)
    }

    async fn read_link(&self, path: &VPath) -> Result<Vec<u8>> {
        self.0.read_link(path).await
    }

    async fn make_dir(&self, path: &VPath, exclusive: bool) -> Result<()> {
        self.0.make_dir(path, exclusive).await
    }

    async fn make_file(&self, path: &VPath) -> Result<()> {
        self.0.make_file(path).await
    }

    async fn remove_file(&self, path: &VPath) -> Result<()> {
        self.0.remove_file(path).await
    }

    async fn remove_dir(&self, path: &VPath) -> Result<()> {
        self.0.remove_dir(path).await
    }

    async fn rename(&self, from: &VPath, to: &VPath, mode: crate::provider::RenameMode) -> Result<()> {
        self.0.rename(from, to, mode).await
    }

    async fn set_attributes(&self, path: &VPath, changes: crate::provider::AttributeChanges) -> Result<()> {
        self.0.set_attributes(path, changes).await
    }

    async fn make_symlink(&self, target: &[u8], link: &VPath) -> Result<()> {
        self.0.make_symlink(target, link).await
    }

    async fn make_hardlink(&self, existing: &VPath, new_path: &VPath) -> Result<()> {
        self.0.make_hardlink(existing, new_path).await
    }

    async fn open_read(&self, path: &VPath, lane: Lane) -> Result<Box<dyn ReadHandle>> {
        let h = self.0.open_read(path, lane).await?;
        Ok(Box::new(UnsizedHandle(h)))
    }

    async fn upload_from(
        &self,
        src: std::os::fd::OwnedFd,
        dst: &VPath,
        opts: crate::provider::WriteOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.0.upload_from(src, dst, opts, progress).await
    }

    async fn download_into(
        &self,
        src: &VPath,
        dst: std::os::fd::OwnedFd,
        opts: crate::provider::ReadOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.0.download_into(src, dst, opts, progress).await
    }

    async fn server_copy(
        &self,
        from: &VPath,
        to: &VPath,
        opts: crate::provider::CopyOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.0.server_copy(from, to, opts, progress).await
    }

    async fn checksum(&self, path: &VPath, algorithm: &str) -> Result<Vec<u8>> {
        self.0.checksum(path, algorithm).await
    }

    async fn space(&self, dir: &VPath) -> Result<crate::provider::SpaceInfo> {
        self.0.space(dir).await
    }
}

async fn tar_of_unsized(len: u64) -> Result<Vec<(String, tar::EntryType, Vec<u8>, Option<String>)>> {
    let mem = MemoryProvider::default();
    mem.add_file("f.bin", &vec![0u8; usize::try_from(len).unwrap()], 0);
    let resolver = StaticResolver::default().with("u", Arc::new(Unsized(mem)));
    let sink = SharedBuf::default();
    let mut opts = CompressOptions::new(ArchiveKind::TarGz);
    opts.level = 1;
    compress(&resolver, &[uri("u", "f.bin")], sink.clone(), &opts).await?;
    Ok(tar_members(&sink.bytes()))
}

#[tokio::test]
async fn tar_takes_a_file_of_unknown_size_up_to_64_mib() {
    let members = tar_of_unsized(64 << 20).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].2.len(), 64 << 20);
}

#[tokio::test]
async fn tar_refuses_a_file_of_unknown_size_over_64_mib() {
    let err = tar_of_unsized((64 << 20) + 1).await.err().map(|e| e.kind);
    assert_eq!(err, Some(ErrorKind::Unsupported));
}

struct Slow {
    file: std::fs::File,
    open: Arc<AtomicBool>,
    park: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
}

impl Write for Slow {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some((reached, release)) = self.park.take() {
            reached.send(()).ok();
            release.recv().ok();
        }
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Read for Slow {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for Slow {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

impl Sink for Slow {
    fn into_spool(self) -> std::result::Result<Box<dyn Spool>, Self> {
        Ok(Box::new(self))
    }
}

impl Drop for Slow {
    fn drop(&mut self) {
        self.open.store(false, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn what_waits_for_space_waits_until_a_canceled_archive_has_closed_its_file() {
    for kind in [ArchiveKind::Zip, ArchiveKind::TarGz, ArchiveKind::SevenZ] {
        let open = Arc::new(AtomicBool::new(true));
        let (reached, parked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let sink = Slow {
            file: tempfile::tempfile().unwrap(),
            open: Arc::clone(&open),
            park: Some((reached, released)),
        };
        let room = Room::default();
        let mut opts = CompressOptions::new(kind);
        opts.uses_room = Some(Arc::new(room.running(0, true)));
        let packing = tokio::spawn(async move {
            let mem = MemoryProvider::default();
            mem.add_file("f", &noise(1 << 20, 3), 0);
            let resolver = StaticResolver::default().with("m", Arc::new(mem));
            compress(&resolver, &[uri("m", "f")], sink, &opts).await
        });
        let parked = tokio::task::spawn_blocking(move || parked.recv());
        parked.await.unwrap().unwrap();
        packing.abort();
        assert!(packing.await.unwrap_err().is_cancelled());
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let space = || {
            looks.fetch_add(1, Ordering::SeqCst);
            let free = if open.load(Ordering::SeqCst) { 0 } else { 1 << 30 };
            async move { Ok((free, 1 << 30)) }
        };
        let film = room.claim(PHONE, Need::until_the_original_goes(1), space);
        let closing = async {
            crate::wait::eventually("it to look", || looks.load(Ordering::SeqCst) > 0).await;
            release.send(()).unwrap();
        };
        let (film, ()) = tokio::join!(film, closing);
        assert!(film.is_ok(), "{kind:?}: {:?}", film.err());
    }
}
