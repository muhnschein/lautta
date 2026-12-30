// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::error::{Error, ErrorKind, Result};
use crate::locations::{ConnectionState, Location, LocationKind, LocationStatus};
use crate::transfer::ArchiveOpener;
use crate::uri::{LocationId, Uri};
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{sleep, Instant};

pub const TRIES_IN_A_ROW: u32 = 5;
pub const ROW_ENDS_AFTER: Duration = Duration::from_mins(1);

type Returns = HashMap<LocationId, u64>;
type OutOfReach = Vec<(Uri, ErrorKind)>;

#[derive(Default)]
pub struct Reach {
    returns: watch::Sender<Returns>,
    out_of_reach: watch::Sender<OutOfReach>,
}

crate::opaque_debug!(Reach);

struct Shown<'a> {
    reach: &'a Reach,
    uri: &'a Uri,
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        self.reach.out_of_reach.send_modify(|list| {
            if let Some(at) = list.iter().position(|(uri, _)| uri == self.uri) {
                list.remove(at);
            }
        });
    }
}

impl Reach {
    fn show<'a>(&'a self, uri: &'a Uri, kind: ErrorKind) -> Shown<'a> {
        self.out_of_reach
            .send_modify(|list| list.push((uri.clone(), kind)));
        Shown { reach: self, uri }
    }
}

#[derive(Default)]
pub(crate) struct ServerStates(HashMap<LocationId, (bool, bool)>);

impl ServerStates {
    pub(crate) fn returned<'a>(&mut self, now: impl Iterator<Item = &'a Location>) -> Vec<LocationId> {
        let mut back = Vec::new();
        let mut states = HashMap::new();
        for location in now {
            let ready = location.status == LocationStatus::Ready;
            let connected = location.connection == ConnectionState::Connected;
            let (was_ready, was_connected) = self.0.get(&location.id).copied().unwrap_or_default();
            if (ready && !was_ready) || (connected && !was_connected) {
                back.push(location.id.clone());
            }
            states.insert(location.id.clone(), (ready, connected));
        }
        self.0 = states;
        back
    }
}

impl Core {
    pub fn server_returned(&self, location: &str) {
        self.reach.returns.send_modify(|returns| {
            let count = returns.entry(location.to_owned()).or_default();
            *count = count.saturating_add(1);
        });
    }

    pub(crate) fn network_returned(&self) {
        for location in self.locations.locations() {
            if matches!(location.kind, LocationKind::Server { .. }) {
                self.server_returned(&location.id);
            }
        }
    }

    pub fn out_of_reach(&self, uri: &Uri) -> Option<ErrorKind> {
        let list = self.reach.out_of_reach.borrow();
        list.iter().find(|(u, _)| u == uri).map(|(_, kind)| *kind)
    }

    pub fn watch_out_of_reach(&self) -> watch::Receiver<Vec<(Uri, ErrorKind)>> {
        self.reach.out_of_reach.subscribe()
    }

    fn unreached(&self, uri: &Uri, error: &Error) -> Option<ErrorKind> {
        if error.kind.is_connectivity() {
            return Some(error.kind);
        }
        self.provider(&uri.location)
            .is_err()
            .then_some(ErrorKind::LocationGone)
    }

