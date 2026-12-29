// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app_archives::OpenArchives;
use crate::app_reach::{Reach, ServerStates};
use crate::app_trash::LocalTrasher;
use crate::bridge::{Attention, BridgeClient, BridgeConfig, BridgeStatus, Network, RemoteLocation};
use crate::db::Db;
use crate::departures::Departures;
use crate::dircache::DirCache;
use crate::entry::Entry;
use crate::error::{Error, ErrorKind, Result};
use crate::home_layout::HomeLayout;
use crate::locations::{ConnectionState, Location, LocationKind, LocationRegistry, LocationStatus};
use crate::ops::names::{is_valid_name, NameRules};
use crate::ops::plan::{PlanOptions, Planner};
use crate::ops::{OperationKind, Plan};
use crate::org::favourites::Favourites;
use crate::org::recents::Recents;
use crate::paths::AppPaths;
use crate::preparing::{Preparations, Preparing, Request};
use crate::provider::{list_all, Lane, Provider, ProviderResolver, RenameMode};
use crate::room::Room;
use crate::search::RecentSearches;
use crate::settings::{LocationPrefsStore, Settings};
use crate::sort::SortKey;
use crate::transfer::clock::SystemClock;
use crate::transfer::{
    ArchiveOpener, Engine, EngineConfig, EngineDeps, MoveListener, TransferId, TransferOptions,
};
use crate::trash::Trash;
use crate::uri::{LocationId, Uri};
use crate::viewprefs::{ViewMode, ViewPrefs};
use crate::volumes::VolumeWatcher;
use crate::watch::{DirWatch, DirWatcher, WatchEvent, DIR_DEBOUNCE};
use crate::workcopy::WorkingCopies;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;

const DIRCACHE_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    Transfer(TransferId),
    NeedsSummary(Box<Plan>),
    Nothing,
}

const LIST_PARENT_FROM: usize = 64;

pub(crate) async fn check_name(provider: &dyn Provider, name: &[u8]) -> Result<()> {
    let rules = NameRules::from_capabilities(&provider.known_capabilities().await);
    if is_valid_name(name, rules) {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::InvalidName,
        "the name is not allowed there",
    ))
}

fn parents_worth_listing(items: &[Uri]) -> Vec<Uri> {
    let mut counts: HashMap<Uri, usize> = HashMap::new();
    for parent in items.iter().filter_map(Uri::parent) {
        let count = counts.entry(parent).or_default();
        *count = count.saturating_add(1);
    }
    let mut parents: Vec<Uri> = counts
        .into_iter()
        .filter(|(_, count)| *count >= LIST_PARENT_FROM)
        .map(|(parent, _)| parent)
        .collect();
    parents.sort();
    parents
}

pub const EXIT_IO_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

pub struct Core {
    pub paths: AppPaths,
    pub db: Db,
    pub(crate) archive_parts: crate::app_operations::parts::Cleanup,
    pub locations: LocationRegistry,
    pub engine: Engine,
    pub preparations: Preparations,
    pub trash: Trash,
    pub dircache: DirCache,
    pub favourites: Favourites,
    pub recents: Recents,
    pub recent_searches: RecentSearches,
    pub departures: Departures,
    pub location_prefs: LocationPrefsStore,
    pub home_layout: HomeLayout,
    pub working_copies: WorkingCopies,
    pub bridge: Option<BridgeClient>,
    pub index: Option<crate::app_index::NameIndex>,
    pub(crate) runtime: tokio::runtime::Handle,
    settings: Mutex<Settings>,
    settings_changed: watch::Sender<u64>,
    _volume_watch: Option<VolumeWatcher>,
    dir_watcher: Mutex<Option<DirWatcher>>,
    power_save: AtomicBool,
    pub(crate) reach: Reach,
    app_active: AtomicBool,
    heap_trims: AtomicU64,
    pub(crate) shown_images: crate::app_viewers::ShownImages,
    pub(crate) open_archives: OpenArchives,
}

crate::opaque_debug!(Core);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

struct FollowChanges {
    favourites: Favourites,
    recents: Recents,
    departures: Departures,
    locations: LocationRegistry,
}

impl MoveListener for FollowChanges {
    fn moved(&self, from: &Uri, to: &Uri) {
        self.departures.tell(from, Some(to));
        if from.parent() != to.parent() {
            self.favourites.on_moved(from, to).ok();
            self.recents.on_moved(from, to).ok();
        }
    }

