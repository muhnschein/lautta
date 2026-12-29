// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use lautta_core::app::Core;
use lautta_core::entry::{cap, Capabilities};
use lautta_core::locations::{Location, LocationKind, LocationRegistry};
use lautta_core::paths::AppPaths;
use lautta_core::provider::memory::MemoryProvider;
use lautta_core::provider::{no_progress, ProgressSink};
use lautta_core::{Error, ErrorKind, Uri};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const PDF: &[u8] = b"%PDF-1.4 scanned pages";

struct Home {
    _dir: tempfile::TempDir,
    root: PathBuf,
    core: Arc<Core>,
    pdf: PathBuf,
}

async fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("Documents/Letters")).unwrap();
    let paths = AppPaths::new(&root);
    let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
    let core = Core::open_with(paths, registry).await.unwrap();
    let pdf = root.join("built.pdf");
    std::fs::write(&pdf, PDF).unwrap();
    Home {
        _dir: dir,
        root,
        core,
        pdf,
    }
}

fn uri(s: &str) -> Uri {
    Uri::parse(s).unwrap()
}

fn server(h: &Home, caps: &[&str]) -> Arc<MemoryProvider> {
    let mem = Arc::new(MemoryProvider::new(Capabilities::with(caps)));
    mem.add_dir("scans");
    let location = Location::remote(
        "nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        Some("sftp://nas.home".into()),
    );
    h.core
        .locations
        .register(location, Arc::<MemoryProvider>::clone(&mem));
    mem
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn scan_lands_in_the_device_folder_under_a_free_name() {
    let h = home().await;
    let dest = uri("lautta://user-documents/Letters");
    let saved = h
        .core
        .save_scan(&h.pdf, &dest, " Scan 2026-11-12 ", no_progress())
        .await
        .unwrap();
    assert_eq!(
        saved,
        uri("lautta://user-documents/Letters/Scan%202026-11-12.pdf")
    );
    let folder = h.root.join("Documents/Letters");
    assert_eq!(std::fs::read(folder.join("Scan 2026-11-12.pdf")).unwrap(), PDF);
    let again = h
        .core
        .save_scan(&h.pdf, &dest, "Scan 2026-11-12", no_progress())
        .await
        .unwrap();
    assert_eq!(
        again,
        uri("lautta://user-documents/Letters/Scan%202026-11-12%202.pdf")
    );
    assert_eq!(names(&folder), ["Scan 2026-11-12 2.pdf", "Scan 2026-11-12.pdf"]);
    assert!(h.pdf.exists(), "built file is left to its owner");
}

#[tokio::test]
async fn scan_is_uploaded_to_a_server_folder_with_progress() {
    let h = home().await;
    let mem = server(&h, &[cap::WRITE]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink: ProgressSink = {
        let seen = Arc::clone(&seen);
        Arc::new(move |done, total| seen.lock().unwrap().push((done, total)))
    };
    let saved = h
        .core
        .save_scan(&h.pdf, &uri("lautta://nas/scans"), "contract", sink)
        .await
        .unwrap();
    assert_eq!(saved, uri("lautta://nas/scans/contract.pdf"));
    assert_eq!(mem.read_file("scans/contract.pdf").as_deref(), Some(PDF));
    assert_eq!(mem.paths(), ["scans", "scans/contract.pdf"]);
    let size = PDF.len() as u64;
    assert_eq!(seen.lock().unwrap().last(), Some(&(size, Some(size))));
}

#[tokio::test]
async fn cut_upload_leaves_no_file_behind() {
    let h = home().await;
    let mem = server(&h, &[cap::WRITE]);
    let dest = uri("lautta://nas/scans");
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |name| {
        server.fail_next("upload_from", name, Error::kind(ErrorKind::ConnectionLost));
    });
    let e = h
        .core
        .save_scan(&h.pdf, &dest, "contract", no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::ConnectionLost);
    assert_eq!(mem.paths(), ["scans"]);
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("rename", move |name| {
        server.fail_next("rename", name, Error::kind(ErrorKind::NoSpace));
    });
    let e = h
        .core
        .save_scan(&h.pdf, &dest, "contract", no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NoSpace);
    assert_eq!(mem.paths(), ["scans"]);
    h.core
        .save_scan(&h.pdf, &dest, "contract", no_progress())
        .await
        .unwrap();
    assert_eq!(mem.paths(), ["scans", "scans/contract.pdf"]);
}

#[tokio::test]
async fn leftover_of_an_earlier_try_does_not_block_saving() {
    let h = home().await;
    let folder = h.root.join("Documents/Letters");
    std::fs::write(folder.join(".bill.pdf.lautta-part"), b"half").unwrap();
    h.core
        .save_scan(
            &h.pdf,
            &uri("lautta://user-documents/Letters"),
            "bill",
            no_progress(),
        )
        .await
        .unwrap();
    assert_eq!(names(&folder), [".bill.pdf.lautta-part", "bill.pdf"]);
    assert_eq!(
        std::fs::read(folder.join(".bill.pdf.lautta-part")).unwrap(),
        b"half"
    );
    assert_eq!(std::fs::read(folder.join("bill.pdf")).unwrap(), PDF);
}

#[tokio::test]
async fn bad_destinations_names_and_sources_are_refused() {
    let h = home().await;
    let dest = uri("lautta://user-documents/Letters");
    let folder = h.root.join("Documents/Letters");
    let e = h
        .core
        .save_scan(&h.pdf, &dest, "a/b", no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidName);
    let gone = h.root.join("gone.pdf");
    let e = h
        .core
        .save_scan(&gone, &dest, "x", no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let e = h
        .core
        .save_scan(&h.pdf, &uri("lautta://nowhere/"), "x", no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let e = h
        .core
        .save_scan(
            &h.pdf,
            &uri("lautta://user-documents/Missing"),
            "x",
            no_progress(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(names(&folder).is_empty());
    let mem = server(&h, &[cap::WRITE, cap::READ_ONLY]);
    let e = h
        .core
        .save_scan(&h.pdf, &uri("lautta://nas/scans"), "x", no_progress())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::ReadOnlyFilesystem);
    assert_eq!(mem.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn saved_scan_shows_up_in_a_cached_folder_listing() {
    let h = home().await;
    let dest = uri("lautta://user-documents/Letters");
    h.core.dircache.put(&dest, &[]).unwrap();
    h.core
        .save_scan(&h.pdf, &dest, "bill", no_progress())
        .await
        .unwrap();
    assert!(h.core.dircache.get(&dest).unwrap().is_none());
}

#[tokio::test]
async fn a_failed_scan_keeps_another_upload() {
    let h = home().await;
    let mem = server(&h, &[cap::WRITE]);
    let dest = uri("lautta://nas/scans");
    let part = "scans/.contract.pdf.lautta-part";
    mem.add_file(part, b"other upload", 10);
    let server = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |name| {
        server.fail_next("upload_from", name, Error::kind(ErrorKind::ConnectionLost));
    });
    let result = h.core.save_scan(&h.pdf, &dest, "contract", no_progress()).await;
    assert_eq!(result.unwrap_err().kind, ErrorKind::ConnectionLost);
    assert_eq!(mem.read_file(part).as_deref(), Some(&b"other upload"[..]));
}

#[tokio::test]
async fn a_part_claimed_by_another_writer_is_never_overwritten_or_removed() {
    let h = home().await;
    let mem = server(&h, &[cap::WRITE]);
    let other = Arc::clone(&mem);
    mem.call_on_next_of_any_path("upload_from", move |part| other.add_file(part, b"theirs", 1));
    let err = h
        .core
        .save_scan(&h.pdf, &uri("lautta://nas/scans"), "contract", no_progress())
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::AlreadyExists);
    let paths = mem.paths();
    assert_eq!(paths.len(), 2);
    assert_eq!(mem.read_file(&paths[1]).unwrap(), b"theirs");
}

#[tokio::test]
async fn a_scan_with_a_full_length_pdf_name_fits_on_disk() {
    let h = home().await;
    let stem = "x".repeat(251);
    let dest = uri("lautta://user-documents/Letters");
    h.core
        .save_scan(&h.pdf, &dest, &stem, no_progress())
        .await
        .unwrap();
    let folder = h.root.join("Documents/Letters");
    assert_eq!(names(&folder), [format!("{stem}.pdf")]);
    assert_eq!(std::fs::read(folder.join(format!("{stem}.pdf"))).unwrap(), PDF);
}

#[tokio::test]
async fn a_scan_is_written_once_and_numbered_past_a_name_taken_meanwhile() {
    let h = home().await;
    let mem = server(&h, &[cap::WRITE]);
    let other = Arc::clone(&mem);
    mem.call_on_next_of_any_path("rename", move |_| {
        other.add_file("scans/contract.pdf", b"theirs", 1);
        other.add_file("scans/contract 2.pdf", b"theirs too", 1);
    });
    let saved = h
        .core
        .save_scan(&h.pdf, &uri("lautta://nas/scans"), "contract", no_progress())
        .await
        .unwrap();
    assert_eq!(saved, uri("lautta://nas/scans/contract%203.pdf"));
    assert_eq!(
        mem.read_file("scans/contract.pdf").as_deref(),
        Some(&b"theirs"[..])
    );
    assert_eq!(mem.read_file("scans/contract 3.pdf").as_deref(), Some(PDF));
    assert_eq!(mem.paths().len(), 4, "no part stays: {:?}", mem.paths());
    let count = |op: &str| mem.calls().iter().filter(|c| c.starts_with(op)).count();
    assert_eq!((count("make_file "), count("upload_from ")), (0, 1));
}

#[tokio::test]
async fn a_shared_text_becomes_a_file_of_its_name() {
    let h = home().await;
    let dest = uri("lautta://user-documents/Letters");
    let save = |text: &str| {
        let (core, dest, text) = (Arc::clone(&h.core), dest.clone(), text.to_owned());
        async move { core.save_shared_text(text, &dest, "milk/eggs.txt").await }
    };
    let saved = save("Käse, 5 €\n").await.unwrap();
    assert_eq!(saved, uri("lautta://user-documents/Letters/milk-eggs.txt"));
    let folder = h.root.join("Documents/Letters");
    assert_eq!(
        std::fs::read_to_string(folder.join("milk-eggs.txt")).unwrap(),
        "Käse, 5 €\n"
    );
    let recent = h
        .core
        .recents
        .list(&lautta_core::org::RecentsFilter::default())
        .unwrap();
    assert_eq!(recent.iter().map(|r| r.uri.clone()).collect::<Vec<_>>(), [saved]);
    save("another").await.unwrap();
    assert_eq!(
        names(&folder).len(),
        2,
        "a second note of that name replaces nothing"
    );
    let cache = AppPaths::new(&h.root).cache_dir();
    assert!(
        names(&cache).iter().all(|n| !n.contains("shared")),
        "{:?}",
        names(&cache)
    );
}

#[tokio::test]
async fn a_shared_text_reaches_a_server() {
    let h = home().await;
    let mem = server(&h, &[cap::WRITE]);
    let text = "note".to_owned();
    let dest = uri("lautta://nas/scans");
    h.core.save_shared_text(text, &dest, "note.txt").await.unwrap();
    assert_eq!(mem.read_file("scans/note.txt").as_deref(), Some(&b"note"[..]));
}