    pub async fn once_reached<T, F>(&self, uri: &Uri, shown: bool, attempt: impl Fn() -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let archive = self.open_archives.source(&uri.location);
        let server = archive.as_ref().and_then(|a| a.files().last()).unwrap_or(uri);
        let mut returns = self.reach.returns.subscribe();
        let mut tries = 1;
        loop {
            let seen = returns.borrow().get(&server.location).copied();
            let kind = match attempt().await {
                Err(e) => match self.unreached(uri, &e) {
                    Some(kind) => kind,
                    None => return Err(e),
                },
                done => return done,
            };
            let _shown = shown.then(|| self.reach.show(uri, kind));
            let failed = Instant::now();
            if tries == TRIES_IN_A_ROW {
                sleep(ROW_ENDS_AFTER).await;
            }
            returns
                .wait_for(|now| now.get(&server.location).copied() != seen)
                .await
                .ok();
            tries = if failed.elapsed() < ROW_ENDS_AFTER {
                tries.saturating_add(1)
            } else {
                1
            };
        }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::locations::LocationRegistry;
    use crate::paths::AppPaths;
    use crate::provider::memory::MemoryProvider;
    use crate::wait::eventually;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    fn server(id: &str) -> Location {
        let kind = LocationKind::Server {
            provider: "sftp".into(),
        };
        Location::remote(id, kind, "NAS", None)
    }

    async fn core() -> (tempfile::TempDir, Arc<Core>) {
        let home = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(home.path());
        let registry = LocationRegistry::with_media_root(paths.clone(), home.path().join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        for id in ["nv-a", "nv-b"] {
            core.locations
                .register(server(id), Arc::new(MemoryProvider::default()));
        }
        (home, core)
    }

    fn photo() -> Uri {
        Uri::parse("lautta://nv-a/a.jpg").unwrap()
    }

    struct Asked {
        tries: Arc<AtomicU32>,
        task: tokio::task::JoinHandle<Result<u32>>,
    }

    impl Asked {
        fn of(core: &Arc<Core>, uri: Uri, works_from: u32, kind: ErrorKind) -> Self {
            let tries = Arc::new(AtomicU32::new(0));
            let (core, count) = (Arc::clone(core), Arc::clone(&tries));
            let task = tokio::spawn(async move {
                core.once_reached(&uri, true, || async {
                    let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < works_from {
                        Err(Error::kind(kind))
                    } else {
                        Ok(n)
                    }
                })
                .await
            });
            Self { tries, task }
        }

        fn tries(&self) -> u32 {
            self.tries.load(Ordering::SeqCst)
        }

        async fn waits_after(&self, core: &Core, tries: u32) {
            eventually("the next try failed", || {
                self.tries() == tries && core.out_of_reach(&photo()).is_some()
            })
            .await;
        }
    }

    #[tokio::test]
    async fn what_failed_is_asked_again_once_its_server_is_back() {
        let (_home, core) = core().await;
        let asked = Asked::of(&core, photo(), 2, ErrorKind::TimedOut);
        asked.waits_after(&core, 1).await;
        assert_eq!(core.out_of_reach(&photo()), Some(ErrorKind::TimedOut));
        core.server_returned("nv-a");
        assert_eq!(asked.task.await.unwrap().unwrap(), 2);
        assert_eq!(core.out_of_reach(&photo()), None);
    }

    #[tokio::test(start_paused = true)]
    async fn another_server_s_return_asks_nothing_again() {
        let (_home, core) = core().await;
        let asked = Asked::of(&core, photo(), 2, ErrorKind::TimedOut);
        asked.waits_after(&core, 1).await;
        core.server_returned("nv-b");
        sleep(ROW_ENDS_AFTER).await;
        assert_eq!(asked.tries(), 1);
        assert!(!asked.task.is_finished());
    }

    #[tokio::test]
    async fn a_server_back_before_the_failure_is_told_counts_too() {
        let (_home, core) = core().await;
        let tries = AtomicU32::new(0);
        let made = core
            .once_reached(&photo(), false, || async {
                if tries.fetch_add(1, Ordering::SeqCst) > 0 {
                    return Ok(());
                }
                core.server_returned("nv-a");
                Err(Error::kind(ErrorKind::NetworkUnreachable))
            })
            .await;
        made.unwrap();
    }

    #[tokio::test]
    async fn a_failure_of_the_file_itself_is_told_at_once() {
        let (_home, core) = core().await;
        let asked = Asked::of(&core, photo(), 2, ErrorKind::PermissionDenied);
        let told = asked.task.await.unwrap().unwrap_err();
        assert_eq!(told.kind, ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn a_file_of_a_server_not_known_yet_waits_for_it() {
        let (_home, core) = core().await;
        let late = Uri::parse("lautta://nv-late/a.jpg").unwrap();
        let asked = Asked::of(&core, late.clone(), 2, ErrorKind::NotFound);
        eventually("waits", || core.out_of_reach(&late).is_some()).await;
        assert_eq!(core.out_of_reach(&late), Some(ErrorKind::LocationGone));
        core.locations
            .register(server("nv-late"), Arc::new(MemoryProvider::default()));
        core.server_returned("nv-late");
        assert_eq!(asked.task.await.unwrap().unwrap(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn what_fails_at_every_return_is_not_asked_more_until_a_minute_is_over() {
        let (_home, core) = core().await;
        let asked = Asked::of(&core, photo(), u32::MAX, ErrorKind::ConnectionLost);
        for n in 1..TRIES_IN_A_ROW {
            asked.waits_after(&core, n).await;
            core.server_returned("nv-a");
        }
        asked.waits_after(&core, TRIES_IN_A_ROW).await;
        core.server_returned("nv-a");
        sleep(ROW_ENDS_AFTER / 2).await;
        assert_eq!(asked.tries(), TRIES_IN_A_ROW);
        assert_eq!(
            core.out_of_reach(&photo()),
            Some(ErrorKind::ConnectionLost),
            "and still says why"
        );
        asked.task.abort();
        eventually("no longer wanted", || core.out_of_reach(&photo()).is_none()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_photo_that_failed_often_shows_once_the_server_is_back_for_good() {
        for back_after in [ROW_ENDS_AFTER / 2, 10 * ROW_ENDS_AFTER] {
            let (_home, core) = core().await;
            let works = TRIES_IN_A_ROW + 1;
            let asked = Asked::of(&core, photo(), works, ErrorKind::ConnectionLost);
            for n in 1..TRIES_IN_A_ROW {
                asked.waits_after(&core, n).await;
                core.server_returned("nv-a");
            }
            asked.waits_after(&core, TRIES_IN_A_ROW).await;
            sleep(back_after).await;
            assert_eq!(asked.tries(), TRIES_IN_A_ROW, "not asked while it is away");
            core.server_returned("nv-a");
            assert_eq!(asked.task.await.unwrap().unwrap(), works);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_waited_long_is_asked_again_however_often_the_server_went() {
        let (_home, core) = core().await;
        let works = 3 * TRIES_IN_A_ROW;
        let asked = Asked::of(&core, photo(), works, ErrorKind::ConnectionLost);
        for n in 1..works {
            asked.waits_after(&core, n).await;
            sleep(ROW_ENDS_AFTER).await;
            core.server_returned("nv-a");
        }
        assert_eq!(asked.task.await.unwrap().unwrap(), works);
    }

    #[tokio::test]
    async fn one_of_two_that_wait_for_the_same_photo_leaves_the_other_waiting() {
        let (_home, core) = core().await;
        let asked = Asked::of(&core, photo(), u32::MAX, ErrorKind::TimedOut);
        asked.waits_after(&core, 1).await;
        drop(core.reach.show(&photo(), ErrorKind::TimedOut));
        assert_eq!(core.out_of_reach(&photo()), Some(ErrorKind::TimedOut));
        let other = Uri::parse("lautta://nv-a/b.jpg").unwrap();
        assert_eq!(core.out_of_reach(&other), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_network_asks_all_servers_again_and_no_folder_of_the_phone() {
        let (home, core) = core().await;
        std::fs::create_dir(home.path().join("Documents")).unwrap();
        core.locations.refresh();
        core.network_returned();
        let mut asked: Vec<LocationId> = core.reach.returns.borrow().keys().cloned().collect();
        asked.sort();
        assert_eq!(asked, ["nv-a", "nv-b"]);
    }

    #[test]
    fn a_server_returns_when_it_turns_ready_or_connected() {
        let mut nas = server("nv-a");
        let mut states = ServerStates::default();
        let mut returned = |nas: &Location| !states.returned(std::iter::once(nas)).is_empty();
        nas.status = LocationStatus::Offline;
        assert!(!returned(&nas), "still away");
        nas.status = LocationStatus::Ready;
        assert!(returned(&nas), "ready");
        assert!(!returned(&nas), "no news");
        nas.connection = ConnectionState::Connected;
        assert!(returned(&nas), "connected");
        assert!(!returned(&nas), "no news");
        nas.connection = ConnectionState::Disconnected;
        assert!(!returned(&nas), "lost");
        nas.connection = ConnectionState::Connected;
        assert!(returned(&nas), "connected again");
        assert!(states.returned(std::iter::empty()).is_empty());
    }
}