    fn deleted(&self, uri: &Uri) {
        self.departures.tell(uri, None);
        if self.locations.to_local_path(uri).is_none() {
            self.recents.forget(uri).ok();
        }
    }
}

fn clear_playback_copies(paths: &AppPaths) {
    let copies = paths.cache_dir().join("media");
    tokio::task::spawn_blocking(move || {
        if let Err(e) = crate::trash::remove_tree(&copies) {
            log::warn!("old playback copies not removed: {e}");
        }
    });
}

impl Core {
    pub async fn prepare_exit(&self) {
        self.engine.halt();
        tokio::time::timeout(EXIT_IO_LIMIT, self.locations.local_io_idle())
            .await
            .ok();
        self.engine.flush().await;
    }

    pub async fn open(paths: AppPaths) -> Result<Arc<Self>> {
        let bridge = BridgeConfig::for_app(&paths);
        Self::open_full(paths.clone(), LocationRegistry::new(paths), Some(bridge)).await
    }

    pub async fn open_with(paths: AppPaths, locations: LocationRegistry) -> Result<Arc<Self>> {
        Self::open_full(paths, locations, None).await
    }

    pub async fn open_full(
        paths: AppPaths,
        locations: LocationRegistry,
        bridge: Option<BridgeConfig>,
    ) -> Result<Arc<Self>> {
        Self::open_in(paths, locations, bridge, Room::default()).await
    }

