// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::entry::cap;
use crate::error::{ErrorKind, Result};
use crate::fuzzy::Scratch;
use crate::index::crawl::{Crawl, CrawlOutcome};
use crate::index::sched::{lower_this_thread, Conditions, Mode};
use crate::index::store::{wide_after, IndexStore, IndexedEntry, RootInfo, RootState, QUERY_LIMIT};
use crate::locations::{Location, LocationKind};
use crate::ops::OperationKind;
use crate::provider::Provider;
use crate::search::{NameMatcher, Relevance, SearchHit};
use crate::transfer::{TransferEvent, TransferId};
use crate::uri::{LocationId, Uri};
use crate::vpath::VPath;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use tokio::sync::{broadcast, watch};

pub const SERVER_REFRESH_MS: i64 = 6 * 60 * 60 * 1000;
pub const FAILED_RETRY_MS: i64 = 15 * 60 * 1000;
const LOOKUP_CHUNK: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexTarget {
    pub location: LocationId,
    pub name: String,
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStatus {
    pub location: LocationId,
    pub name: String,
    pub local: bool,
    pub state: RootState,
    pub names: i64,
    pub checked_ms: Option<i64>,
    pub waits_for_wifi: bool,
    pub no_space: bool,
}

#[derive(Default)]
struct Refreshed {
    round: u64,
    roots: HashSet<i64>,
}

struct Worker {
    stop: Arc<AtomicBool>,
    mode: Mode,
}

#[derive(Clone, Copy)]
struct Failure {
    kind: ErrorKind,
    at_ms: Option<i64>,
}

pub struct NameIndex {
    pub store: IndexStore,
    conditions: Mutex<Conditions>,
    worker: Mutex<Option<Worker>>,
    servers: Mutex<Option<Arc<AtomicBool>>>,
    refreshed: Mutex<Refreshed>,
    failures: Mutex<HashMap<LocationId, Failure>>,
    fat_seen: Mutex<HashMap<LocationId, Weak<dyn Provider>>>,
    changed: watch::Sender<u64>,
    marks: watch::Sender<u64>,
}

crate::opaque_debug!(NameIndex);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn now_ms() -> i64 {
    crate::org::now_ms()
}

impl NameIndex {
    #[must_use]
    pub fn new(store: IndexStore) -> Self {
        Self {
            store,
            conditions: Mutex::default(),
            worker: Mutex::default(),
            servers: Mutex::default(),
            refreshed: Mutex::default(),
            failures: Mutex::default(),
            fat_seen: Mutex::default(),
            changed: watch::channel(0).0,
            marks: watch::channel(0).0,
        }
    }

    fn record(&self, location: &str, failure: Option<ErrorKind>) {
        let mut failures = lock(&self.failures);
        match failure {
            Some(kind) => failures.insert(
                location.to_owned(),
                Failure {
                    kind,
                    at_ms: Some(now_ms()),
                },
            ),
            None => failures.remove(location),
        };
    }

    fn failure(&self, location: &str) -> Option<ErrorKind> {
        lock(&self.failures).get(location).map(|f| f.kind)
    }

    #[allow(clippy::significant_drop_tightening)]
    fn retry_failed(&self, location: &str) -> Option<bool> {
        let failures = lock(&self.failures);
        let failure = failures.get(location)?;
        Some(
            failure
                .at_ms
                .is_none_or(|at| now_ms().saturating_sub(at) >= FAILED_RETRY_MS),
        )
    }

    fn retry_failed_soon(&self) {
        for failure in lock(&self.failures).values_mut() {
            failure.at_ms = None;
        }
        self.marks.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn reached(&self, location: &str) {
        if let Some(failure) = lock(&self.failures).get_mut(location) {
            failure.at_ms = None;
        }
    }

    fn read_fat_anew(&self, root: &RootInfo, provider: &Arc<dyn Provider>) -> Result<()> {
        if !provider.capabilities().has(cap::CASE_INSENSITIVE) {
            return Ok(());
        }
        let mount = Arc::downgrade(provider);
        let mut seen = lock(&self.fat_seen);
        if seen.get(&root.location).is_some_and(|m| m.ptr_eq(&mount)) {
            return Ok(());
        }
        self.store.forget_versions(root.id)?;
        seen.insert(root.location.clone(), mount);
        drop(seen);
        Ok(())
    }

    fn local_due(&self, location: &str) -> bool {
        if let Some(retry) = self.retry_failed(location) {
            return retry;
        }
        self.store
            .ready_root(location, &VPath::root())
            .is_none_or(|root| !lock(&self.refreshed).roots.contains(&root.id))
    }

    pub fn reset(&self) -> Result<()> {
        let worker = lock(&self.worker).take();
        if let Some(w) = worker {
            w.stop.store(true, Ordering::Relaxed);
        }
        let servers = lock(&self.servers).take();
        if let Some(stop) = servers {
            stop.store(true, Ordering::Relaxed);
        }
        self.store.rebuild()?;
        let mut refreshed = lock(&self.refreshed);
        refreshed.round = refreshed.round.saturating_add(1);
        refreshed.roots.clear();
        drop(refreshed);
        lock(&self.failures).clear();
        self.notify();
        Ok(())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn followers(&self) -> usize {
        self.changed.receiver_count()
    }

    fn notify(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn change_conditions(&self, change: impl FnOnce(&mut Conditions)) -> Conditions {
        let mut conditions = lock(&self.conditions);
        let before = *conditions;
        change(&mut conditions);
        let eased = (
            conditions.network,
            conditions.index_on_charger,
            conditions.index_on_mobile,
        ) != (before.network, before.index_on_charger, before.index_on_mobile);
        if eased {
            self.retry_failed_soon();
        }
        if conditions.charging_in_background() && !before.charging_in_background() {
            let mut refreshed = lock(&self.refreshed);
            refreshed.round = refreshed.round.saturating_add(1);
            refreshed.roots.clear();
        }
        drop(conditions);
        before
    }

    fn round(&self) -> u64 {
        lock(&self.refreshed).round
    }

    pub fn set_settings(&self, on_charger: bool, on_mobile: bool) {
        self.change_conditions(|c| {
            c.index_on_charger = on_charger;
            c.index_on_mobile = on_mobile;
        });
    }

    pub fn conditions(&self) -> Conditions {
        *lock(&self.conditions)
    }

    pub fn mode(&self) -> Mode {
        self.conditions().mode()
    }

    pub fn running(&self) -> Option<Mode> {
        lock(&self.worker).as_ref().map(|w| w.mode)
    }

    pub fn servers_running(&self) -> bool {
        lock(&self.servers).is_some()
    }
}

#[must_use]
pub fn indexed_by_default(location: &Location) -> bool {
    matches!(
        location.kind,
        LocationKind::UserFolder | LocationKind::Android | LocationKind::Volume
    )
}

fn hidden_path(below: &VPath, parent: &[u8], flagged: &HashSet<Vec<u8>>) -> bool {
    VPath::parse(parent).is_ok_and(|folder| {
        hidden_below(below, &folder)
            || (!flagged.is_empty()
                && folder
                    .ancestors()
                    .iter()
                    .chain([&folder])
                    .any(|f| f != below && f.starts_with(below) && flagged.contains(f.as_bytes())))
    })
}

pub(crate) fn hidden_below(root: &VPath, folder: &VPath) -> bool {
    folder
        .strip_prefix(root)
        .is_some_and(|rel| rel.components().any(|c| c.first() == Some(&b'.')))
}

#[must_use]
pub fn index_hit(
    location: &str,
    root_path: &VPath,
    found: IndexedEntry,
    include_hidden: bool,
) -> Option<SearchHit> {
    if !include_hidden && hidden_below(root_path, &found.folder) {
        return None;
    }
    let folder_uri = Uri::new(location.to_owned(), found.folder);
    let uri = folder_uri.join(&found.entry.name).ok()?;
    Some(SearchHit {
        uri,
        entry: found.entry,
        folder_uri,
    })
}

impl Core {
    pub fn index_targets(&self) -> Vec<IndexTarget> {
        self.locations
            .locations()
            .into_iter()
            .filter(|l| {
                indexed_by_default(l)
                    || (matches!(l.kind, LocationKind::Server { .. })
                        && self.location_prefs.get(&l.id).is_ok_and(|p| p.index_names))
            })
            .map(|l| IndexTarget {
                local: l.is_local(),
                location: l.id,
                name: l.name,
            })
            .collect()
    }

    pub fn index_status(&self) -> Vec<IndexStatus> {
        let Some(index) = &self.index else {
            return Vec::new();
        };
        let roots = index.store.roots().unwrap_or_default();
        let no_wifi = index.conditions().waits_for_wifi();
        self.index_targets()
            .into_iter()
            .map(|t| {
                let root = roots
                    .iter()
                    .find(|r| r.location == t.location && r.path.is_root());
                let failure = index.failure(&t.location);
                let state = match failure {
                    Some(_) => RootState::Failed,
                    None => root.map_or(RootState::Pending, |r| r.state),
                };
                IndexStatus {
                    waits_for_wifi: no_wifi && !t.local && state == RootState::Pending,
                    no_space: failure == Some(ErrorKind::NoSpace),
                    state,
                    names: root.map_or(0, |r| r.names),
                    checked_ms: root.and_then(|r| r.checked_ms),
                    location: t.location,
                    name: t.name,
                    local: t.local,
                }
            })
            .collect()
    }

    pub fn index_ready_root(&self, location: &str) -> Option<RootInfo> {
        let index = self.index.as_ref()?;
        if !self.index_targets().iter().any(|t| t.location == location) {
            return None;
        }
        index.store.ready_root(location, &VPath::root())
    }

    pub fn index_query(
        &self,
        root: &RootInfo,
        below: &VPath,
        names: &NameMatcher,
        include_hidden: bool,
        stop: &AtomicBool,
        keep: &dyn Fn(&mut SearchHit) -> bool,
    ) -> (Vec<SearchHit>, bool) {
        let Some(index) = &self.index else {
            return (Vec::new(), false);
        };
        let mut scratch = Scratch::default();
        let mut found: Vec<(Relevance, i64)> = Vec::new();
        let mut folder: (Vec<u8>, bool) = (Vec::new(), true);
        let flagged = if include_hidden {
            Arc::default()
        } else {
            index.store.hidden_folders(root.id)
        };
        index
            .store
            .names_each(
                root.id,
                below,
                names.literal(),
                wide_after(root.names),
                |id, parent, name| {
                    if stop.load(Ordering::Relaxed) {
                        return false;
                    }
                    if !include_hidden {
                        if folder.0 != parent {
                            folder = (parent.to_vec(), !hidden_path(below, parent, &flagged));
                        }
                        if !folder.1 || name.first() == Some(&b'.') {
                            return true;
                        }
                    }
                    if let Some(relevance) = names.relevance(name, &mut scratch) {
                        found.push((relevance, id));
                    }
                    true
                },
            )
            .ok();
        if found.len() > QUERY_LIMIT {
            let dates = index.store.modified_times(root.id).unwrap_or_default();
            found.sort_unstable_by_key(|(relevance, id)| (*relevance, Reverse(dates.get(id)), *id));
        } else {
            found.sort_unstable();
        }
        let mut hits = Vec::new();
        for best in found.chunks(LOOKUP_CHUNK) {
            if stop.load(Ordering::Relaxed) {
                return (Vec::new(), false);
            }
            let ids: Vec<i64> = best.iter().map(|(_, id)| *id).collect();
            let mut entries = index.store.entries(&ids).unwrap_or_default();
            for id in ids {
                let kept = entries
                    .remove(&id)
                    .and_then(|found| index_hit(&root.location, below, found, true))
                    .and_then(|mut hit| keep(&mut hit).then_some(hit));
                let Some(hit) = kept else { continue };
                if hits.len() == QUERY_LIMIT {
                    return (hits, true);
                }
                hits.push(hit);
            }
        }
        (hits, false)
    }

    pub async fn index_refresh_root(&self, root: &RootInfo, stop: &AtomicBool) -> Result<CrawlOutcome> {
        let Some(index) = &self.index else {
            return Ok(CrawlOutcome::Done);
        };
        let provider = self.provider(&root.location)?;
        if self.locations.get(&root.location).is_some_and(|l| l.is_local()) {
            index.read_fat_anew(root, &provider)?;
        }
        let round = index.round();
        let now = now_ms;
        let out = Crawl {
            store: &index.store,
            provider: provider.as_ref(),
            stop,
            now_ms: &now,
            events: None,
        }
        .run(root)
        .await;
        match &out {
            Ok(CrawlOutcome::Done) => {
                let mut refreshed = lock(&index.refreshed);
                if refreshed.round == round {
                    refreshed.roots.insert(root.id);
                }
                drop(refreshed);
                index.record(&root.location, None);
            }
            Ok(CrawlOutcome::Stopped) => {
                lock(&index.refreshed).roots.remove(&root.id);
            }
            Err(e) => index.record(&root.location, Some(e.kind)),
        }
        index.notify();
        out
    }

    pub fn index_set_conditions(self: &Arc<Self>, change: impl FnOnce(&mut Conditions)) {
        let Some(index) = &self.index else { return };
        let waited = index.change_conditions(change).waits_for_wifi();
        if index.conditions().waits_for_wifi() != waited {
            index.notify();
        }
        self.index_kick();
    }

    pub fn index_restart(self: &Arc<Self>) {
        let Some(index) = &self.index else { return };
        index.retry_failed_soon();
        let worker = lock(&index.worker).take();
        if let Some(w) = worker {
            w.stop.store(true, Ordering::Relaxed);
        }
        let servers = lock(&index.servers).take();
        if let Some(stop) = servers {
            stop.store(true, Ordering::Relaxed);
        }
        self.index_kick();
    }

    pub fn index_kick(self: &Arc<Self>) {
        let Some(index) = &self.index else { return };
        self.index_kick_servers(index);
        let mode = index.mode();
        let mut worker = lock(&index.worker);
        if let Some(w) = worker.as_ref() {
            if w.mode == mode {
                return;
            }
            w.stop.store(true, Ordering::Relaxed);
            *worker = None;
        }
        let due = || {
            self.locations
                .locations()
                .iter()
                .any(|l| l.is_local() && indexed_by_default(l) && index.local_due(&l.id))
        };
        if mode == Mode::Paused || !due() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        *worker = Some(Worker {
            stop: Arc::clone(&stop),
            mode,
        });
        drop(worker);
        let core = Arc::downgrade(self);
        match mode {
            Mode::Idle => {
                let spawned = std::thread::Builder::new()
                    .name("lautta-index".into())
                    .spawn(move || {
                        lower_this_thread();
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .on_thread_start(lower_this_thread)
                            .build();
                        if let Ok(rt) = rt {
                            rt.block_on(run_worker(core, stop));
                        }
                    });
                if let Err(e) = spawned {
                    log::warn!("index worker not started: {e}");
                }
            }
            _ => {
                self.runtime.spawn(run_worker(core, stop));
            }
        }
    }

    fn index_kick_servers(self: &Arc<Self>, index: &NameIndex) {
        let mut servers = lock(&index.servers);
        if !index.conditions().servers_allowed() {
            if let Some(stop) = servers.take() {
                stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if servers.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        *servers = Some(Arc::clone(&stop));
        drop(servers);
        self.runtime.spawn(run_servers(Arc::downgrade(self), stop));
    }

    fn index_due(index: &NameIndex, target: &IndexTarget) -> Result<Option<RootInfo>> {
        let retry = index.retry_failed(&target.location);
        if retry == Some(false) {
            return Ok(None);
        }
        let root = index.store.root(&target.location, &VPath::root())?;
        let due = retry.is_some()
            || match root.state {
                RootState::Pending | RootState::Crawling | RootState::Failed => true,
                RootState::Ready if target.local => !lock(&index.refreshed).roots.contains(&root.id),
                RootState::Ready => {
                    root.checked_ms
                        .is_none_or(|t| now_ms().saturating_sub(t) > SERVER_REFRESH_MS)
                        || index.store.tops_up(root.id).unwrap_or(true)
                }
            };
        Ok(due.then_some(root))
    }

    pub fn index_mark_changed(&self, folders: &[Uri]) {
        let Some(index) = &self.index else { return };
        let mut by_location: HashMap<&str, Vec<VPath>> = HashMap::new();
        for folder in folders {
            if self
                .locations
                .get(&folder.location)
                .is_some_and(|l| !l.is_local())
            {
                by_location
                    .entry(folder.location.as_str())
                    .or_default()
                    .push(folder.path.clone());
            }
        }
        let mut marked = false;
        for (location, paths) in by_location {
            match index.store.mark_changed(location, &paths) {
                Ok(changed) => {
                    if changed {
                        index.reached(location);
                    }
                    marked |= changed;
                }
                Err(e) => log::info!("changed folders of {location} not marked: {e}"),
            }
        }
        if marked {
            index.marks.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    fn index_mark_transfer(&self, id: TransferId) {
        let (Some(summary), Ok(items)) = (self.engine.get(id), self.engine.items(id)) else {
            return;
        };
        let sources_change = matches!(summary.kind, OperationKind::Move | OperationKind::Delete);
        let mut folders: HashSet<Uri> = HashSet::new();
        for item in &items {
            if sources_change {
                folders.extend(item.plan.src.parent());
            }
            if summary.kind != OperationKind::Delete {
                folders.extend(item.plan.dst.parent());
            }
        }
        let folders: Vec<Uri> = folders.into_iter().collect();
        self.index_mark_changed(&folders);
    }

    pub fn index_forget_unwanted(&self) {
        let Some(index) = &self.index else { return };
        let targets: HashSet<String> = self.index_targets().into_iter().map(|t| t.location).collect();
        for root in index.store.roots().unwrap_or_default() {
            let known = self.locations.get(&root.location).is_some();
            if known && !targets.contains(&root.location) {
                index.store.remove_root(root.id).ok();
            }
        }
    }
}

async fn refresh_due(core: &Weak<Core>, stop: &Arc<AtomicBool>, local: bool) {
    let Some(c) = core.upgrade() else { return };
    c.index_forget_unwanted();
    let targets = c.index_targets();
    drop(c);
    for target in targets {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if target.local != local {
            continue;
        }
        let Some(c) = core.upgrade() else { return };
        let Some(index) = &c.index else { return };
        let root = match Core::index_due(index, &target) {
            Ok(Some(root)) => root,
            Ok(None) => continue,
            Err(e) => {
                log::info!("index of {} not started: {e}", target.location);
                index.record(&target.location, Some(e.kind));
                index.notify();
                continue;
            }
        };
        if let Err(e) = c.index_refresh_root(&root, stop).await {
            log::info!("index of {} not refreshed: {e}", target.location);
        }
    }
}

async fn run_servers(core: Weak<Core>, stop: Arc<AtomicBool>) {
    let Some(mut marks) = core
        .upgrade()
        .and_then(|c| c.index.as_ref().map(|i| *i.marks.borrow()))
    else {
        return;
    };
    loop {
        refresh_due(&core, &stop, false).await;
        let Some(c) = core.upgrade() else { return };
        let Some(index) = &c.index else { return };
        let mut servers = lock(&index.servers);
        let now = *index.marks.borrow();
        if now != marks {
            marks = now;
            continue;
        }
        if servers.as_ref().is_some_and(|s| Arc::ptr_eq(s, &stop)) {
            *servers = None;
        }
        drop(servers);
        index.notify();
        return;
    }
}

pub(crate) fn follow_changes(core: &Arc<Core>) {
    let Some(index) = &core.index else { return };
    let mut marks = index.marks.subscribe();
    let mut transfers = core.engine.subscribe();
    let core = Arc::downgrade(core);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = marks.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let Some(c) = core.upgrade() else { return };
                    if let Some(index) = &c.index {
                        c.index_kick_servers(index);
                    }
                }
                event = transfers.recv() => match event {
                    Ok(TransferEvent::Finished(id)) => {
                        let Some(c) = core.upgrade() else { return };
                        c.index_mark_transfer(id);
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            }
        }
    });
}

async fn run_worker(core: Weak<Core>, stop: Arc<AtomicBool>) {
    let Some(mut round) = core
        .upgrade()
        .and_then(|c| c.index.as_ref().map(NameIndex::round))
    else {
        return;
    };
    loop {
        refresh_due(&core, &stop, true).await;
        let Some(c) = core.upgrade() else { return };
        let Some(index) = &c.index else { return };
        let mut worker = lock(&index.worker);
        let now = index.round();
        if now != round {
            round = now;
            continue;
        }
        if worker.as_ref().is_some_and(|w| Arc::ptr_eq(&w.stop, &stop)) {
            *worker = None;
        }
        drop(worker);
        index.notify();
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Capabilities;
    use crate::locations::LocationRegistry;
    use crate::paths::AppPaths;
    use crate::provider::memory::MemoryProvider;
    use crate::settings::LocationPrefs;
    use std::time::Duration;

    const HOUR_MS: i64 = 60 * 60 * 1000;

    async fn open(dir: &std::path::Path) -> Arc<Core> {
        std::fs::create_dir_all(dir.join("Documents")).unwrap();
        let paths = AppPaths::new(dir);
        let registry = LocationRegistry::with_media_root(paths.clone(), dir.join("media"));
        Core::open_with(paths, registry).await.unwrap()
    }

    fn add_server(core: &Core, id: &str, indexed: bool) {
        let kind = LocationKind::Server {
            provider: "sftp".into(),
        };
        core.locations.register(
            Location::remote(id, kind, id, None),
            Arc::new(MemoryProvider::new(Capabilities::with(&[]))),
        );
        if indexed {
            core.location_prefs
                .set(&LocationPrefs {
                    index_names: true,
                    ..LocationPrefs::new(id)
                })
                .unwrap();
        }
    }

    fn checked_root(index: &NameIndex, location: &str, checked_ms: i64) -> RootInfo {
        let root = index.store.root(location, &VPath::root()).unwrap();
        let pass = index.store.begin_pass(root.id).unwrap();
        assert!(index
            .store
            .mark_checked(root.id, &VPath::root(), &VPath::root(), pass, None)
            .unwrap());
        assert!(index.store.finish_pass(root.id, pass, checked_ms).unwrap());
        index.store.root(location, &VPath::root()).unwrap()
    }

    #[tokio::test]
    async fn a_server_index_is_checked_again_once_six_hours_have_passed() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        add_server(&core, "nv-nas", true);
        let index = core.index.as_ref().unwrap();
        let target = core
            .index_targets()
            .into_iter()
            .find(|t| t.location == "nv-nas")
            .unwrap();
        checked_root(index, "nv-nas", crate::org::now_ms() - 5 * HOUR_MS);
        assert!(Core::index_due(index, &target).unwrap().is_none());
        checked_root(index, "nv-nas", crate::org::now_ms() - 7 * HOUR_MS);
        assert!(Core::index_due(index, &target).unwrap().is_some());
    }

    #[tokio::test]
    async fn a_failed_place_is_tried_again_after_fifteen_minutes_not_before() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        let index = core.index.as_ref().unwrap();
        index.record("nv-nas", Some(ErrorKind::ConnectionLost));
        let minute = 60 * 1000;
        lock(&index.failures).get_mut("nv-nas").unwrap().at_ms = Some(crate::org::now_ms() - 14 * minute);
        assert_eq!(index.retry_failed("nv-nas"), Some(false));
        lock(&index.failures).get_mut("nv-nas").unwrap().at_ms = Some(crate::org::now_ms() - 15 * minute);
        assert_eq!(index.retry_failed("nv-nas"), Some(true));
    }

    #[tokio::test]
    async fn followers_counts_who_listens_for_index_changes() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        let index = core.index.as_ref().unwrap();
        let before = index.followers();
        let listeners = (index.subscribe(), index.subscribe());
        assert_eq!(index.followers(), before + 2);
        drop(listeners);
        assert_eq!(index.followers(), before);
    }

    #[tokio::test]
    async fn a_ready_index_answers_only_for_places_that_are_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        add_server(&core, "nv-nas", false);
        let index = core.index.as_ref().unwrap();
        checked_root(index, "nv-nas", crate::org::now_ms());
        checked_root(index, "user-documents", crate::org::now_ms());
        assert!(core.index_ready_root("nv-nas").is_none());
        assert!(core.index_ready_root("user-documents").is_some());
    }

    #[tokio::test]
    async fn names_of_a_server_no_longer_indexed_are_forgotten_unknown_places_kept() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        add_server(&core, "nv-nas", false);
        let index = core.index.as_ref().unwrap();
        index.store.root("nv-nas", &VPath::root()).unwrap();
        index.store.root("nv-gone", &VPath::root()).unwrap();
        core.index_forget_unwanted();
        let left: Vec<String> = index
            .store
            .roots()
            .unwrap()
            .into_iter()
            .map(|r| r.location)
            .collect();
        assert!(!left.contains(&"nv-nas".to_owned()), "{left:?}");
        assert!(left.contains(&"nv-gone".to_owned()), "{left:?}");
    }

    #[tokio::test]
    async fn changes_on_two_indexed_servers_at_once_still_wake_the_server_crawl() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        add_server(&core, "nv-a", true);
        add_server(&core, "nv-b", true);
        let index = core.index.as_ref().unwrap();
        checked_root(index, "nv-a", crate::org::now_ms());
        checked_root(index, "nv-b", crate::org::now_ms());
        let before = *index.marks.borrow();
        core.index_mark_changed(&[Uri::root("nv-a"), Uri::root("nv-b")]);
        assert_ne!(*index.marks.borrow(), before);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_device_crawl_runs_on_its_own_thread_while_the_app_runtime_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let core = open(dir.path()).await;
        std::fs::write(dir.path().join("Documents/note.txt"), b"x").unwrap();
        let index = core.index.as_ref().unwrap();
        let mut changes = index.subscribe();
        let (done, crawled) = std::sync::mpsc::channel();
        let seen = Arc::clone(&core);
        let watcher = std::thread::spawn(move || {
            let documents_ready = || {
                seen.index_status()
                    .iter()
                    .any(|s| s.location == "user-documents" && s.state == RootState::Ready)
            };
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            rt.block_on(async {
                while !documents_ready() {
                    if changes.changed().await.is_err() {
                        return;
                    }
                }
                done.send(()).ok();
            });
        });
        core.index_set_conditions(|c| c.app_active = true);
        assert_eq!(index.running(), Some(Mode::Idle));
        crawled
            .recv_timeout(Duration::from_secs(20))
            .expect("the device folders indexed while this runtime is blocked");
        watcher.join().unwrap();
    }

    #[tokio::test]
    async fn a_full_index_says_no_space_lets_the_others_finish_and_clears_once_a_crawl_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in ["Documents", "Downloads"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for i in 0..2000 {
            std::fs::write(root.join(format!("Documents/many-{i:05}.txt")), b"x").unwrap();
        }
        let paths = AppPaths::new(root);
        let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        let index = core.index.as_ref().unwrap();
        index.store.stop_growing();
        let stop = Arc::new(AtomicBool::new(false));
        refresh_due(&Arc::downgrade(&core), &stop, true).await;
        let state = |location: &str| {
            core.index_status()
                .into_iter()
                .find(|s| s.location == location)
                .map(|s| (s.state, s.no_space))
        };
        assert_eq!(state("user-documents"), Some((RootState::Failed, true)));
        assert_eq!(state("user-downloads"), Some((RootState::Ready, false)));
        let documents = index.store.root("user-documents", &VPath::root()).unwrap();
        index
            .store
            .set_state(documents.id, RootState::Crawling, None)
            .unwrap();
        assert_eq!(
            state("user-documents"),
            Some((RootState::Failed, true)),
            "a failure the full store could not save still shows"
        );
        index.store.grow_again();
        refresh_due(&Arc::downgrade(&core), &stop, true).await;
        assert_eq!(
            state("user-documents"),
            Some((RootState::Failed, true)),
            "the full place waits before it is walked again"
        );
        index.retry_failed_soon();
        refresh_due(&Arc::downgrade(&core), &stop, true).await;
        assert_eq!(state("user-documents"), Some((RootState::Ready, false)));
    }

    #[tokio::test]
    async fn a_reset_stops_the_crawls_and_forgets_what_it_knew() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let registry = LocationRegistry::with_media_root(paths.clone(), dir.path().join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        let index = core.index.as_ref().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        *lock(&index.worker) = Some(Worker {
            stop: Arc::clone(&stop),
            mode: Mode::Idle,
        });
        let servers = Arc::new(AtomicBool::new(false));
        *lock(&index.servers) = Some(Arc::clone(&servers));
        index.record("nv-nas", Some(ErrorKind::ConnectionLost));
        lock(&index.refreshed).roots.insert(7);
        let round = index.round();
        index.reset().unwrap();
        assert!(stop.load(Ordering::Relaxed) && servers.load(Ordering::Relaxed));
        assert!(index.running().is_none() && !index.servers_running());
        assert_eq!(index.failure("nv-nas"), None);
        assert!(lock(&index.refreshed).roots.is_empty());
        assert_ne!(
            index.round(),
            round,
            "a crawl running across the reset counts for nothing"
        );
    }

    #[tokio::test]
    async fn a_failure_is_tried_again_once_its_wait_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let registry = LocationRegistry::with_media_root(paths.clone(), dir.path().join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        let index = core.index.as_ref().unwrap();
        index.record("nv-nas", Some(ErrorKind::ConnectionLost));
        assert_eq!(index.retry_failed("nv-nas"), Some(false));
        let failed_at = |ago: i64| {
            lock(&index.failures).get_mut("nv-nas").unwrap().at_ms = Some(now_ms() - ago);
        };
        failed_at(FAILED_RETRY_MS - 60_000);
        assert_eq!(index.retry_failed("nv-nas"), Some(false));
        failed_at(FAILED_RETRY_MS);
        assert_eq!(index.retry_failed("nv-nas"), Some(true));
        failed_at(0);
        index.retry_failed_soon();
        assert_eq!(index.retry_failed("nv-nas"), Some(true));
        assert_eq!(index.retry_failed("nv-other"), None);
    }
}
