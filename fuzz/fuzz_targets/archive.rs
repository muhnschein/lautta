// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use std::sync::{Arc, OnceLock};

use lautta_core::entry::Kind;
use lautta_core::provider::archive::ArchiveProvider;
use lautta_core::room::Room;
use lautta_fuzz::{app_panic_rules, one_file, read_whole, runtime};
use libfuzzer_sys::fuzz_target;
use tempfile::TempDir;

const NAMES: [&str; 12] = [
    "a.zip",
    "a.tar",
    "a.tar.gz",
    "a.tgz",
    "a.tar.bz2",
    "a.tar.xz",
    "a.7z",
    "a.gz",
    "a.bz2",
    "a.xz",
    "a.jar",
    "a.cbz",
];

fn cache() -> &'static TempDir {
    static CACHE: OnceLock<TempDir> = OnceLock::new();
    CACHE.get_or_init(|| tempfile::tempdir().expect("fuzz cache dir"))
}

fuzz_target!(
    init: app_panic_rules(),
    |data: &[u8]| {
        let Some((&pick, body)) = data.split_first() else {
            return;
        };
        let name = NAMES[usize::from(pick) % NAMES.len()];
        let (mem, path) = one_file(name, body);
        let dir = cache().path().join("run");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        runtime().block_on(async {
            let Ok(archive) = ArchiveProvider::open(mem, path, dir.clone(), Room::default(), None).await else {
                return;
            };
            let archive = Arc::new(archive);
            for entry in archive.entries().into_iter().take(64) {
                if entry.kind == Kind::File {
                    read_whole(archive.as_ref(), &entry.path).await;
                }
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
);