    pub(crate) async fn open_in(
        paths: AppPaths,
        locations: LocationRegistry,
        bridge: Option<BridgeConfig>,
        room: Room,
    ) -> Result<Arc<Self>> {
        let db_path = paths.database();
        let db = tokio::task::spawn_blocking(move || Db::open(&db_path))
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))??;
        clear_playback_copies(&paths);
        locations.refresh();
        let volume_watch = watch_volumes(&locations);
        let trash = Trash::new(paths.trash_dir(), db.clone()).sharing(room.clone());
        let mut deps = EngineDeps::new(db.clone(), Arc::new(locations.clone()));
        deps.trasher = Some(Arc::new(LocalTrasher {
            locations: locations.clone(),
            trash: trash.clone(),
        }));
        let recents = Recents::new(db.clone());
        if let Err(e) = recents.drop_archives() {
            log::warn!("recents inside archives stay: {e}");
        }
        let departures = Departures::default();
        deps.moves = Some(Arc::new(FollowChanges {
            favourites: Favourites::new(db.clone()),
            recents: recents.clone(),
            departures: departures.clone(),
            locations: locations.clone(),
        }));
        let (archive_parts, requests) =
            crate::app_operations::parts::Cleanup::new(db.clone(), locations.clone());
        deps.leftovers = Some(Arc::new(archive_parts.clone()));
        let open_archives = OpenArchives::new(locations.clone(), paths.cache_dir().join("archives"));
        deps.archives = Some(Arc::new(open_archives.clone()));
        let cfg = EngineConfig {
            scratch_dir: paths.cache_dir(),
            room,
            ..EngineConfig::default()
        };
        let engine = Engine::new(deps, cfg);
        let settings = Settings::default();
        let client = match bridge {
            Some(cfg) => Some(BridgeClient::start(cfg)?),
            None => None,
        };
        let index_path = paths.index_database();
        let index = tokio::task::spawn_blocking(move || crate::index::store::IndexStore::open(&index_path))
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
            .map_err(|e| log::warn!("search index not opened: {e}"))
            .ok()
            .map(crate::app_index::NameIndex::new);
        let core = Self {
            archive_parts,
            index,
            runtime: tokio::runtime::Handle::current(),
            dircache: DirCache::new(db.clone(), DIRCACHE_ENTRIES)?,
            favourites: Favourites::new(db.clone()),
            recents,
            departures,
            recent_searches: RecentSearches::new(db.clone()),
            location_prefs: LocationPrefsStore::new(db.clone()),
            home_layout: HomeLayout::new(db.clone()),
            working_copies: WorkingCopies::new(db.clone(), paths.clone(), Arc::new(SystemClock)),
            bridge: client.clone(),
            settings: Mutex::new(settings),
            settings_changed: watch::channel(0).0,
            _volume_watch: volume_watch,
            dir_watcher: Mutex::default(),
            power_save: AtomicBool::new(false),
            reach: Reach::default(),
            app_active: AtomicBool::new(true),
            heap_trims: AtomicU64::new(0),
            shown_images: crate::app_viewers::ShownImages::default(),
            open_archives,
            paths,
            db,
            locations,
            preparations: Preparations::new({
                let engine = engine.clone();
                move |id| engine.tell_changed(id)
            }),
            engine,
            trash,
        };
        let core = Arc::new(core);
        crate::app_operations::parts::follow(&core, requests).await;
        crate::app_index::follow_changes(&core);
        if let Some(client) = client {
            spawn_network_sync(&core, &client);
            spawn_drive_label_sync(&core, &client);
            spawn_bridge_sync(&core, client);
            crate::powersave::spawn(&core, zbus::Connection::system());
            crate::powersave::spawn_charger(&core, zbus::Connection::system());
        }
        Ok(core)
    }

    pub fn power_save(&self) -> bool {
        self.power_save.load(Ordering::Relaxed)
    }

    pub fn on_mobile_data(&self) -> bool {
        self.bridge
            .as_ref()
            .is_some_and(|b| b.network() == Network::Mobile)
    }

    pub fn set_app_active(self: &Arc<Self>, active: bool) {
        self.index_set_conditions(|c| c.app_active = active);
        if self.app_active.swap(active, Ordering::Relaxed) && !active {
            crate::sys::trim_heap();
            self.heap_trims.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn heap_trims(&self) -> u64 {
        self.heap_trims.load(Ordering::Relaxed)
    }

    pub fn set_power_save(&self, on: bool) {
        self.power_save.store(on, Ordering::Relaxed);
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn apply_settings(&self, settings: Settings) {
        let settings = settings.sanitised();
        self.recents.set_enabled(settings.recents_enabled);
        if let Err(e) = self.dircache.set_max_age_days(settings.listing_cache_days) {
            log::warn!("stored listings not purged: {e}");
        }
        self.engine.set_limits(
            settings.local_concurrency as usize,
            settings.remote_lanes as usize,
        );
        self.engine.keep_history_for(settings.history_retention_days);
        if let Some(index) = &self.index {
            index.set_settings(settings.index_on_charger, settings.index_on_mobile);
        }
        let previous = std::mem::replace(&mut *lock(&self.settings), settings.clone());
        if previous != settings {
            self.settings_changed
                .send_modify(|generation| *generation = (*generation).saturating_add(1));
        }
    }

    pub fn watch_settings(&self) -> watch::Receiver<u64> {
        self.settings_changed.subscribe()
    }

    pub fn watch_dir(&self, dir: &Path) -> Result<(DirWatch, UnboundedReceiver<WatchEvent>)> {
        let watcher = {
            let mut slot = lock(&self.dir_watcher);
            match &*slot {
                Some(w) => w.clone(),
                None => slot.insert(DirWatcher::new(DIR_DEBOUNCE)?).clone(),
            }
        };
        watcher.watch(dir)
    }

    pub fn view_prefs(&self) -> ViewPrefs {
        view_defaults(&self.settings())
    }

    pub fn provider(&self, location: &str) -> Result<Arc<dyn Provider>> {
        self.locations.provider(location)
    }

    pub fn location(&self, id: &str) -> Option<Location> {
        self.locations.get(id)
    }

    pub async fn list(&self, dir: &Uri, cached: impl FnOnce(Vec<Entry>)) -> Result<Vec<Entry>> {
        if let Ok(Some(hit)) = self.dircache.get(dir) {
            cached(hit.entries);
        }
        let provider = self.provider(&dir.location)?;
        let fresh = list_all(provider.as_ref(), &dir.path, Lane::Interactive).await?;
        self.listed(&*provider, dir, &fresh);
        Ok(fresh)
    }

    pub(crate) fn listed(&self, provider: &dyn Provider, dir: &Uri, entries: &[Entry]) {
        if !provider.opened_with_password() {
            self.dircache.put(dir, entries).ok();
        }
        self.archive_parts.listed(dir);
        self.server_returned(&dir.location);
    }

    pub async fn stat(&self, uri: &Uri) -> Result<Entry> {
        self.provider(&uri.location)?
            .stat(&uri.path, true, Lane::Interactive)
            .await
    }

    pub async fn make_folder(&self, parent: &Uri, name: &[u8]) -> Result<Uri> {
        let uri = parent.join(name)?;
        let provider = self.provider(&uri.location)?;
        check_name(&*provider, name).await?;
        provider.make_dir(&uri.path, true).await?;
        self.invalidate(parent);
        Ok(uri)
    }

    pub async fn rename(&self, uri: &Uri, new_name: &[u8]) -> Result<Uri> {
        let parent = uri
            .parent()
            .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "cannot rename a location"))?;
        let to = parent.join(new_name)?;
        if &to == uri {
            return Ok(to);
        }
        let provider = self.provider(&uri.location)?;
        check_name(&*provider, new_name).await?;
        provider
            .rename(&uri.path, &to.path, RenameMode::NoReplace)
            .await?;
        self.after_move(uri, &to);
        self.invalidate(&parent);
        Ok(to)
    }

    fn after_move(&self, from: &Uri, to: &Uri) {
        self.favourites.on_moved(from, to).ok();
        self.recents.on_moved(from, to).ok();
        self.departures.tell(from, Some(to));
    }

    pub fn deletes_to_trash(&self, uri: &Uri) -> bool {
        self.settings().recently_deleted && self.locations.keeps_trash(&uri.location)
    }

    pub(crate) async fn listed_parents(
        &self,
        items: &[Uri],
    ) -> Result<HashMap<Uri, HashMap<Vec<u8>, Entry>>> {
        let mut listed = HashMap::new();
        for parent in parents_worth_listing(items) {
            let provider = self.provider(&parent.location)?;
            let listing = list_all(&*provider, &parent.path, Lane::Bulk)
                .await
                .map_err(|e| e.about(&parent))?;
            let names = listing.into_iter().map(|e| (e.name.clone(), e)).collect();
            listed.insert(parent, names);
        }
        Ok(listed)
    }

    pub async fn plan(&self, kind: OperationKind, sources: Vec<Uri>, dest: Uri) -> Result<Plan> {
        let settings = self.settings();
        let all_local = self.locations.to_local_path(&dest).is_some()
            && sources.iter().all(|s| self.locations.to_local_path(s).is_some());
        let opts = PlanOptions {
            threshold_items: settings.large_op_items,
            threshold_bytes: settings.large_op_bytes,
            same_provider_kind: (kind == OperationKind::Move && all_local).then_some(true),
            follow_links_outside: all_local,
            ..PlanOptions::default()
        };
        let cancel = AtomicBool::new(false);
        Planner::plan(kind, sources, dest, &self.locations, &opts, &cancel, &|_| {}).await
    }

    pub(crate) fn prepare(&self, kind: OperationKind, sources: &[Uri], dest: &Uri) -> Option<Preparing> {
        self.prepare_request(Request {
            kind,
            sources: sources.to_vec(),
            dest: dest.clone(),
            trash: false,
        })
    }

    pub(crate) fn prepare_request(&self, request: Request) -> Option<Preparing> {
        let title = request.sources.first().map(|s| self.display_title(s));
        let (kind, sources) = (request.kind, request.sources.clone());
        let mut preparing = self.preparations.begin(request, title.unwrap_or_default())?;
        if kind != OperationKind::Delete {
            preparing.reads(self.engine.reading(kind, &sources));
        }
        Some(preparing)
    }

    pub async fn copy_or_move(&self, kind: OperationKind, sources: Vec<Uri>, dest: Uri) -> Result<Started> {
        let Some(preparing) = self.prepare(kind, &sources, &dest) else {
            return Ok(Started::Nothing);
        };
        let mut plan = preparing.watch(self.plan(kind, sources, dest)).await?;
        plan.hold.reading = preparing.reading();
        if plan.needs_summary {
            return Ok(Started::NeedsSummary(Box::new(plan)));
        }
        if kind == OperationKind::Move && plan.items.is_empty() {
            return Ok(Started::Nothing);
        }
        self.start_plan(plan).await.map(Started::Transfer)
    }

    pub async fn start_plan(&self, mut plan: Plan) -> Result<TransferId> {
        let hold = std::mem::take(&mut plan.hold);
        let settings = self.settings();
        if plan.kind == OperationKind::Extract {
            let dest = &plan.destination;
            self.provider(&dest.location)?.make_dir(&dest.path, false).await?;
            if let Some(parent) = dest.parent() {
                self.invalidate(&parent);
            }
        }
        let first = plan.items.first();
        let archive = first.and_then(|it| self.open_archives.source(&it.src.location));
        let options = TransferOptions {
            verify_checksums: settings.verify_checksums,
            preserve_mtime: settings.preserve_mtimes,
            preserve_mode: settings.preserve_permissions,
            trash: settings.recently_deleted,
            archive: archive.map(Box::new),
            ..TransferOptions::default()
        };
        let title = self.plan_title(&plan);
        self.invalidate(&plan.destination);
        let id = self.engine.add(plan, &title, options).await;
        if let (Ok(_), Some(reading)) = (&id, &hold.reading) {
            reading.hand_over();
        }
        drop(hold);
        id
    }

    pub(crate) fn plan_title(&self, plan: &Plan) -> String {
        let first = plan.items.first();
        if plan.kind == OperationKind::Extract {
            if let Some(archive) = first.and_then(|i| self.locations.get(&i.src.location)) {
                return archive.name;
            }
        }
        first
            .and_then(|i| i.src.name().map(crate::vpath::display_name))
            .unwrap_or_default()
    }

    pub fn invalidate(&self, dir: &Uri) {
        self.dircache.invalidate(dir).ok();
        self.index_mark_changed(std::slice::from_ref(dir));
    }
}

