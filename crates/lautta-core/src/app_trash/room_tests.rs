// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::{Deleted, LocalTrasher};
use crate::app::Core;
use crate::compress::ArchiveKind;
use crate::db::Db;
use crate::error::ErrorKind;
use crate::locations::{Location, LocationKind, LocationRegistry};
use crate::num::Num as _;
use crate::ops::OperationKind;
use crate::paths::AppPaths;
use crate::provider::local::copy::Stop;
use crate::provider::memory::MemoryProvider;
use crate::provider::{no_progress, Provider};
use crate::room::Room;
use crate::transfer::exec::temp_name_for;
use crate::transfer::{TransferId, TransferState, TrashWatch, Trasher};
use crate::trash::{weigh, Trash};
use crate::uri::Uri;
use crate::vpath::VPath;
use crate::wait::{eventually, eventually_blocking};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const KIB: u64 = 1 << 10;
const FILM: u64 = 350 * KIB;
const KEEP: u64 = 256 * KIB;

fn uri(s: &str) -> Uri {
    Uri::parse(s).unwrap()
}

fn bytes_in(folder: &Path) -> u64 {
    weigh(folder, &Stop::default()).unwrap().bytes
}

struct Disk {
    folders: Vec<PathBuf>,
    capacity: u64,
    asked: AtomicU64,
    lowest: AtomicU64,
}

impl Disk {
    fn free(&self) -> u64 {
        let used: u64 = self.folders.iter().map(|f| bytes_in(f)).sum();
        let free = self.capacity.saturating_sub(used);
        self.lowest.fetch_min(free, Ordering::SeqCst);
        free
    }

    fn room(self: &Arc<Self>) -> Room {
        let disk = Arc::clone(self);
        Room::new(
            KEEP,
            Arc::new(move |_| {
                let free = disk.free();
                disk.asked.fetch_add(1, Ordering::SeqCst);
                Ok(crate::sys::VfsInfo {
                    free,
                    total: 1 << 40,
                    used: 0,
                    read_only: false,
                    name_max: 255,
                })
            }),
        )
    }
}

struct Phone {
    _home: tempfile::TempDir,
    documents: tempfile::TempDir,
    paths: AppPaths,
    locations: LocationRegistry,
    disk: Arc<Disk>,
}

fn phone(capacity: u64) -> Phone {
    let home = tempfile::tempdir().unwrap();
    let documents = tempfile::tempdir_in("/dev/shm").unwrap();
    std::os::unix::fs::symlink(documents.path(), home.path().join("Documents")).unwrap();
    std::fs::create_dir(home.path().join("Downloads")).unwrap();
    let paths = AppPaths::new(home.path());
    let folders = vec![
        documents.path().to_owned(),
        home.path().join("Downloads"),
        paths.trash_dir(),
    ];
    Phone {
        locations: LocationRegistry::with_media_root(paths.clone(), home.path().join("media")),
        disk: Arc::new(Disk {
            folders,
            capacity,
            asked: AtomicU64::new(0),
            lowest: AtomicU64::new(u64::MAX),
        }),
        paths,
        documents,
        _home: home,
    }
}

impl Phone {
    fn trasher(&self) -> LocalTrasher {
        let trash = Trash::new(self.paths.trash_dir(), Db::open_in_memory().unwrap());
        LocalTrasher {
            locations: self.locations.clone(),
            trash: trash.sharing(self.disk.room()),
        }
    }

    fn film(&self, name: &str) -> Uri {
        std::fs::write(self.documents.path().join(name), vec![7; FILM.to_usize()]).unwrap();
        uri(&format!("lautta://user-documents/{name}"))
    }

    fn until_the_other_asks(&self) -> crate::provider::ProgressSink {
        let (disk, held) = (Arc::clone(&self.disk), AtomicBool::new(false));
        let all_asked = disk.asked.load(Ordering::SeqCst) + 3;
        Arc::new(move |_, _| {
            disk.free();
            if !held.swap(true, Ordering::SeqCst) {
                eventually_blocking("the other one to ask for room", || {
                    disk.asked.load(Ordering::SeqCst) >= all_asked
                });
            }
        })
    }

