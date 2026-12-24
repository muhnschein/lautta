// SPDX-License-Identifier: LGPL-2.1-or-later

use super::*;
use crate::db::Db;
use crate::locations::{Location, LocationKind};
use crate::paths::AppPaths;
use crate::provider::memory::MemoryProvider;
use crate::provider::no_progress;
use crate::room::Room;
use crate::transfer::TransferState;
use crate::wait::eventually_blocking;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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

    fn room(self: &Arc<Disk>) -> Room {
        let disk = self.clone();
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
        std::fs::write(self.documents.path().join(name), vec![7; FILM as usize]).unwrap();
        uri(&format!("lautta://user-documents/{name}"))
    }

    fn until_the_other_asks(&self) -> crate::provider::ProgressSink {
        let (disk, held) = (self.disk.clone(), AtomicBool::new(false));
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
    };
    let folder = uri("lautta://user-documents/folder");
    let failed = trasher.trash(&folder, &how).await;
    assert_eq!(failed.unwrap_err().kind, ErrorKind::Unsupported);
    assert_eq!(trasher.trash.fit(800 * KIB - KEEP).unwrap(), Fit::Now);
    assert_eq!(trasher.trash.fit(800 * KIB - KEEP + 1).unwrap(), Fit::Never);
}

#[tokio::test]
async fn a_delete_beside_other_copies_waits_in_activity_or_offers_to_delete_for_good() {
    let p = phone(FILM + 800 * KIB);
    let core = Core::open_in(p.paths.clone(), p.locations.clone(), None, p.disk.room())
        .await
        .unwrap();
    let nas = MemoryProvider::default();
    let server = LocationKind::Server {
        provider: "sftp".into(),
    };
    let place = Location::remote("nv-nas", server, "NAS", None);
    core.locations.register(place, Arc::new(nas.clone()));
    let downloads = uri("lautta://user-downloads/");
    let ended = |id| {
        let engine = core.engine.clone();
        async move {
            engine
                .wait_for(id, |s| s.state.is_finished())
                .await
                .unwrap()
                .state
        }
    };
    let film = [p.film("a")];
    let deleted = || async { core.delete(&film).await.unwrap() };

    nas.add_file("b", &vec![7; FILM as usize], 1);
    let held = nas.hold_next("download_into", "b");
    let source = vec![uri("lautta://nv-nas/b")];
    let started = core.copy_or_move(OperationKind::Copy, source, downloads);
    let crate::app::Started::Transfer(download) = started.await.unwrap() else {
        panic!("a small copy starts at once");
    };
    held.reached.await.unwrap();
    let refused = deleted().await;
    assert_eq!((&refused.too_big[..], refused.transfer), (&film[..], None));
    core.engine.cancel(download).unwrap();
    assert_eq!(ended(download).await, TransferState::Canceled);

    let another = core.trash.claim(FILM).await.unwrap();
    let waiting = deleted().await.transfer.expect("it waits in Activity");
    core.engine.cancel(waiting).unwrap();
    assert_eq!(ended(waiting).await, TransferState::Canceled);
    assert_eq!(bytes_in(p.documents.path()), FILM);
    let waiting = deleted().await.transfer.expect("it waits in Activity");
    drop(another);
    assert_eq!(ended(waiting).await, TransferState::Completed);
    assert_eq!(bytes_in(p.documents.path()), 0);

    let id = core.trash.list().unwrap()[0].id;
    let another = core.trash.claim(FILM).await.unwrap();
    let waiting = core.restore(id).await.unwrap().transfer;
    drop(another);
    let waiting = waiting.expect("it waits in Activity");
    assert_eq!(ended(waiting).await, TransferState::Completed);
    assert_eq!(bytes_in(p.documents.path()), FILM);
    assert!(p.lowest() >= KEEP, "{} stayed free", p.lowest());

    assert_eq!(deleted().await.gone, film);
    let id = core.trash.list().unwrap()[0].id;
    std::fs::write(p.paths.home.join("Downloads/c"), vec![7; FILM as usize]).unwrap();
    assert_eq!(core.restore(id).await.unwrap_err().kind, ErrorKind::NoSpace);
}