fn watch_volumes(locations: &LocationRegistry) -> Option<VolumeWatcher> {
    match locations.watch_volumes() {
        Ok(watcher) => Some(watcher),
        Err(e) => {
            log::warn!("removable volumes are not followed live: {e}");
            None
        }
    }
}

fn spawn_network_sync(core: &Arc<Core>, client: &BridgeClient) {
    let weak = Arc::downgrade(core);
    let mut network = client.watch_network();
    tokio::spawn(async move {
        let mut before = None;
        loop {
            let Some(core) = weak.upgrade() else { return };
            let now = *network.borrow_and_update();
            core.index_set_conditions(|c| c.network = now);
            if now.is_online() {
                core.network_returned();
            }
            let there = !matches!(now, Network::Unknown | Network::Offline);
            if there && before.is_some_and(|b| b != now) {
                core.engine.network_available(true);
            }
            before = Some(now);
            drop(core);
            if network.changed().await.is_err() {
                return;
            }
        }
    });
}

#[derive(Default)]
struct BridgeNews {
    ready: Option<bool>,
    connected: HashSet<LocationId>,
}

impl BridgeNews {
    fn bridge_changed(&mut self, ready: bool) -> bool {
        self.ready.replace(ready) != Some(ready)
    }

    fn newly_connected(&mut self, remote: &[RemoteLocation]) -> Vec<LocationId> {
        let now: HashSet<LocationId> = remote
            .iter()
            .filter(|l| l.connection == ConnectionState::Connected)
            .map(|l| l.id.clone())
            .collect();
        let new = now.difference(&self.connected).cloned().collect();
        self.connected = now;
        new
    }
}

