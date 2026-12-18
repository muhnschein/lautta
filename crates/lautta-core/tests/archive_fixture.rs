// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lautta_core::entry::Kind;
use lautta_core::error::ErrorKind;
use lautta_core::provider::archive::{ArchiveFormat, ArchiveProvider};
use lautta_core::provider::memory::MemoryProvider;
use lautta_core::provider::{read_all, Lane, Provider};
use lautta_core::room::Room;
use lautta_core::VPath;
use std::sync::Arc;

const FIXTURE: &[u8] = include_bytes!("fixtures/sample.7z");

#[tokio::test]
async fn sevenz_fixture_lists_and_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let mem = MemoryProvider::default();
    mem.add_file("sample.7z", FIXTURE, 0);
    let path = VPath::parse(b"sample.7z").unwrap();
    let p = ArchiveProvider::open(
        Arc::new(mem),
        path,
        tmp.path().to_path_buf(),
        Room::default(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(p.format(), ArchiveFormat::SevenZ);
    let entries = p.entries();
    let listed: Vec<(String, Kind)> = entries.iter().map(|e| (e.path.display(), e.kind)).collect();
    assert_eq!(
        listed,
        [
            ("docs".to_owned(), Kind::Dir),
            ("docs/readme.md".to_owned(), Kind::File),
            ("top.txt".to_owned(), Kind::File)
        ]
    );
    let h = p
        .open_read(&VPath::parse(b"docs/readme.md").unwrap(), Lane::Bulk)
        .await
        .unwrap();
    assert_eq!(read_all(h.as_ref(), 1 << 20).await.unwrap(), b"# hello from 7z\n");
}

const SOLID: [(&str, &[u8]); 3] = [
    ("deflate.7z", include_bytes!("fixtures/deflate.7z")),
    ("bzip2.7z", include_bytes!("fixtures/bzip2.7z")),
    ("ppmd.7z", include_bytes!("fixtures/ppmd.7z")),
];

#[tokio::test]
async fn sevenz_codecs_read_every_entry_of_a_solid_block() {
    for (name, bytes) in SOLID {
        let tmp = tempfile::tempdir().unwrap();
        let mem = MemoryProvider::default();
        mem.add_file(name, bytes, 0);
        let path = VPath::parse(name.as_bytes()).unwrap();
        let p = ArchiveProvider::open(
            Arc::new(mem),
            path,
            tmp.path().to_path_buf(),
            Room::default(),
            None,
        )
        .await
        .unwrap();
        for (entry, want) in [
            ("b.txt", &b"bravo bravo bravo\n"[..]),
            ("a.txt", b"alpha alpha alpha\n"),
        ] {
            let h = p
                .open_read(&VPath::parse(entry.as_bytes()).unwrap(), Lane::Bulk)
                .await
                .unwrap_or_else(|e| panic!("{name} {entry}: {e}"));
            let got = read_all(h.as_ref(), 1 << 20)
                .await
                .unwrap_or_else(|e| panic!("{name} {entry}: {e}"));
            assert_eq!(got, want, "{name} {entry}");
        }
    }
}

async fn open_fixture(name: &str, bytes: &[u8], cache: &std::path::Path) -> ArchiveProvider {
    let mem = MemoryProvider::default();
    mem.add_file(name, bytes, 0);
    ArchiveProvider::open(
        Arc::new(mem),
        VPath::parse(name.as_bytes()).unwrap(),
        cache.to_path_buf(),
        Room::default(),
        None,
    )
    .await
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

const REFERENCE_TARS: [(&str, &[u8]); 3] = [
    ("hello.tar.bz2", include_bytes!("fixtures/hello.tar.bz2")),
    ("hello.tar.xz", include_bytes!("fixtures/hello.tar.xz")),
    ("hello.tar.zst", include_bytes!("fixtures/hello.tar.zst")),
];

#[tokio::test]
async fn tars_packed_by_bzip2_xz_and_libzstd_read_every_entry() {
    for (name, bytes) in REFERENCE_TARS {
        let tmp = tempfile::tempdir().unwrap();
        let p = open_fixture(name, bytes, tmp.path()).await;
        for (entry, want) in [("top.txt", &b"top level\n"[..]), ("docs/readme.md", b"# hello\n")] {
            let h = p
                .open_read(&VPath::parse(entry.as_bytes()).unwrap(), Lane::Bulk)
                .await
                .unwrap_or_else(|e| panic!("{name} {entry}: {e}"));
            let got = read_all(h.as_ref(), 1 << 20)
                .await
                .unwrap_or_else(|e| panic!("{name} {entry}: {e}"));
            assert_eq!(got, want, "{name} {entry}");
        }
    }
}

#[tokio::test]
async fn zstd_packed_7z_lists_its_entry_and_says_its_packing_is_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let p = open_fixture("zstd.7z", include_bytes!("fixtures/zstd.7z"), tmp.path()).await;
    let listed: Vec<String> = p.entries().iter().map(|e| e.path.display()).collect();
    assert_eq!(listed, ["a.txt"]);
    let read = match p.open_read(&VPath::parse(b"a.txt").unwrap(), Lane::Bulk).await {
        Ok(h) => read_all(h.as_ref(), 1 << 20).await,
        Err(e) => Err(e),
    };
    assert_eq!(read.map_err(|e| e.kind), Err(ErrorKind::UnknownPacking));
}