    fn lowest(&self) -> u64 {
        self.disk.lowest.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn items_that_fit_only_one_by_one_go_to_the_trash_and_back_one_after_the_other() {
    let p = phone(2 * FILM + 800 * KIB);
    let trasher = p.trasher();
    let films = [p.film("a"), p.film("b")];
    let how = |progress| TrashWatch {
        progress,
        commit: &|_| true,
        waiting: &|_| (),
    };
    let slow = how(p.until_the_other_asks());
    let (a, b) = tokio::join!(trasher.trash(&films[0], &slow), trasher.trash(&films[1], &slow));
    assert_eq!((a.unwrap(), b.unwrap()), (true, true));
    assert_eq!(bytes_in(p.documents.path()), 0);
    assert!(p.lowest() >= KEEP, "{} stayed free", p.lowest());

    let items = trasher.trash.list().unwrap();
    let slow = how(p.until_the_other_asks());
    let (a, b) = tokio::join!(
        trasher.restore(items[0].id, &slow),
        trasher.restore(items[1].id, &slow)
    );
    a.and(b).unwrap();
    assert_eq!(bytes_in(p.documents.path()), 2 * FILM);
    assert!(p.lowest() >= KEEP, "{} stayed free", p.lowest());
}

#[tokio::test]
async fn an_item_that_fails_on_its_way_gives_its_room_back() {
    let p = phone(FILM + 800 * KIB);
    let trasher = p.trasher();
    let folder = p.documents.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    p.film("folder/film");
    let pipe = rustix::fs::FileType::Fifo;
    let mode = rustix::fs::Mode::from_raw_mode(0o600);
    rustix::fs::mknodat(rustix::fs::CWD, folder.join("pipe"), pipe, mode, 0).unwrap();
    let how = TrashWatch {
        progress: no_progress(),
        commit: &|_| true,
        waiting: &|_| (),
    };
    let folder = uri("lautta://user-documents/folder");
    let failed = trasher.trash(&folder, &how).await;
    assert_eq!(failed.unwrap_err().kind, ErrorKind::Unsupported);
    let space = trasher.trash.space().unwrap();
    let all = space.try_claim(800 * KIB - KEEP).await.unwrap();
    assert!(all.is_some());
    drop(all);
    assert!(!space.may_fit(800 * KIB - KEEP + 1).unwrap());
}

struct Running {
    phone: Phone,
    core: Arc<Core>,
    nas: MemoryProvider,
}

impl Running {
    async fn with_free(free: u64) -> Self {
        let phone = phone(FILM + free);
        let room = phone.disk.room();
        let core = Core::open_in(phone.paths.clone(), phone.locations.clone(), None, room)
            .await
            .unwrap();
        let nas = MemoryProvider::default();
        let server = LocationKind::Server {
            provider: "sftp".into(),
        };
        let place = Location::remote("nv-nas", server, "NAS", None);
        core.locations.register(place, Arc::new(nas.clone()));
        Self { phone, core, nas }
    }

    async fn copy(&self, from: &str, to: &str) -> TransferId {
        self.start(OperationKind::Copy, vec![uri(from)], to).await
    }

    async fn start(&self, kind: OperationKind, from: Vec<Uri>, to: &str) -> TransferId {
        let started = self.core.copy_or_move(kind, from, uri(to));
        match started.await.unwrap() {
            crate::app::Started::Transfer(id) => id,
            _ => panic!("a small copy starts at once"),
        }
    }

    async fn download(&self) -> (TransferId, tokio::sync::oneshot::Sender<()>) {
        self.fetch(&self.nas, "lautta://nv-nas/b").await
    }

    async fn fetch(
        &self,
        place: &MemoryProvider,
        from: &str,
    ) -> (TransferId, tokio::sync::oneshot::Sender<()>) {
        place.add_file("b", &vec![7; FILM.to_usize()], 1);
        let held = place.hold_next("download_into", "b");
        let id = self.copy(from, "lautta://user-downloads/").await;
        held.reached.await.unwrap();
        (id, held.release)
    }

    fn half_done(&self) {
        let downloads = std::fs::read_dir(self.phone.paths.home.join("Downloads")).unwrap();
        let part = downloads.last().unwrap().unwrap().path();
        std::fs::write(part, vec![7; FILM.to_usize()]).unwrap();
    }

    fn asked(&self) -> u64 {
        self.phone.disk.asked.load(Ordering::SeqCst)
    }

    async fn delete_looked_and_waits(&self, film: &Uri) -> TransferId {
        let asked = self.asked();
        let waiting = self.delete_waits(film).await;
        eventually("the film to wait for space", || self.asked() == asked + 4).await;
        waiting
    }

    async fn ended(&self, id: TransferId) -> TransferState {
        let engine = &self.core.engine;
        let ended = engine.wait_for(id, |s| s.state.is_finished());
        let guard = std::time::Duration::from_secs(10);
        let ended = tokio::time::timeout(guard, ended).await;
        ended.expect("the transfer ends").unwrap().state
    }

    async fn delete(&self, film: &Uri) -> Deleted {
        self.core.delete(std::slice::from_ref(film)).await.unwrap()
    }

    async fn delete_waits(&self, film: &Uri) -> TransferId {
        let deleted = self.delete(film).await;
        assert!(deleted.too_big.is_empty(), "never offered to go for good");
        deleted.transfer.expect("it waits in Activity")
    }

    fn documents(&self) -> u64 {
        bytes_in(self.phone.documents.path())
    }
}

#[tokio::test]
async fn a_film_that_fits_beside_a_download_goes_at_once_even_into_the_reserve() {
    let r = Running::with_free(800 * KIB).await;
    let film = r.phone.film("a");
    let (download, release) = r.download().await;
    assert_eq!(r.delete(&film).await.gone, [film]);
    let id = r.core.trash.list().unwrap()[0].id;
    assert_eq!(r.core.restore(id).await.unwrap().transfer, None);
    assert_eq!(r.documents(), FILM);
    release.send(()).unwrap();
    assert_eq!(r.ended(download).await, TransferState::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_that_ends_before_the_original_goes_leaves_a_quarter_of_the_reserve() {
    let least = 2 * FILM + KEEP / 4;
    for (free, at_once) in [(least, true), (least - 1, false)] {
        let r = Running::with_free(free).await;
        let film = r.phone.film("a");
        let (download, release) = r.download().await;
        let trasher = LocalTrasher {
            locations: r.core.locations.clone(),
            trash: r.core.trash.clone(),
        };
        let (reached, copied) = tokio::sync::oneshot::channel();
        let (go, held) = std::sync::mpsc::channel::<()>();
        let (reached, held) = (Mutex::new(Some(reached)), Mutex::new(held));
        let waited = Arc::new(AtomicBool::new(false));
        let (waits, commits) = (Arc::clone(&waited), AtomicU64::new(0));
        let trashing = tokio::spawn(async move {
            let how = TrashWatch {
                progress: no_progress(),
                commit: &|_| {
                    if commits.fetch_add(1, Ordering::SeqCst) == 2 {
                        reached.lock().unwrap().take().unwrap().send(()).unwrap();
                        held.lock().unwrap().recv().unwrap();
                    }
                    true
                },
                waiting: &|on| waits.store(on, Ordering::SeqCst),
            };
            trasher.trash(&film, &how).await
        });
        if at_once {
            let guard = std::time::Duration::from_secs(10);
            tokio::time::timeout(guard, copied).await.unwrap().unwrap();
            assert!(!waited.load(Ordering::SeqCst));
            release.send(()).unwrap();
            assert_eq!(r.ended(download).await, TransferState::Completed);
            assert_eq!(r.phone.disk.free(), KEEP / 4);
            go.send(()).unwrap();
            assert!(trashing.await.unwrap().unwrap());
            assert_eq!(r.documents(), 0);
        } else {
            eventually("the film to wait", || waited.load(Ordering::SeqCst)).await;
            release.send(()).unwrap();
            assert_eq!(r.ended(download).await, TransferState::Completed);
            let failed = trashing.await.unwrap().unwrap_err();
            assert_eq!(failed.kind, ErrorKind::NoSpace);
            assert_eq!(r.documents(), FILM);
        }
    }
}

#[tokio::test]
async fn a_film_that_waits_for_a_download_holds_up_no_other_copy_and_can_be_canceled() {
    let r = Running::with_free(650 * KIB).await;
    let film = r.phone.film("a");
    std::fs::write(r.phone.documents.path().join("note"), b"").unwrap();
    std::fs::create_dir(r.phone.documents.path().join("old")).unwrap();
    r.core.engine.set_limits(1, 1);
    let (download, _release) = r.download().await;
    let waiting = r.delete_waits(&film).await;
    let note = r
        .copy("lautta://user-documents/note", "lautta://user-documents/old")
        .await;
    assert_eq!(r.ended(note).await, TransferState::Completed);
    r.core.engine.cancel(waiting).unwrap();
    assert_eq!(r.ended(waiting).await, TransferState::Canceled);
    assert_eq!(r.documents(), FILM);

    let waiting = r.delete_waits(&film).await;
    r.half_done();
    r.core.engine.cancel(download).unwrap();
    assert_eq!(r.ended(waiting).await, TransferState::Completed);
    assert_eq!(r.documents(), 0);
}

#[tokio::test]
async fn a_film_that_waits_goes_on_once_the_user_makes_space() {
    for from_the_trash in [true, false] {
        let r = Running::with_free(FILM + 650 * KIB).await;
        let (film, old) = (r.phone.film("a"), r.phone.film("old"));
        if from_the_trash {
            assert_eq!(r.delete(&old).await.gone, std::slice::from_ref(&old));
        }
        let (_download, _release) = r.download().await;
        let waiting = r.delete_looked_and_waits(&film).await;
        if from_the_trash {
            let id = r.core.trash.list().unwrap()[0].id;
            r.core.trash.delete(id).unwrap();
        } else {
            r.core.delete_for_good(&[old]).await.unwrap();
        }
        assert_eq!(r.ended(waiting).await, TransferState::Completed);
        assert_eq!(r.documents(), 0);
    }
}

#[tokio::test]
async fn a_film_a_download_left_no_space_for_stays_and_can_be_tried_again() {
    let r = Running::with_free(650 * KIB).await;
    let film = r.phone.film("a");
    let (download, release) = r.download().await;
    let waiting = r.delete_waits(&film).await;
    release.send(()).unwrap();
    assert_eq!(r.ended(download).await, TransferState::Completed);
    assert_eq!(r.ended(waiting).await, TransferState::Failed);
    let item = r.core.engine.items(waiting).unwrap().remove(0);
    assert!(item.error.unwrap().starts_with(ErrorKind::NoSpace.name()));
    assert_eq!(r.documents(), FILM);
    assert_eq!(r.delete(&film).await.too_big, [film]);

    std::fs::remove_file(r.phone.paths.home.join("Downloads/b")).unwrap();
    r.core.engine.retry_failed(waiting).unwrap();
    assert_eq!(r.ended(waiting).await, TransferState::Completed);
    assert_eq!(r.documents(), 0);
}

#[tokio::test]
async fn a_restore_beside_a_download_waits_and_one_without_space_says_so() {
    let r = Running::with_free(650 * KIB).await;
    let film = r.phone.film("a");
    assert_eq!(r.delete(&film).await.gone, [film]);
    let id = r.core.trash.list().unwrap()[0].id;
    let (download, _release) = r.download().await;
    let waiting = r.core.restore(id).await.unwrap().transfer;
    r.core.engine.cancel(download).unwrap();
    let waiting = waiting.expect("it waits in Activity");
    assert_eq!(r.ended(waiting).await, TransferState::Completed);
    assert_eq!(r.documents(), FILM);

    let film = uri("lautta://user-documents/a");
    assert_eq!(r.delete(&film).await.gone, [film]);
    let id = r.core.trash.list().unwrap()[0].id;
    std::fs::write(r.phone.paths.home.join("Downloads/c"), vec![7; FILM.to_usize()]).unwrap();
    assert_eq!(r.core.restore(id).await.unwrap_err().kind, ErrorKind::NoSpace);
}

#[tokio::test]
async fn a_film_goes_on_once_a_download_that_failed_is_cleared_away() {
    let r = Running::with_free(650 * KIB).await;
    let film = r.phone.film("a");
    let (download, release) = r.download().await;
    let waiting = r.delete_looked_and_waits(&film).await;
    r.half_done();
    r.nas.remove_file(&VPath::parse(b"b").unwrap()).await.unwrap();
    release.send(()).unwrap();
    assert_eq!(r.ended(download).await, TransferState::Failed);
    assert_eq!(r.ended(waiting).await, TransferState::Completed);
    assert_eq!(r.documents(), 0);
}

#[tokio::test]
async fn a_film_that_needs_the_reserve_waits_until_unpacking_has_ended() {
    let r = Running::with_free(800 * KIB).await;
    let film = r.phone.film("a");
    let archive = MemoryProvider::default();
    let place = Location::remote("arc-1", LocationKind::Archive, "b.zip", None);
    r.core.locations.register(place, Arc::new(archive.clone()));
    let (unpacking, _release) = r.fetch(&archive, "lautta://arc-1/b").await;
    let waiting = r.delete_looked_and_waits(&film).await;
    assert_eq!(r.documents(), FILM);
    r.core.engine.cancel(unpacking).unwrap();
    assert_eq!(r.ended(waiting).await, TransferState::Completed);
}

#[tokio::test]
async fn films_that_leave_the_phone_one_by_one_make_space_for_one_that_waits() {
    let r = Running::with_free(2 * FILM + 10 * KIB).await;
    r.core.engine.set_limits(1, 1);
    let films = vec![r.phone.film("a"), r.phone.film("b"), r.phone.film("c")];
    let part = temp_name_for(b"a", 1, 0);
    let held = r
        .nas
        .hold_next("upload_from", std::str::from_utf8(&part).unwrap());
    let moving = r.start(OperationKind::Move, films, "lautta://nv-nas/").await;
    held.reached.await.unwrap();
    let space = r.core.trash.space().unwrap();
    let asked = r.asked();
    let waiting = tokio::spawn(async move { space.claim(FILM).await });
    eventually("it to wait for space", || r.asked() == asked + 1).await;
    held.release.send(()).unwrap();
    waiting.await.unwrap().unwrap();
    assert_eq!(r.ended(moving).await, TransferState::Completed);
}

#[tokio::test]
async fn packing_does_not_start_while_a_film_uses_the_reserve() {
    let r = Running::with_free(800 * KIB).await;
    let documents = uri("lautta://user-documents/");
    let note = r.phone.documents.path().join("note");
    std::fs::write(note, b"some words").unwrap();
    let (_download, _release) = r.download().await;
    let trashing = r.core.trash.space().unwrap().claim(FILM).await.unwrap();
    let copied = r.phone.paths.home.join("Downloads/copied");
    std::fs::write(&copied, vec![7; (1000 * KIB).to_usize()]).unwrap();
    let note = [uri("lautta://user-documents/note")];
    let packing = r
        .core
        .compress(&note, &documents, "notes", ArchiveKind::Zip, None);
    let packing = packing.await.unwrap();
    tokio::time::pause();
    let ended = r.core.engine.wait_for(packing, |s| s.state.is_finished());
    let ended = tokio::time::timeout(std::time::Duration::from_secs(1), ended).await;
    assert!(ended.is_err(), "{ended:?}");
    tokio::time::resume();
    std::fs::remove_file(copied).unwrap();
    drop(trashing);
    assert_eq!(r.ended(packing).await, TransferState::Completed);
}