fn spawn_drive_label_sync(core: &Arc<Core>, client: &BridgeClient) {
    let weak = Arc::downgrade(core);
    let mut drives = client.watch_drives();
    tokio::spawn(async move {
        while drives.changed().await.is_ok() {
            let Some(core) = weak.upgrade() else { return };
            let known = drives.borrow_and_update().clone();
            if !known.is_empty() {
                core.locations.set_drive_labels(
                    known
                        .iter()
                        .filter(|d| !d.label.is_empty())
                        .filter_map(|d| Some((d.mount_point.clone()?, d.label.clone())))
                        .collect(),
                );
            }
        }
    });
}

fn spawn_bridge_sync(core: &Arc<Core>, client: BridgeClient) {
    let weak = Arc::downgrade(core);
    let mut locations = client.watch_locations();
    let mut status = client.watch_status();
    let mut servers = ServerStates::default();
    tokio::spawn(async move {
        let mut news = BridgeNews::default();
        loop {
            let Some(core) = weak.upgrade() else { return };
            let current = *status.borrow_and_update();
            let ready = current == BridgeStatus::Ready;
            let remote = locations.borrow_and_update().clone();
            let entries = remote_entries(&client, &remote, current);
            let returned = servers.returned(entries.iter().map(|(location, _)| location));
            core.locations.set_remote(entries);
            if news.bridge_changed(ready) {
                core.engine.bridge_available(ready);
            }
            for location in returned {
                core.server_returned(&location);
            }
            for server in news.newly_connected(&remote) {
                core.engine.server_connected(&server);
            }
            drop(core);
            tokio::select! {
                changed = locations.changed() => if changed.is_err() { return },
                changed = status.changed() => if changed.is_err() { return },
            }
        }
    });
}

fn remote_entries(
    client: &BridgeClient,
    remote: &[RemoteLocation],
    status: BridgeStatus,
) -> Vec<(Location, Arc<dyn Provider>)> {
    let shown = matches!(
        status,
        BridgeStatus::Ready | BridgeStatus::Reconnecting | BridgeStatus::Unavailable
    );
    if !shown {
        return Vec::new();
    }
    remote
        .iter()
        .map(|r| {
            let kind = LocationKind::Server {
                provider: r.provider.clone(),
            };
            let mut location = Location::remote(r.id.clone(), kind, r.name.clone(), r.url.clone());
            location.address = r.root_address();
            location.connection = match status {
                BridgeStatus::Reconnecting => ConnectionState::Connecting,
                BridgeStatus::Unavailable => ConnectionState::Disconnected,
                _ => r.connection.clone(),
            };
            let (status, attention) = match (status, r.attention) {
                (BridgeStatus::Reconnecting, _) => (LocationStatus::Connecting, None),
                (BridgeStatus::Unavailable, _) => (LocationStatus::Offline, None),
                (_, Attention::AuthFailed) if r.connection != ConnectionState::Connected => {
                    (LocationStatus::NeedsAttention, Some("auth-failed".to_owned()))
                }
                (_, Attention::ServerIdentityChanged) => (
                    LocationStatus::NeedsAttention,
                    Some("server-identity-changed".to_owned()),
                ),
                _ => (LocationStatus::Ready, None),
            };
            location.status = status;
            location.attention = attention;
            let provider: Arc<dyn Provider> = Arc::new(client.provider(&r.id));
            (location, provider)
        })
        .collect()
}

fn view_defaults(s: &Settings) -> ViewPrefs {
    let base = ViewPrefs::default();
    ViewPrefs {
        sort: SortKey::parse(&s.sort_key).unwrap_or(base.sort),
        descending: s.sort_descending,
        folders_first: s.folders_first,
        show_hidden: s.show_hidden,
        view_mode: ViewMode::parse(&s.view_mode).unwrap_or(base.view_mode),
        thumbnails: s.thumbnails_local,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpath::VPath;

    fn uris(parent: &str, n: usize) -> Vec<Uri> {
        (0..n)
            .map(|i| Uri::parse(&format!("lautta://user-documents/{parent}/f{i}")).unwrap())
            .collect()
    }

    fn server(id: &str, connection: ConnectionState) -> RemoteLocation {
        RemoteLocation {
            id: id.to_owned(),
            bridge_id: id.to_owned(),
            provider: "sftp".to_owned(),
            name: "NAS".to_owned(),
            host: "nas.home".to_owned(),
            port: None,
            user: None,
            account_id: None,
            start_path: VPath::root(),
            absolute_paths: false,
            url: None,
            attention: Attention::None,
            connection,
            access: crate::bridge::Level::Full,
        }
    }

    #[test]
    fn a_failed_connection_attempt_is_no_news_about_the_bridge() {
        let mut news = BridgeNews::default();
        assert!(news.bridge_changed(true));
        assert!(!news.bridge_changed(true));
        for state in [
            ConnectionState::Connecting,
            ConnectionState::Failed("Timeout".into()),
            ConnectionState::Disconnected,
        ] {
            assert!(news.newly_connected(&[server("nv-1", state)]).is_empty());
        }
        assert!(news.bridge_changed(false));
        assert!(!news.bridge_changed(false));
        assert!(news.bridge_changed(true));
    }

    #[test]
    fn a_server_is_newly_connected_once_per_connection() {
        let mut news = BridgeNews::default();
        let (up, down) = (ConnectionState::Connected, ConnectionState::Disconnected);
        assert_eq!(news.newly_connected(&[server("nv-1", up.clone())]), ["nv-1"]);
        let both = [server("nv-1", up.clone()), server("nv-2", up.clone())];
        assert_eq!(news.newly_connected(&both), ["nv-2"]);
        assert!(news.newly_connected(&both).is_empty());
        assert!(news.newly_connected(&[server("nv-1", down)]).is_empty());
        assert_eq!(news.newly_connected(&[server("nv-1", up)]), ["nv-1"]);
    }

    #[test]
    fn only_folders_with_many_chosen_items_are_listed_instead_of_asked_one_by_one() {
        let mut items = uris("many", LIST_PARENT_FROM);
        items.extend(uris("few", LIST_PARENT_FROM - 1));
        assert_eq!(
            parents_worth_listing(&items),
            [Uri::parse("lautta://user-documents/many").unwrap()]
        );
        assert!(parents_worth_listing(&uris("few", LIST_PARENT_FROM - 1)).is_empty());
    }
}
