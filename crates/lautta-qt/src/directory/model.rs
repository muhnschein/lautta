// SPDX-License-Identifier: LGPL-2.1-or-later

use super::TextAsk;
use crate::home::Guard;
use crate::json::from_json;
use crate::runtime::queued_callback;
use crate::runtime::{self, core, spawn_then};
use cpp::cpp;
use lautta_core::app::Core;
use lautta_core::app_directory::{file_url, forward_coalesced, ListEvent};
use lautta_core::bridge::Level;
use lautta_core::entry::{system_time_to_ms, Capabilities, Entry, EntryFlags};
use lautta_core::error::ErrorKind;
use lautta_core::filter::FilterOptions;
use lautta_core::foldercount::FolderCount;
use lautta_core::listing::{ListChange, ListingState};
use lautta_core::locations::{ConnectionState, LocationKind, LocationStatus};
use lautta_core::mime;
use lautta_core::num::Num;
use lautta_core::sort::SortKey;
use lautta_core::thumbs::{app_thumbnail_url, thumbnail_source, ThumbSettings, ThumbSource};
use lautta_core::thumbs_stamp::Stamp;
use lautta_core::thumbs_text::{thumb_monospace, type_icon};
use lautta_core::viewprefs::{suggest_grid, ViewMode, ViewPrefs};
use lautta_core::watch::DirWatch;
use lautta_core::{Error, Uri};
use qmetaobject::prelude::*;
use qmetaobject::{QByteArray, QPointer, QVariantList};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use tokio::sync::mpsc::unbounded_channel;

cpp! {{
    #include <QtCore/QAbstractItemModel>
}}
use tokio::task::AbortHandle;

const BATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(120);
const SUGGEST_SAMPLE: usize = 64;
const QUIET_AFTER_LISTINGS_OF: std::time::Duration = std::time::Duration::from_secs(1);
const REST_PER_LISTING: u32 = 3;
const LEFT_LISTING_ENDS_AT: std::time::Duration = std::time::Duration::from_secs(1);
const ROLE_BASE: i32 = 0x0100;
const ROLES: [&str; 26] = [
    "name",
    "nameIsLossy",
    "uri",
    "isDir",
    "isSymlink",
    "size",
    "modified",
    "created",
    "mode",
    "owner",
    "group",
    "hidden",
    "readonly",
    "mimeType",
    "category",
    "icon",
    "thumbnailSource",
    "selected",
    "transferState",
    "inaccessible",
    "itemCount",
    "itemCountCapped",
    "textThumb",
    "textPreview",
    "textPreviewMono",
    "typeIcon",
];

#[derive(Clone, Copy)]
enum BridgeChange {
    Ready,
    Locations,
    Online,
}

fn lost_bridge(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::ConnectionLost | ErrorKind::BridgeUnavailable)
}

fn level_of(core: &Core, location: &str) -> Option<Level> {
    core.bridge.as_ref()?.access(location)
}

fn connection_of(core: &Core, location: &str) -> ConnectionState {
    core.bridge
        .as_ref()
        .and_then(|b| b.location(location))
        .map(|r| r.connection)
        .unwrap_or_default()
}

fn qs(s: &str) -> QString {
    QString::from(s)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CountStamp {
    modified: Option<i64>,
    show_hidden: bool,
}

struct CountSlot {
    stamp: CountStamp,
    result: Option<FolderCount>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PreviewStamp {
    modified: Option<i64>,
    size: Option<u64>,
}

struct PreviewSlot {
    stamp: PreviewStamp,
    asked: Option<TextAsk>,
    text: Option<String>,
}

#[derive(QObject, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct DirectoryModel {
    base: qt_base_class!(trait QAbstractListModel),

    uri: qt_property!(QString; NOTIFY uriChanged WRITE set_uri),
    uriChanged: qt_signal!(),

    loading: qt_property!(bool; NOTIFY stateChanged),
    stale: qt_property!(bool; NOTIFY stateChanged),
    large: qt_property!(bool; NOTIFY stateChanged),
    offline: qt_property!(bool; NOTIFY stateChanged),
    errorKind: qt_property!(QString; NOTIFY stateChanged),
    errorMessage: qt_property!(QString; NOTIFY stateChanged),
    count: qt_property!(i32; NOTIFY stateChanged),
    cachedAt: qt_property!(f64; NOTIFY stateChanged),
    capabilities: qt_property!(QVariantList; NOTIFY stateChanged),
    writable: qt_property!(bool; NOTIFY stateChanged),
    changeable: qt_property!(bool; NOTIFY stateChanged),
    readable: qt_property!(bool; NOTIFY stateChanged),
    access: qt_property!(QString; NOTIFY stateChanged),
    locationName: qt_property!(QString; NOTIFY stateChanged),
    title: qt_property!(QString; NOTIFY stateChanged),
    folderCounts: qt_property!(bool; NOTIFY stateChanged),
    stateChanged: qt_signal!(),

    selectedCount: qt_property!(i32; NOTIFY selectionChanged),
    selectedFolders: qt_property!(i32; NOTIFY selectionChanged),
    selectionChanged: qt_signal!(),

    sortKey: qt_property!(QString; NOTIFY prefsChanged),
    descending: qt_property!(bool; NOTIFY prefsChanged),
    foldersFirst: qt_property!(bool; NOTIFY prefsChanged),
    showHidden: qt_property!(bool; NOTIFY prefsChanged),
    viewMode: qt_property!(QString; NOTIFY prefsChanged),
    thumbnails: qt_property!(bool; NOTIFY prefsChanged),
    suggestGrid: qt_property!(bool; NOTIFY prefsChanged),
    prefsChanged: qt_signal!(),

    filterText: qt_property!(QString; NOTIFY filterChanged WRITE set_filter_text),
    filterChanged: qt_signal!(),

    refresh: qt_method!(fn(&mut self)),
    revisit: qt_method!(fn(&mut self)),
    makeWay: qt_method!(fn(&mut self)),
    stopLoading: qt_method!(fn(&mut self)),
    select: qt_method!(fn(&mut self, uri: QString)),
    toggle: qt_method!(fn(&mut self, uri: QString)),
    selectAll: qt_method!(fn(&mut self)),
    clearSelection: qt_method!(fn(&mut self)),
    selectedUris: qt_method!(fn(&self) -> QVariantList),
    setViewPrefs: qt_method!(fn(&mut self, prefs_json: QString) -> bool),
    indexOf: qt_method!(fn(&self, uri: QString) -> i32),
    uriAt: qt_method!(fn(&self, index: i32) -> QString),
    hasCapability: qt_method!(fn(&self, flag: QString) -> bool),
    nameKind: qt_method!(fn(&self, name: QString) -> QString),
    kindOf: qt_method!(fn(&self, uri: QString) -> QString),
    shareType: qt_method!(fn(&self, uris_json: QString) -> QString),
    requestCount: qt_method!(fn(&mut self, uri: QString)),
    requestPreview: qt_method!(fn(&mut self, uri: QString)),
    cancelPreview: qt_method!(fn(&mut self, uri: QString)),
    setTransferState: qt_method!(fn(&mut self, uri: QString, state: QString)),
    rename: qt_method!(fn(&mut self, uri: QString, name: QString)),
    createFolder: qt_method!(fn(&mut self, name: QString)),
    renamed: qt_signal!(oldUri: QString, newUri: QString),
    renameFailed: qt_signal!(uri: QString, kind: QString, message: QString),
    created: qt_signal!(uri: QString),
    createFailed: qt_signal!(kind: QString, message: QString),

    dir: Option<Uri>,
    local_dir: Option<PathBuf>,
    state: ListingState,
    prefs: ViewPrefs,
    global: ViewPrefs,
    prefs_set: bool,
    filter: FilterOptions,
    flags: Vec<String>,
    adds: bool,
    thumb_settings: Option<ThumbSettings>,
    shown: usize,
    generation: u64,
    listing: u64,
    task: Option<Running>,
    making_way: bool,
    cut_short: bool,
    pending: Option<Vec<Entry>>,
    dirty: bool,
    listing_started: Option<std::time::Instant>,
    quiet_until: Option<std::time::Instant>,
    refresh_queued: Option<u64>,
    archive: bool,
    location_offline: bool,
    connection: ConnectionState,
    unreachable: bool,
    watcher: Option<DirWatch>,
    settings_watch: Option<Guard>,
    level: Option<Level>,
    bridge_watch: Option<Guard>,
    bridge_ready: u64,
    listing_ready: u64,
    relist_when_ready: bool,
    transfer_states: HashMap<Vec<u8>, String>,
    counts: HashMap<Vec<u8>, CountSlot>,
    previews: HashMap<Vec<u8>, PreviewSlot>,
}

lautta_core::opaque_debug!(DirectoryModel);

struct Running {
    task: AbortHandle,
    until: std::time::Instant,
}

impl Running {
    fn new(task: AbortHandle) -> Self {
        Self {
            task,
            until: lautta_core::sys::later(std::time::Instant::now(), LEFT_LISTING_ENDS_AT),
        }
    }

    fn rest(&self) -> std::time::Duration {
        self.until.saturating_duration_since(std::time::Instant::now())
    }

    fn stop(mut self) {
        self.until = std::time::Instant::now();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let rest = self.rest();
        if rest.is_zero() {
            self.task.abort();
        } else if !self.task.is_finished() {
            let task = self.task.clone();
            crate::timer::single_shot(rest, move || task.abort());
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
impl DirectoryModel {
    fn set_uri(&mut self, value: QString) {
        if self.uri == value {
            return;
        }
        self.uri = value;
        self.uriChanged();
        self.load();
    }

    fn load(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.stop_tasks();
        let parsed = Uri::parse(&self.uri.to_string());
        let (Some(core), Ok(dir)) = (core(), parsed) else {
            self.reset_state();
            self.fail(&Error::new(ErrorKind::InvalidArgument, "bad folder address"));
            return;
        };
        self.prefs = core.view_prefs();
        self.global = self.prefs;
        self.prefs_set = false;
        self.reset_state();
        self.thumb_settings = Some(ThumbSettings::new(&core.settings()));
        if self.settings_watch.is_none() {
            self.watch_settings(&core);
        }
        self.apply_prefs_state();
        self.flags = core.capability_flags(&dir.location);
        self.adds = core.may_add_to(&dir);
        if self.bridge_watch.is_none() {
            self.watch_bridge(&core);
        }
        self.level = level_of(&core, &dir.location);
        self.local_dir = core.locations.to_local_path(&dir);
        self.folderCounts = self.local_dir.is_some();
        let location = core.location(&dir.location);
        self.archive = location.as_ref().is_some_and(|l| l.kind == LocationKind::Archive);
        self.offline = false;
        self.location_offline = location
            .as_ref()
            .is_some_and(|l| l.status == LocationStatus::Offline);
        self.connection = connection_of(&core, &dir.location);
        let location_name = location.map(|l| l.name).unwrap_or_default();
        self.locationName = qs(&location_name);
        self.title = qs(&match dir.name() {
            Some(n) => String::from_utf8_lossy(n).into_owned(),
            None => location_name,
        });
        self.dir = Some(dir);
        self.loading = true;
        self.start_watch();
        self.start_listing(true);
        self.publish();
    }

    fn stop_tasks(&mut self) {
        if let Some(running) = self.task.take() {
            running.stop();
        }
        self.watcher = None;
        self.pending = None;
        self.dirty = false;
        self.cut_short = false;
        self.quiet_until = None;
    }

    fn reset_state(&mut self) {
        self.begin_reset_model();
        self.state = ListingState::from_prefs(&self.prefs);
        self.filter.show_hidden = self.prefs.show_hidden;
        self.state.set_filter(self.filter.clone());
        self.shown = 0;
        self.end_reset_model();
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.cachedAt = -1.0;
        self.suggestGrid = false;
        self.transfer_states.clear();
        self.counts.clear();
        self.previews.clear();
        self.folderCounts = false;
        self.dir = None;
        self.local_dir = None;
    }

    fn start_listing(&mut self, use_cache: bool) {
        let (Some(core), Some(dir)) = (core(), self.dir.clone()) else {
            return;
        };
        let me = QPointer::from(&*self);
        let generation = self.generation;
        let listing = self.next_listing();
        self.listing_started = Some(std::time::Instant::now());
        let cb = queued_callback(move |ev: ListEvent| {
            if let Some(m) = me.as_pinned() {
                m.borrow_mut().on_event(generation, listing, ev);
            }
        });
        let task = runtime::handle().spawn(async move {
            let (tx, rx) = unbounded_channel();
            let forward = forward_coalesced(rx, BATCH_EVERY, cb);
            tokio::join!(core.list_stream(&dir, use_cache, tx), forward);
        });
        self.task = Some(Running::new(task.abort_handle()));
    }

    fn next_listing(&mut self) -> u64 {
        self.listing = self.listing.saturating_add(1);
        self.listing_ready = self.bridge_ready;
        self.relist_when_ready = false;
        self.listing
    }

    fn start_watch(&mut self) {
        let (Some(core), Some(path)) = (core(), self.local_dir.clone()) else {
            return;
        };
        let (watcher, mut rx) = match core.watch_dir(&path) {
            Ok(w) => w,
            Err(e) => {
                if e.kind != ErrorKind::NotFound {
                    log::warn!("folder does not update live: {e}");
                }
                return;
            }
        };
        let me = QPointer::from(&*self);
        let generation = self.generation;
        let cb = queued_callback(move |()| {
            if let Some(m) = me.as_pinned() {
                m.borrow_mut().on_watch(generation);
            }
        });
        runtime::handle().spawn(async move {
            while rx.recv().await.is_some() {
                cb(());
            }
        });
        self.watcher = Some(watcher);
    }

    fn watch_bridge(&mut self, core: &Core) {
        let Some(bridge) = core.bridge.as_ref() else {
            return;
        };
        let mut locations = bridge.watch_locations();
        let mut status = bridge.watch_status();
        let mut network = bridge.watch_network();
        network.borrow_and_update();
        let guard = Guard::default();
        let mut stop = guard.subscribe();
        let me = QPointer::from(&*self);
        let cb = queued_callback(move |change: BridgeChange| {
            if let Some(m) = me.as_pinned() {
                let mut m = m.borrow_mut();
                match change {
                    BridgeChange::Ready => m.on_bridge_ready(),
                    BridgeChange::Locations => m.follow_location(),
                    BridgeChange::Online => m.list_again_if_unreachable(),
                }
            }
        });
        runtime::handle().spawn(async move {
            loop {
                tokio::select! {
                    r = locations.changed() => {
                        if r.is_err() { return }
                        locations.borrow_and_update();
                        cb(BridgeChange::Locations);
                    }
                    r = status.changed() => {
                        if r.is_err() { return }
                        if status.borrow_and_update().is_ready() {
                            cb(BridgeChange::Ready);
                        }
                    }
                    r = network.changed() => {
                        if r.is_err() { return }
                        if network.borrow_and_update().is_online() {
                            cb(BridgeChange::Online);
                        }
                    }
                    _ = stop.changed() => return,
                }
            }
        });
        self.bridge_watch = Some(guard);
    }

    fn on_bridge_ready(&mut self) {
        self.bridge_ready = self.bridge_ready.saturating_add(1);
        if std::mem::take(&mut self.relist_when_ready) {
            self.refresh();
        }
    }

    fn relist_once_bridge_ready(&mut self) {
        if self.bridge_ready == self.listing_ready {
            self.relist_when_ready = true;
        } else {
            self.refresh();
        }
    }

    fn follow_location(&mut self) {
        let (Some(core), Some(dir)) = (core(), self.dir.clone()) else {
            return;
        };
        let level = level_of(&core, &dir.location);
        if level != self.level {
            self.level = level;
            self.flags = core.capability_flags(&dir.location);
            self.adds = core.may_add_to(&dir);
            self.refresh();
        }
        self.follow_connection(connection_of(&core, &dir.location));
    }

    fn follow_connection(&mut self, connection: ConnectionState) {
        let now_connected =
            connection == ConnectionState::Connected && self.connection != ConnectionState::Connected;
        self.connection = connection;
        if now_connected {
            self.list_again_if_unreachable();
        }
    }

    fn list_again_if_unreachable(&mut self) {
        if self.unreachable && !self.loading {
            self.refresh();
        }
    }

    fn watch_settings(&mut self, core: &Core) {
        let guard = Guard::default();
        let mut stop = guard.subscribe();
        let mut changes = core.watch_settings();
        let me = QPointer::from(&*self);
        let cb = queued_callback(move |()| {
            if let Some(m) = me.as_pinned() {
                m.borrow_mut().follow_settings();
            }
        });
        runtime::handle().spawn(async move {
            loop {
                tokio::select! {
                    r = changes.changed() => if r.is_err() { return },
                    _ = stop.changed() => return,
                }
                changes.borrow_and_update();
                cb(());
            }
        });
        self.settings_watch = Some(guard);
    }

    fn on_watch(&mut self, generation: u64) {
        if generation != self.generation {
            return;
        }
        if self.loading {
            self.dirty = true;
        } else {
            self.refresh_when_quiet();
        }
    }

    fn refresh_when_quiet(&mut self) {
        let now = std::time::Instant::now();
        let Some(wait) = self.quiet_until.and_then(|t| t.checked_duration_since(now)) else {
            self.refresh();
            return;
        };
        let generation = self.generation;
        if self.refresh_queued.replace(generation) == Some(generation) {
            return;
        }
        let me = QPointer::from(&*self);
        crate::timer::single_shot(wait, move || {
            if let Some(m) = me.as_pinned() {
                m.borrow_mut().quiet_over(generation);
            }
        });
    }

    fn quiet_over(&mut self, generation: u64) {
        if self.refresh_queued == Some(generation) {
            self.refresh_queued = None;
            self.on_watch(generation);
        }
    }

    fn refresh(&mut self) {
        if self.dir.is_none() {
            return;
        }
        if let Some(running) = self.task.take() {
            running.stop();
        }
        self.pending = Some(Vec::new());
        self.loading = true;
        self.start_listing(false);
        self.publish();
    }

    fn makeWay(&mut self) {
        let Some(running) = self.task.as_ref().filter(|_| self.stops_unseen()) else {
            return;
        };
        self.making_way = true;
        let (me, listing) = (QPointer::from(&*self), self.listing);
        crate::timer::single_shot(running.rest(), move || {
            if let Some(m) = me.as_pinned() {
                m.borrow_mut().make_way(listing);
            }
        });
    }

    fn stops_unseen(&self) -> bool {
        self.loading && self.watcher.is_none() && !self.archive
    }

    fn make_way(&mut self, listing: u64) {
        if self.making_way && self.listing == listing && self.loading {
            self.stopLoading();
            self.cut_short = true;
        }
    }

    fn revisit(&mut self) {
        self.making_way = false;
        if self.watcher.is_some() {
            if self.state.has_folders() {
                self.on_watch(self.generation);
            }
        } else if !self.archive && !self.loading {
            self.refresh();
        }
    }

    fn stopLoading(&mut self) {
        if let Some(running) = self.task.take() {
            running.stop();
        }
        self.pending = None;
        self.state.finish();
        self.loading = false;
        self.publish();
    }

    fn on_event(&mut self, generation: u64, listing: u64, ev: ListEvent) {
        if generation != self.generation || listing != self.listing {
            return;
        }
        match ev {
            ListEvent::Cached { entries, fetched_ms } => {
                let changes = self.state.show_cached(entries);
                self.apply(changes);
                self.cachedAt = fetched_ms.to_f64();
                self.offline = self.location_offline;
                self.pending = Some(Vec::new());
                self.maybe_suggest_grid();
            }
            ListEvent::Batch(batch) => self.on_batch(batch),
            ListEvent::Done(Ok(())) => self.finish_ok(),
            ListEvent::Done(Err(e)) => {
                self.fail(&e);
                if lost_bridge(e.kind) {
                    self.relist_once_bridge_ready();
                }
            }
        }
        self.publish();
    }

    fn on_batch(&mut self, batch: Vec<Entry>) {
        match self.pending.as_mut() {
            Some(p) if self.cut_short => p.extend(batch.iter().cloned()),
            Some(p) => {
                p.extend(batch);
                return;
            }
            None => {}
        }
        let changes = self.state.apply_batch(batch);
        self.apply(changes);
        if self.state.len() >= SUGGEST_SAMPLE {
            self.maybe_suggest_grid();
        }
    }

    fn finish_ok(&mut self) {
        self.cut_short = false;
        match self.pending.take() {
            Some(all) => {
                let changes = self.state.replace_with_fresh(all);
                self.apply(changes);
            }
            None => self.state.finish(),
        }
        self.loading = false;
        self.offline = false;
        self.cachedAt = system_time_to_ms(std::time::SystemTime::now()).to_f64();
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.unreachable = false;
        self.maybe_suggest_grid();
        self.quiet_until = self
            .listing_started
            .map(|started| started.elapsed())
            .filter(|took| *took >= QUIET_AFTER_LISTINGS_OF)
            .map(|took| {
                lautta_core::sys::later(std::time::Instant::now(), took.saturating_mul(REST_PER_LISTING))
            });
        if std::mem::take(&mut self.dirty) {
            self.refresh_when_quiet();
        }
    }

    fn maybe_suggest_grid(&mut self) {
        if self.prefs_set || self.prefs.view_mode != ViewMode::List || self.state.is_large() {
            return;
        }
        if suggest_grid(self.state.visible_entries()) {
            self.suggestGrid = true;
            self.viewMode = qs(ViewMode::Grid.as_str());
            self.prefsChanged();
        }
    }

    fn fail(&mut self, e: &Error) {
        self.pending = None;
        self.loading = false;
        self.state.finish();
        if e.kind.is_connectivity() && self.state.total_len() > 0 && self.cachedAt >= 0.0 {
            self.offline = true;
            self.state.set_stale(true);
        }
        self.errorKind = qs(e.kind.name());
        self.errorMessage = qs(&e.message);
        self.unreachable = e.kind.is_connectivity();
        self.publish();
    }

    fn apply(&mut self, changes: Vec<ListChange>) {
        self.apply_roles(changes, &[]);
    }

    fn apply_roles(&mut self, changes: Vec<ListChange>, roles: &[&str]) {
        let mut updated: Option<(usize, usize)> = None;
        for change in changes {
            if let ListChange::Update { index } = change {
                match updated {
                    Some((first, last)) if last.saturating_add(1) == index => updated = Some((first, index)),
                    _ => {
                        self.rows_changed(updated.take(), roles);
                        updated = Some((index, index));
                    }
                }
                continue;
            }
            self.rows_changed(updated.take(), roles);
            match change {
                ListChange::Insert { index, count } => {
                    self.begin_insert_rows(
                        index.to_i32(),
                        index.saturating_add(count).saturating_sub(1).to_i32(),
                    );
                    self.shown = self.shown.saturating_add(count);
                    self.end_insert_rows();
                }
                ListChange::Remove { index, count } => {
                    self.begin_remove_rows(
                        index.to_i32(),
                        index.saturating_add(count).saturating_sub(1).to_i32(),
                    );
                    self.shown = self.shown.saturating_sub(count);
                    self.end_remove_rows();
                }
                ListChange::Update { .. } => {}
                ListChange::Reset => self.reset_rows(),
            }
        }
        self.rows_changed(updated, roles);
        if self.shown != self.state.len() {
            self.reset_rows();
        }
    }

    fn rows_changed(&mut self, range: Option<(usize, usize)>, roles: &[&str]) {
        let Some((first, last)) = range else { return };
        let (a, b) = (self.row_index(first.to_i32()), self.row_index(last.to_i32()));
        let ids: Vec<i32> = roles
            .iter()
            .filter_map(|name| ROLES.iter().position(|r| r == name))
            .map(|i| ROLE_BASE.saturating_add(i.to_i32()))
            .collect();
        let (ids, len, obj) = (ids.as_ptr(), ids.len(), self.get_cpp_object());
        cpp!(unsafe [obj as "QAbstractItemModel*", a as "QModelIndex", b as "QModelIndex",
                     ids as "const int*", len as "size_t"] {
            QVector<int> roles;
            for (size_t i = 0; i < len; ++i)
                roles << ids[i];
            if (obj)
                emit obj->dataChanged(a, b, roles);
        });
    }

    fn reset_rows(&mut self) {
        self.begin_reset_model();
        self.shown = self.state.len();
        self.end_reset_model();
    }

    fn publish(&mut self) {
        self.count = self.state.len().to_i32();
        self.stale = self.state.is_stale();
        self.large = self.state.is_large();
        let flags: Vec<&str> = self.flags.iter().map(String::as_str).collect();
        let caps = Capabilities::with(&flags);
        self.writable = self.adds;
        self.changeable = caps.changeable();
        self.readable = caps.readable();
        self.access = qs(match self.level {
            Some(level) if level != Level::Full => level.as_str(),
            _ => "",
        });
        let mut list = QVariantList::default();
        for f in &self.flags {
            list.push(QVariant::from(qs(f)));
        }
        self.capabilities = list;
        self.stateChanged();
        let selected = self.state.selection_len().to_i32();
        let folders = self.state.selected_folders().to_i32();
        if selected != self.selectedCount || folders != self.selectedFolders {
            self.selectedCount = selected;
            self.selectedFolders = folders;
            self.selectionChanged();
        }
    }

    fn entry_uri(&self, e: &Entry) -> Option<Uri> {
        self.dir.as_ref()?.join(&e.name).ok()
    }

    fn name_of(&self, uri: &QString) -> Option<Vec<u8>> {
        let u = Uri::parse(&uri.to_string()).ok()?;
        (u.parent().as_ref() == self.dir.as_ref()).then(|| u.name().map(<[u8]>::to_vec))?
    }

    fn thumb_source(&self, e: &Entry) -> ThumbSource {
        match &self.thumb_settings {
            Some(settings) if self.state.thumbnails_enabled() => {
                thumbnail_source(e, self.local_dir.is_some(), self.prefs.thumbnails, settings)
            }
            _ => ThumbSource::Icon,
        }
    }

    fn thumbnail_source(&self, e: &Entry) -> String {
        let address = match self.thumb_source(e) {
            ThumbSource::Icon | ThumbSource::Text => None,
            ThumbSource::System => self
                .local_dir
                .as_ref()
                .map(|dir| file_url(&dir.join(OsStr::from_bytes(&e.name)))),
            ThumbSource::App => self.entry_uri(e).map(|u| app_thumbnail_url(&u)),
        };
        address.map_or_else(String::new, |a| Stamp::of(e).on(a))
    }

    fn preview_stamp(e: &Entry) -> PreviewStamp {
        PreviewStamp {
            modified: e.modified_ms(),
            size: e.size,
        }
    }

    fn preview_of(&self, e: &Entry) -> &str {
        if self.thumb_source(e) != ThumbSource::Text {
            return "";
        }
        self.previews
            .get(&e.name)
            .filter(|slot| slot.stamp == Self::preview_stamp(e))
            .and_then(|slot| slot.text.as_deref())
            .unwrap_or("")
    }

    fn stamp_of(&self, e: &Entry) -> CountStamp {
        CountStamp {
            modified: e.modified_ms(),
            show_hidden: self.prefs.show_hidden,
        }
    }

    fn count_of(&self, e: &Entry) -> Option<FolderCount> {
        let slot = self.counts.get(&e.name)?;
        if slot.stamp == self.stamp_of(e) {
            slot.result
        } else {
            None
        }
    }

    fn role_value(&self, e: &Entry, role: usize) -> QVariant {
        let time = |t: Option<i64>| QVariant::from(t.unwrap_or(-1).to_f64());
        match role {
            0 => qs(&e.display_name()).into(),
            1 => e.name_is_lossy().into(),
            2 => qs(&self.entry_uri(e).map(|u| u.to_string()).unwrap_or_default()).into(),
            3 => e.is_dir().into(),
            4 => e.is_symlink().into(),
            5 => QVariant::from(if e.is_dir() {
                -1.0
            } else {
                e.size.map_or(-1.0, Num::to_f64)
            }),
            6 => time(e.modified_ms()),
            7 => time(e.created.map(system_time_to_ms)),
            8 => QVariant::from(e.mode.map_or(-1.0, f64::from)),
            9 => qs(e.owner.as_deref().unwrap_or("")).into(),
            10 => qs(e.group.as_deref().unwrap_or("")).into(),
            11 => e.is_hidden().into(),
            12 => e.flags.contains(EntryFlags::READONLY).into(),
            13 => qs(&mime::mime_of(e).unwrap_or_default()).into(),
            14 | 15 => qs(mime::category_of(e).icon_name()).into(),
            16 => qs(&self.thumbnail_source(e)).into(),
            17 => self.state.is_selected(&e.name).into(),
            18 => qs(self.transfer_states.get(&e.name).map_or("", String::as_str)).into(),
            19 => e.flags.contains(EntryFlags::NOT_ACCESSIBLE).into(),
            20 => self.count_of(e).map_or(-1, |c| count_role(c.shown)).into(),
            21 => self.count_of(e).is_some_and(|c| c.capped).into(),
            22 => (self.thumb_source(e) == ThumbSource::Text).into(),
            23 => qs(self.preview_of(e)).into(),
            24 => thumb_monospace(&e.name).into(),
            25 => qs(type_icon(&e.name)).into(),
            _ => QVariant::default(),
        }
    }

    fn apply_prefs_state(&mut self) {
        let p = self.prefs;
        self.sortKey = qs(p.sort.as_str());
        self.descending = p.descending;
        self.foldersFirst = p.folders_first;
        self.showHidden = p.show_hidden;
        let mode = if self.suggestGrid {
            ViewMode::Grid
        } else {
            p.view_mode
        };
        self.viewMode = qs(mode.as_str());
        self.thumbnails = p.thumbnails;
        self.filter.show_hidden = p.show_hidden;
        self.prefsChanged();
    }

    fn setViewPrefs(&mut self, prefs_json: QString) -> bool {
        if self.dir.is_none() {
            return false;
        }
        let Some(map) = from_json::<serde_json::Map<String, serde_json::Value>>(&prefs_json.to_string())
        else {
            return false;
        };
        let mut p = self.prefs;
        if let Some(k) = map
            .get("sortKey")
            .and_then(|v| v.as_str())
            .and_then(SortKey::parse)
        {
            p.sort = k;
        }
        let flag = |key: &str, slot: &mut bool| {
            if let Some(b) = map.get(key).and_then(serde_json::Value::as_bool) {
                *slot = b;
            }
        };
        flag("descending", &mut p.descending);
        flag("foldersFirst", &mut p.folders_first);
        flag("showHidden", &mut p.show_hidden);
        flag("thumbnails", &mut p.thumbnails);
        if let Some(m) = map
            .get("viewMode")
            .and_then(|v| v.as_str())
            .and_then(ViewMode::parse)
        {
            p.view_mode = m;
            self.view_chosen();
        }
        self.show_prefs(p);
        true
    }

    fn follow_settings(&mut self) {
        let Some(core) = core() else { return };
        let global = core.view_prefs();
        let thumbs = Some(ThumbSettings::new(&core.settings()));
        if global == self.global && thumbs == self.thumb_settings {
            return;
        }
        if global.view_mode != self.global.view_mode {
            self.view_chosen();
        }
        let prefs = self.prefs.follow(self.global, global);
        self.global = global;
        self.thumb_settings = thumbs;
        self.show_prefs(prefs);
    }

    fn view_chosen(&mut self) {
        self.prefs_set = true;
        self.suggestGrid = false;
    }

    fn show_prefs(&mut self, p: ViewPrefs) {
        self.prefs = p;
        self.apply_prefs_state();
        let mut changes = self.state.set_sort(self.prefs.sort_options());
        changes.extend(self.state.set_filter(self.filter.clone()));
        self.apply(changes);
        self.reload_roles();
        self.publish();
    }

    fn reload_roles(&mut self) {
        if self.shown == 0 {
            return;
        }
        let (first, last) = (
            self.row_index(0),
            self.row_index(self.shown.to_i32().saturating_sub(1)),
        );
        self.data_changed(first, last);
    }

    fn set_filter_text(&mut self, text: QString) {
        self.filterText = text;
        self.filter.set_text(&self.filterText.to_string());
        self.refilter();
    }

    fn refilter(&mut self) {
        let changes = self.state.set_filter(self.filter.clone());
        self.apply(changes);
        self.filterChanged();
        self.publish();
    }

    fn select(&mut self, uri: QString) {
        if let Some(name) = self.name_of(&uri) {
            let changes = self.state.select(&name);
            self.apply_roles(changes, &["selected"]);
            self.publish();
        }
    }

    fn toggle(&mut self, uri: QString) {
        if let Some(name) = self.name_of(&uri) {
            let changes = self.state.toggle(&name);
            self.apply_roles(changes, &["selected"]);
            self.publish();
        }
    }

    fn selectAll(&mut self) {
        let changes = self.state.select_all();
        self.apply_roles(changes, &["selected"]);
        self.publish();
    }

    fn clearSelection(&mut self) {
        let changes = self.state.clear_selection();
        self.apply_roles(changes, &["selected"]);
        self.publish();
    }

    fn selectedUris(&self) -> QVariantList {
        let mut out = QVariantList::default();
        let Some(dir) = &self.dir else { return out };
        for name in self.state.selected_names() {
            if let Ok(u) = dir.join(&name) {
                out.push(QVariant::from(qs(&u.to_string())));
            }
        }
        out
    }

    fn indexOf(&self, uri: QString) -> i32 {
        self.name_of(&uri)
            .and_then(|n| self.state.index_of(&n))
            .map_or(-1, Num::to_i32)
    }

    fn uriAt(&self, index: i32) -> QString {
        usize::try_from(index)
            .ok()
            .filter(|&i| i < self.shown)
            .and_then(|i| self.state.entry_at(i))
            .and_then(|e| self.entry_uri(e))
            .map_or_else(QString::default, |u| qs(&u.to_string()))
    }

    fn hasCapability(&self, flag: QString) -> bool {
        let flag = flag.to_string();
        self.flags.contains(&flag)
    }

    fn nameKind(&self, name: QString) -> QString {
        qs(kind_of(self.state.entry_named(name.to_string().as_bytes())))
    }

    fn kindOf(&self, uri: QString) -> QString {
        let name = self.name_of(&uri).unwrap_or_default();
        qs(kind_of(self.state.entry_named(&name)))
    }

    fn shareType(&self, uris_json: QString) -> QString {
        let uris: Vec<String> = from_json(&uris_json.to_string()).unwrap_or_default();
        let types: Vec<Option<String>> = uris
            .iter()
            .map(|u| {
                self.name_of(&qs(u))
                    .and_then(|name| self.state.entry_named(&name))
                    .and_then(mime::mime_of)
            })
            .collect();
        qs(&mime::share_type(types.iter().map(Option::as_deref)))
    }

    fn requestCount(&mut self, uri: QString) {
        let (Some(core), Some(name)) = (core(), self.name_of(&uri)) else {
            return;
        };
        let Some(entry) = self.state.entry_named(&name) else {
            return;
        };
        if !self.folderCounts || !entry.is_dir() || entry.flags.contains(EntryFlags::NOT_ACCESSIBLE) {
            return;
        }
        let stamp = self.stamp_of(entry);
        if self.counts.get(&name).is_some_and(|slot| slot.stamp == stamp) {
            return;
        }
        let Some(folder) = self.entry_uri(entry) else {
            return;
        };
        self.counts
            .insert(name.clone(), CountSlot { stamp, result: None });
        let me = QPointer::from(&*self);
        let generation = self.generation;
        spawn_then(
            async move { core.count_folder(&folder, stamp.show_hidden).await },
            move |result| {
                if let Some(m) = me.as_pinned() {
                    m.borrow_mut().counted(generation, &name, stamp, result);
                }
            },
        );
    }

    fn counted(&mut self, generation: u64, name: &[u8], stamp: CountStamp, result: Option<FolderCount>) {
        if generation != self.generation {
            return;
        }
        let Some(slot) = self.counts.get_mut(name).filter(|slot| slot.stamp == stamp) else {
            return;
        };
        slot.result = result;
        if let Some(i) = self.state.index_of(name) {
            self.rows_changed(Some((i, i)), &["itemCount", "itemCountCapped"]);
        }
    }

    fn requestPreview(&mut self, uri: QString) {
        let Some(name) = self.name_of(&uri) else {
            return;
        };
        let Some(entry) = self.state.entry_named(&name) else {
            return;
        };
        if self.thumb_source(entry) != ThumbSource::Text {
            return;
        }
        let stamp = Self::preview_stamp(entry);
        if self.previews.get(&name).is_some_and(|slot| slot.stamp == stamp) {
            return;
        }
        let Some(file) = self.entry_uri(entry) else {
            return;
        };
        let me = QPointer::from(&*self);
        let file_name = name.clone();
        let asked = TextAsk::of(file, move |id, text| {
            if let Some(m) = me.as_pinned() {
                m.borrow_mut().previewed(id, &file_name, text);
            }
        });
        if asked.is_some() {
            let text = None;
            self.previews.insert(name, PreviewSlot { stamp, asked, text });
        }
    }

    fn previewed(&mut self, id: u64, name: &[u8], text: Option<String>) {
        let Some(slot) = self
            .previews
            .get_mut(name)
            .filter(|slot| slot.asked.as_ref().is_some_and(|asked| asked.is(id)))
        else {
            return;
        };
        slot.asked = None;
        slot.text = text;
        if let Some(i) = self.state.index_of(name) {
            self.rows_changed(Some((i, i)), &["textPreview"]);
        }
    }

    fn cancelPreview(&mut self, uri: QString) {
        let Some(name) = self.name_of(&uri) else { return };
        if self.previews.get(&name).is_some_and(|slot| slot.asked.is_some()) {
            self.previews.remove(&name);
        }
    }

    fn setTransferState(&mut self, uri: QString, state: QString) {
        let Some(name) = self.name_of(&uri) else { return };
        let state = state.to_string();
        if state.is_empty() {
            self.transfer_states.remove(&name);
        } else {
            self.transfer_states.insert(name.clone(), state);
        }
        if let Some(i) = self.state.index_of(&name) {
            self.rows_changed(Some((i, i)), &["transferState"]);
        }
    }

    fn rename(&mut self, uri: QString, name: QString) {
        let (Some(core), Ok(u)) = (core(), Uri::parse(&uri.to_string())) else {
            return;
        };
        let me = QPointer::from(&*self);
        let new_name = name.to_string();
        spawn_then(
            async move { core.rename(&u, new_name.as_bytes()).await },
            move |res| {
                let Some(m) = me.as_pinned() else { return };
                let mut m = m.borrow_mut();
                match res {
                    Ok(new) => {
                        m.renamed(uri, qs(&new.to_string()));
                        m.refresh();
                    }
                    Err(e) => m.renameFailed(uri, qs(e.kind.name()), qs(&e.message)),
                }
            },
        );
    }

    fn createFolder(&mut self, name: QString) {
        let (Some(core), Some(dir)) = (core(), self.dir.clone()) else {
            return;
        };
        let me = QPointer::from(&*self);
        let new_name = name.to_string();
        spawn_then(
            async move { core.make_folder(&dir, new_name.as_bytes()).await },
            move |res| {
                let Some(m) = me.as_pinned() else { return };
                let mut m = m.borrow_mut();
                match res {
                    Ok(new) => {
                        m.created(qs(&new.to_string()));
                        m.refresh();
                    }
                    Err(e) => m.createFailed(qs(e.kind.name()), qs(&e.message)),
                }
            },
        );
    }
}

fn count_role(shown: usize) -> i32 {
    i32::try_from(shown).unwrap_or(i32::MAX)
}

fn kind_of(entry: Option<&Entry>) -> &'static str {
    match entry {
        Some(e) if e.is_dir() => "folder",
        Some(_) => "file",
        None => "",
    }
}

impl QAbstractListModel for DirectoryModel {
    fn row_count(&self) -> i32 {
        self.shown.to_i32()
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let (Ok(row), Ok(r)) = (
            usize::try_from(index.row()),
            usize::try_from(role.saturating_sub(ROLE_BASE)),
        ) else {
            return QVariant::default();
        };
        match self.state.entry_at(row) {
            Some(e) => self.role_value(e, r),
            None => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        ROLES
            .iter()
            .enumerate()
            .map(|(i, n)| (ROLE_BASE.saturating_add(i.to_i32()), QByteArray::from(*n)))
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::float_cmp)]
mod tests {
    use super::*;
    use lautta_core::entry::Kind;

    fn text_of<'a>(m: &'a DirectoryModel, name: &[u8]) -> Option<(bool, Option<&'a str>)> {
        m.previews
            .get(name)
            .map(|slot| (slot.asked.is_some(), slot.text.as_deref()))
    }

    #[test]
    fn a_text_thumbnail_counts_only_for_the_request_still_pending() {
        own_process!();
        let mut m = DirectoryModel::default();
        let stamp = PreviewStamp {
            modified: Some(1),
            size: Some(3),
        };
        m.previews.insert(
            b"a.txt".to_vec(),
            PreviewSlot {
                stamp,
                asked: Some(TextAsk::unanswered(2)),
                text: None,
            },
        );
        m.previewed(1, b"a.txt", Some("old".into()));
        assert_eq!(
            text_of(&m, b"a.txt"),
            Some((true, None)),
            "a cancelled request's answer is dropped"
        );
        m.previewed(2, b"a.txt", Some("hei".into()));
        assert_eq!(text_of(&m, b"a.txt"), Some((false, Some("hei"))));
        m.previewed(2, b"a.txt", None);
        assert_eq!(text_of(&m, b"a.txt"), Some((false, Some("hei"))), "answered once");
        m.previewed(3, b"b.txt", Some("b".into()));
        assert_eq!(text_of(&m, b"b.txt"), None, "never asked for");
    }

    #[test]
    fn an_aborted_listing_does_not_end_the_one_after_it() {
        own_process!();
        let mut m = DirectoryModel::default();
        let aborted = m.next_listing();
        let current = m.next_listing();
        m.loading = true;
        m.pending = Some(Vec::new());
        m.on_event(m.generation, aborted, ListEvent::Done(Ok(())));
        assert!(m.loading && m.pending.is_some(), "old listing's Done dropped");
        m.on_event(m.generation, current, ListEvent::Done(Ok(())));
        assert!(
            !m.loading && m.pending.is_none(),
            "current listing's Done ends it"
        );
    }

    fn lost() -> ListEvent {
        ListEvent::Done(Err(Error::new(ErrorKind::ConnectionLost, "gone")))
    }

    fn now() -> f64 {
        system_time_to_ms(std::time::SystemTime::now()).to_f64()
    }

    fn opened() -> DirectoryModel {
        DirectoryModel {
            cachedAt: -1.0,
            ..DirectoryModel::default()
        }
    }

    fn on_server() -> DirectoryModel {
        DirectoryModel {
            dir: Uri::parse("lautta://nv-account:1/").ok(),
            ..opened()
        }
    }

    fn refused() -> ListEvent {
        ListEvent::Done(Err(Error::new(
            ErrorKind::ConnectionLost,
            "reconnecting to the bridge",
        )))
    }

    #[test]
    fn a_listing_refused_while_the_bridge_reconnects_lists_again_once_it_is_ready() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_event(m.generation, first, refused());
        assert!(!m.loading, "refused listing ends");
        m.on_bridge_ready();
        assert!(m.loading, "bridge ready: folder lists again");
    }

    #[test]
    fn a_listing_refused_before_the_bridge_was_ready_lists_again_when_the_news_of_ready_came_first() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_bridge_ready();
        assert!(m.loading, "still the first listing");
        m.on_event(m.generation, first, refused());
        assert!(
            m.loading,
            "bridge ready since the listing began: lists again at once"
        );
    }

    #[test]
    fn a_listing_cut_by_a_lost_bridge_waits_for_the_next_ready() {
        own_process!();
        let mut m = on_server();
        m.on_bridge_ready();
        let first = relist(&mut m);
        m.on_event(m.generation, first, lost());
        assert!(!m.loading, "bridge not back yet: no listing");
        m.on_bridge_ready();
        assert!(m.loading, "bridge back: lists again");
        let again = relist(&mut m);
        m.on_event(m.generation, again, lost());
        assert!(!m.loading, "lost again: waits, no loop");
        m.on_bridge_ready();
        assert!(m.loading, "and lists once the bridge is back");
    }

    #[test]
    fn a_listing_that_fails_for_another_reason_is_not_listed_again_when_the_bridge_is_ready() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_event(
            m.generation,
            first,
            ListEvent::Done(Err(Error::new(ErrorKind::PermissionDenied, "no"))),
        );
        m.on_bridge_ready();
        assert!(!m.loading);
    }

    #[test]
    fn a_folder_listed_since_is_not_listed_again_when_the_bridge_is_ready() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_event(m.generation, first, refused());
        let again = relist(&mut m);
        m.on_event(m.generation, again, ListEvent::Done(Ok(())));
        m.on_bridge_ready();
        assert!(!m.loading);
    }

    fn timed_out() -> ListEvent {
        ListEvent::Done(Err(Error::new(ErrorKind::TimedOut, "no answer")))
    }

    #[test]
    fn a_folder_that_could_not_reach_its_server_lists_again_once_the_network_is_back() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_event(m.generation, first, timed_out());
        assert!(!m.loading, "timed out: listing ends");
        m.list_again_if_unreachable();
        assert!(m.loading, "network back: lists again");
        let again = relist(&mut m);
        m.on_event(m.generation, again, ListEvent::Done(Ok(())));
        m.list_again_if_unreachable();
        assert!(!m.loading, "listed since: network news changes nothing");
    }

    #[test]
    fn a_folder_that_could_not_reach_its_server_lists_again_once_its_server_turns_connected() {
        own_process!();
        let mut m = on_server();
        m.connection = ConnectionState::Connected;
        let first = relist(&mut m);
        m.on_event(m.generation, first, timed_out());
        m.follow_connection(ConnectionState::Connected);
        assert!(!m.loading, "still connected: no news, no listing");
        m.follow_connection(ConnectionState::Failed("Timeout".into()));
        assert!(!m.loading, "failed: nothing to list yet");
        m.follow_connection(ConnectionState::Connecting);
        assert!(!m.loading);
        m.follow_connection(ConnectionState::Connected);
        assert!(m.loading, "connected again: lists again");
    }

    #[test]
    fn a_folder_that_failed_for_another_reason_is_not_listed_again_when_its_server_connects() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_event(
            m.generation,
            first,
            ListEvent::Done(Err(Error::new(ErrorKind::PermissionDenied, "no"))),
        );
        m.follow_connection(ConnectionState::Connected);
        assert!(!m.loading, "connected");
        m.list_again_if_unreachable();
        assert!(!m.loading, "network back");
    }

    #[test]
    fn a_folder_still_listing_is_not_listed_twice_when_its_server_connects() {
        own_process!();
        let mut m = on_server();
        let first = relist(&mut m);
        m.on_event(m.generation, first, timed_out());
        let again = relist(&mut m);
        m.on_event(
            m.generation,
            again,
            ListEvent::Batch(vec![Entry::new(b"a.jpg", Kind::File)]),
        );
        m.follow_connection(ConnectionState::Connected);
        assert_eq!(
            m.pending.as_ref().map(Vec::len),
            Some(1),
            "the running listing goes on with the rows it has"
        );
    }

    fn listed_in(m: &mut DirectoryModel, took: std::time::Duration) {
        let listing = relist(m);
        m.listing_started = std::time::Instant::now().checked_sub(took);
        m.on_event(m.generation, listing, ListEvent::Done(Ok(())));
        assert!(!m.loading);
    }

    #[test]
    fn a_change_after_a_quick_listing_lists_again_at_once() {
        own_process!();
        let mut m = on_server();
        listed_in(&mut m, std::time::Duration::ZERO);
        m.on_watch(m.generation);
        assert!(m.loading && m.refresh_queued.is_none());
    }

    #[test]
    fn a_change_soon_after_a_slow_listing_waits_three_times_as_long_as_that_listing_took() {
        own_process!();
        let mut m = on_server();
        listed_in(&mut m, std::time::Duration::from_mins(1));
        let wait = m.quiet_until.map(|t| t - std::time::Instant::now());
        assert!(
            wait.is_some_and(
                |w| w > std::time::Duration::from_secs(179) && w < std::time::Duration::from_secs(181)
            ),
            "{wait:?}"
        );
        m.on_watch(m.generation);
        m.on_watch(m.generation);
        assert!(!m.loading, "no listing while the folder rests");
        assert_eq!(m.refresh_queued, Some(m.generation), "one listing queued");
        m.quiet_over(m.generation + 1);
        assert!(!m.loading, "an older folder's wait ends nothing");
        assert_eq!(
            m.refresh_queued,
            Some(m.generation),
            "and leaves the queued listing"
        );
        m.quiet_until = Some(std::time::Instant::now());
        m.quiet_over(m.generation);
        assert!(
            m.loading && m.refresh_queued.is_none(),
            "the rest is over: list again"
        );
    }

    #[test]
    fn changes_during_a_slow_listing_wait_for_the_rest_after_it() {
        own_process!();
        let mut m = on_server();
        let listing = relist(&mut m);
        m.listing_started = std::time::Instant::now().checked_sub(std::time::Duration::from_mins(1));
        m.on_watch(m.generation);
        m.on_event(m.generation, listing, ListEvent::Done(Ok(())));
        assert!(!m.loading && !m.dirty);
        assert_eq!(m.refresh_queued, Some(m.generation));
    }

    #[test]
    fn opening_another_folder_forgets_the_rest() {
        own_process!();
        let mut m = on_server();
        listed_in(&mut m, std::time::Duration::from_mins(1));
        m.stop_tasks();
        assert!(m.quiet_until.is_none());
    }

    fn relist(m: &mut DirectoryModel) -> u64 {
        m.loading = true;
        m.pending = Some(Vec::new());
        m.next_listing()
    }

    #[test]
    fn a_folder_relisted_while_its_server_is_gone_says_when_its_rows_were_listed() {
        own_process!();
        let mut m = opened();
        let first = m.next_listing();
        m.loading = true;
        m.on_event(
            m.generation,
            first,
            ListEvent::Batch(vec![Entry::new(b"a.jpg", Kind::File)]),
        );
        let before = now();
        m.on_event(m.generation, first, ListEvent::Done(Ok(())));
        let listed = m.cachedAt;
        assert!(before <= listed && listed <= now(), "listing time {listed}");
        let again = relist(&mut m);
        m.on_event(m.generation, again, lost());
        assert!(m.offline, "rows stay, page offline");
        assert_eq!(m.cachedAt, listed, "time of the rows shown");
    }

    #[test]
    fn a_listing_cut_short_shows_its_error_not_offline() {
        own_process!();
        let mut m = opened();
        let first = m.next_listing();
        m.loading = true;
        m.on_event(
            m.generation,
            first,
            ListEvent::Batch(vec![Entry::new(b"a.jpg", Kind::File)]),
        );
        m.on_event(m.generation, first, lost());
        assert_eq!(m.count, 1);
        assert!(
            !m.offline && m.cachedAt < 0.0,
            "rows without a time are no stored copy"
        );
        assert_eq!(m.errorKind.to_string(), "ConnectionLost");
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn a_folder_of_an_offline_server_is_offline_once_its_stored_copy_shows() {
        own_process!();
        let mut m = opened();
        m.location_offline = true;
        let first = relist(&mut m);
        let copy = vec![Entry::new(b"a.jpg", Kind::File)];
        m.on_event(
            m.generation,
            first,
            ListEvent::Cached {
                entries: copy,
                fetched_ms: 1_700_000_000_000,
            },
        );
        assert!(
            m.offline && m.cachedAt == 1_700_000_000_000.0,
            "stored copy with its time"
        );
        m.on_event(m.generation, first, lost());
        assert!(
            m.offline && m.cachedAt == 1_700_000_000_000.0,
            "still the stored copy"
        );

        let mut online = opened();
        let first = relist(&mut online);
        let copy = vec![Entry::new(b"a.jpg", Kind::File)];
        online.on_event(
            online.generation,
            first,
            ListEvent::Cached {
                entries: copy,
                fetched_ms: 1,
            },
        );
        assert!(
            !online.offline,
            "server online: stored copy shows until fresh rows come"
        );
    }

    fn shown_roles(m: &DirectoryModel, e: &Entry, roles: &[usize]) -> Vec<String> {
        roles
            .iter()
            .map(|r| m.role_value(e, *r).to_qstring().to_string())
            .collect()
    }

    #[test]
    fn rows_show_each_detail_of_an_entry_or_none() {
        own_process!();
        let m = DirectoryModel::default();
        let at = |s: u64| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
        let mut rich = Entry::new(b".r\xff.txt", Kind::Symlink);
        rich.size = Some(5);
        rich.modified = at(2);
        rich.created = at(3);
        rich.mode = Some(0o644);
        rich.owner = Some("me".into());
        rich.group = Some("staff".into());
        rich.flags |= EntryFlags::READONLY | EntryFlags::NOT_ACCESSIBLE;
        let roles = [1, 4, 5, 6, 7, 8, 9, 10, 11, 12, 19, 20];
        assert_eq!(
            shown_roles(&m, &rich, &roles),
            ["true", "true", "5", "2000", "3000", "420", "me", "staff", "true", "true", "true", "-1"]
        );
        let file = Entry::new(b"f", Kind::File);
        assert_eq!(
            shown_roles(&m, &file, &roles),
            ["false", "false", "-1", "-1", "-1", "-1", "", "", "false", "false", "false", "-1"]
        );
        let mut dir = Entry::new(b"d", Kind::Dir);
        dir.size = Some(4096);
        assert_eq!(shown_roles(&m, &dir, &[4, 5]), ["false", "-1"]);
    }

    fn endless(m: &mut DirectoryModel, for_a_while: bool) -> AbortHandle {
        relist(m);
        let task = runtime::handle()
            .spawn(std::future::pending::<()>())
            .abort_handle();
        let mut running = Running::new(task.clone());
        if for_a_while {
            running.until = std::time::Instant::now();
        }
        m.task = Some(running);
        task
    }

    fn stopped(what: &str, task: &AbortHandle) {
        crate::wait::eventually_blocking(what, || {
            process_events();
            task.is_finished()
        });
    }

    const FAR_OFF: std::time::Duration = std::time::Duration::from_hours(1);

    #[test]
    fn a_listing_nobody_sees_rests_until_its_end() {
        own_process!();
        let mut m = on_server();
        endless(&mut m, false);
        let mut running = m.task.take().unwrap();
        running.until = std::time::Instant::now() + FAR_OFF;
        let rest = running.rest();
        assert!(rest > FAR_OFF / 2 && rest <= FAR_OFF, "{rest:?}");
        running.until = std::time::Instant::now();
        assert!(running.rest().is_zero());
    }

    #[test]
    fn leaving_a_folder_stops_a_listing_that_has_run_for_a_while() {
        own_process!();
        qt_app();
        let mut m = on_server();
        let task = endless(&mut m, true);
        drop(m);
        stopped("the listing nobody sees", &task);
    }

    #[test]
    fn leaving_a_folder_soon_stops_its_listing_after_a_moment() {
        own_process!();
        qt_app();
        let mut m = on_server();
        let task = endless(&mut m, false);
        drop(m);
        assert!(!task.is_finished(), "a short listing may still end by itself");
        stopped("the listing nobody sees", &task);
    }

    fn covered(for_a_while: bool) -> (QObjectBox<DirectoryModel>, AbortHandle) {
        let boxed = QObjectBox::new(on_server());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let task = endless(&mut pinned.borrow_mut(), for_a_while);
        pinned.borrow_mut().makeWay();
        (boxed, task)
    }

    #[test]
    fn a_folder_under_another_stops_listing_and_lists_again_on_return() {
        own_process!();
        qt_app();
        let (boxed, task) = covered(true);
        stopped("the covered listing", &task);
        assert!(!boxed.pinned().borrow().loading);
        boxed.pinned().borrow_mut().revisit();
        assert!(boxed.pinned().borrow().loading, "lists again on return");
    }

    #[test]
    fn a_folder_cut_short_shows_the_rest_as_it_arrives_on_return() {
        own_process!();
        qt_app();
        let (boxed, task) = covered(true);
        let pinned = boxed.pinned();
        let mut m = pinned.borrow_mut();
        m.pending = None;
        live_batch(&mut m, photos(1));
        drop(m);
        stopped("the covered listing", &task);
        let mut m = pinned.borrow_mut();
        let again = relist(&mut m);
        let generation = m.generation;
        m.on_event(generation, again, ListEvent::Batch(photos(3)));
        assert_eq!(m.count, 3, "shown before the listing is done");
        m.on_event(generation, again, ListEvent::Batch(photos(2)));
        m.on_event(generation, again, ListEvent::Done(Ok(())));
        assert_eq!(m.count, 3);
        let later = relist(&mut m);
        m.on_event(generation, later, ListEvent::Batch(photos(5)));
        assert_eq!(m.count, 3, "a refresh replaces the rows in one go");
        m.on_event(generation, later, ListEvent::Done(Ok(())));
        assert_eq!(m.count, 5);
    }

    #[test]
    fn a_folder_shown_again_at_once_is_not_stopped() {
        own_process!();
        qt_app();
        let (boxed, task) = covered(true);
        boxed.pinned().borrow_mut().revisit();
        assert!(boxed.pinned().borrow().task.is_some(), "the same listing goes on");
        let listing = boxed.pinned().borrow().listing;
        boxed.pinned().borrow_mut().make_way(listing);
        assert!(boxed.pinned().borrow().loading && !task.is_finished());
    }

    #[test]
    fn an_archive_shown_again_is_not_listed_again() {
        own_process!();
        let mut m = on_server();
        m.archive = true;
        m.revisit();
        assert!(!m.loading);
    }

    #[test]
    fn only_a_running_listing_on_a_server_stops_under_another_folder() {
        own_process!();
        let mut m = on_server();
        relist(&mut m);
        assert!(m.stops_unseen());
        m.archive = true;
        assert!(!m.stops_unseen());
        m.archive = false;
        m.loading = false;
        assert!(!m.stops_unseen(), "nothing to stop");
    }

    #[test]
    fn stopping_a_listing_ends_it_at_once() {
        own_process!();
        let mut m = on_server();
        let task = endless(&mut m, false);
        m.task.as_mut().unwrap().until = std::time::Instant::now() + FAR_OFF;
        m.stopLoading();
        assert!(!m.loading && m.pending.is_none());
        stopped("the stopped listing", &task);
    }

    fn photos(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| Entry::new(format!("p{i}.jpg").as_bytes(), Kind::File))
            .collect()
    }

    fn live_batch(m: &mut DirectoryModel, batch: Vec<Entry>) {
        let listing = m.listing;
        m.on_event(m.generation, listing, ListEvent::Batch(batch));
    }

    #[test]
    fn a_folder_of_photos_suggests_the_grid() {
        own_process!();
        let mut m = opened();
        live_batch(&mut m, photos(SUGGEST_SAMPLE));
        assert!(m.suggestGrid);
        assert_eq!(m.viewMode.to_string(), "grid");
    }

    #[test]
    fn a_few_photos_arriving_live_suggest_nothing_yet() {
        own_process!();
        let mut m = opened();
        live_batch(&mut m, photos(SUGGEST_SAMPLE - 1));
        assert!(!m.suggestGrid);
    }

    #[test]
    fn a_view_the_user_chose_is_never_overruled() {
        own_process!();
        let mut m = opened();
        m.prefs_set = true;
        live_batch(&mut m, photos(SUGGEST_SAMPLE));
        assert!(!m.suggestGrid);

        let mut grid = opened();
        grid.prefs.view_mode = ViewMode::Grid;
        live_batch(&mut grid, photos(SUGGEST_SAMPLE));
        assert!(!grid.suggestGrid);
    }

    #[test]
    fn a_huge_folder_of_photos_suggests_nothing() {
        own_process!();
        let mut m = opened();
        live_batch(&mut m, photos(lautta_core::listing::LARGE_FOLDER_THRESHOLD + 1));
        assert!(m.state.is_large());
        assert!(!m.suggestGrid);
    }

    #[test]
    fn picking_a_view_drops_the_suggested_grid() {
        own_process!();
        let mut m = on_server();
        live_batch(&mut m, photos(SUGGEST_SAMPLE));
        assert!(m.suggestGrid);
        assert!(m.setViewPrefs(qs(r#"{"viewMode":"list"}"#)));
        assert!(!m.suggestGrid);
        assert_eq!(m.viewMode.to_string(), "list");
        live_batch(&mut m, photos(SUGGEST_SAMPLE));
        assert!(!m.suggestGrid, "not suggested again");
    }

    #[test]
    fn an_unopened_folder_is_reloaded_as_new_and_has_no_listing_time() {
        own_process!();
        let mut m = on_server();
        let listing = m.next_listing();
        let before = m.generation;
        m.uri = qs("not a folder");
        m.load();
        assert_eq!(m.cachedAt, -1.0);
        m.on_event(before, listing, ListEvent::Batch(photos(1)));
        assert_eq!(m.count, 0, "rows of the folder before are dropped");
    }

    fn named(names: impl Iterator<Item = String>) -> Vec<Entry> {
        names.map(|n| Entry::new(n.as_bytes(), Kind::File)).collect()
    }

    #[test]
    fn a_selected_file_that_turns_into_a_folder_counts_as_a_folder() {
        own_process!();
        let mut m = on_server();
        live_batch(&mut m, named(["x".to_owned()].into_iter()));
        m.select(qs("lautta://nv-account:1/x"));
        assert_eq!((m.selectedCount, m.selectedFolders), (1, 0));
        live_batch(&mut m, vec![Entry::new(b"x", Kind::Dir)]);
        assert_eq!((m.selectedCount, m.selectedFolders), (1, 1));
    }

    #[test]
    fn rows_scattered_between_shown_rows_all_show() {
        own_process!();
        let runs = lautta_core::listing::MAX_INSERT_RUNS + 1;
        let mut m = opened();
        live_batch(&mut m, named((0..runs).map(|i| format!("n{:03}.txt", 2 * i))));
        assert_eq!(m.row_count(), runs.to_i32());
        live_batch(&mut m, named((0..runs).map(|i| format!("n{:03}.txt", 2 * i + 1))));
        assert_eq!(m.row_count(), 2 * runs.to_i32());
    }

    #[test]
    fn a_huge_folder_shows_no_thumbnails() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let mut m = DirectoryModel {
            local_dir: Some(home.path().to_path_buf()),
            thumb_settings: Some(ThumbSettings::new(&lautta_core::settings::Settings::default())),
            ..opened()
        };
        let small = Entry::new(b"p0.jpg", Kind::File);
        assert!(
            !m.thumbnail_source(&small).is_empty(),
            "a small folder shows thumbnails"
        );
        live_batch(&mut m, photos(lautta_core::listing::LARGE_FOLDER_THRESHOLD + 1));
        assert_eq!(m.thumbnail_source(&small), "");
    }

    #[test]
    fn a_tile_has_another_address_once_its_file_changed() {
        own_process!();
        let mut server = on_server();
        server.thumb_settings = Some(ThumbSettings::new(&lautta_core::settings::Settings::default()));
        let phone = DirectoryModel {
            local_dir: Some("/p".into()),
            thumb_settings: server.thumb_settings,
            ..opened()
        };
        let mut photo = Entry::new(b"a #1?.jpg", Kind::File);
        photo.size = Some(10);
        photo.modified = Some(lautta_core::entry::ms_to_system_time(5));
        photo.etag = Some(b"e".to_vec());
        assert_eq!(
            server.thumbnail_source(&photo),
            "image://lautta-thumb/lautta://nv-account:1/a%20%231%3F.jpg#5.10.65"
        );
        assert_eq!(
            phone.thumbnail_source(&photo),
            "file:///p/a%20%231%3F.jpg#5.10.65"
        );
        photo.size = Some(11);
        assert_eq!(
            phone.thumbnail_source(&photo),
            "file:///p/a%20%231%3F.jpg#5.11.65"
        );
    }

    fn with_core() -> (tempfile::TempDir, std::sync::Arc<Core>) {
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents", "Downloads", "Pictures"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        let core = runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        (home, core)
    }

    #[test]
    fn a_folder_on_the_phone_is_never_offline() {
        own_process!();
        let (_home, _core) = with_core();
        let mut m = DirectoryModel {
            uri: qs("lautta://user-documents/"),
            ..DirectoryModel::default()
        };
        m.load();
        assert!(!m.location_offline);
        assert!(m.dir.is_some());
    }

    #[test]
    fn a_new_view_mode_in_settings_drops_the_suggested_grid() {
        own_process!();
        let (_home, core) = with_core();
        let mut m = DirectoryModel {
            uri: qs("lautta://user-documents/"),
            ..DirectoryModel::default()
        };
        m.load();
        m.suggestGrid = true;
        let mut settings = core.settings();
        settings.view_mode = "grid".into();
        core.apply_settings(settings);
        m.follow_settings();
        assert!(!m.suggestGrid && m.prefs_set);
    }

    #[test]
    fn a_setting_other_than_the_view_mode_keeps_the_suggested_grid() {
        own_process!();
        let (_home, core) = with_core();
        let mut m = DirectoryModel {
            uri: qs("lautta://user-documents/"),
            ..DirectoryModel::default()
        };
        m.load();
        m.suggestGrid = true;
        let mut settings = core.settings();
        settings.show_hidden = !settings.show_hidden;
        core.apply_settings(settings);
        m.follow_settings();
        assert!(m.suggestGrid && !m.prefs_set);
    }

    fn server_with_texts(
        core: &Core,
        id: &str,
    ) -> std::sync::Arc<lautta_core::provider::memory::MemoryProvider> {
        use lautta_core::locations::Location;
        let provider = std::sync::Arc::new(lautta_core::provider::memory::MemoryProvider::default());
        provider.add_file("/a.txt", b"hello", 1_000);
        core.locations.register(
            Location::remote(
                id,
                LocationKind::Server {
                    provider: "sftp".into(),
                },
                "NAS",
                None,
            ),
            std::sync::Arc::<lautta_core::provider::memory::MemoryProvider>::clone(&provider),
        );
        provider
    }

    fn previewing(core: &Core, id: &str) -> DirectoryModel {
        let mut m = DirectoryModel {
            dir: Uri::parse(&format!("lautta://{id}/")).ok(),
            thumb_settings: Some(ThumbSettings::new(&core.settings())),
            ..opened()
        };
        let mut a = Entry::new(b"a.txt", Kind::File);
        a.size = Some(5);
        let changes = m.state.apply_batch(vec![a]);
        m.apply(changes);
        m
    }

    fn running(core: &Core, id: &str) -> usize {
        core.previews(&runtime::handle()).unwrap().jobs().running(id)
    }

    #[test]
    fn a_text_preview_no_longer_wanted_stops() {
        own_process!();
        let (_home, core) = with_core();
        let provider = server_with_texts(&core, "nv-qt-dir-a");
        let _hold = provider.hold_next("stat", "/a.txt");
        let mut m = previewing(&core, "nv-qt-dir-a");
        m.requestPreview(qs("lautta://nv-qt-dir-a/a.txt"));
        crate::wait::eventually_blocking("preview running", || running(&core, "nv-qt-dir-a") == 1);
        m.cancelPreview(qs("lautta://nv-qt-dir-a/a.txt"));
        crate::wait::eventually_blocking("preview stopped", || running(&core, "nv-qt-dir-a") == 0);
    }

    #[test]
    fn leaving_a_folder_stops_its_text_previews() {
        own_process!();
        let (_home, core) = with_core();
        let provider = server_with_texts(&core, "nv-qt-dir-b");
        let _hold = provider.hold_next("stat", "/a.txt");
        let mut m = previewing(&core, "nv-qt-dir-b");
        m.requestPreview(qs("lautta://nv-qt-dir-b/a.txt"));
        crate::wait::eventually_blocking("preview running", || running(&core, "nv-qt-dir-b") == 1);
        m.uri = qs("lautta://user-documents/");
        m.load();
        crate::wait::eventually_blocking("preview stopped", || running(&core, "nv-qt-dir-b") == 0);
    }

    cpp! {{
        #include <QtCore/QCoreApplication>
        #include <QtCore/QEventLoop>
    }}

    fn qt_app() {
        cpp!(unsafe [] {
            static int count = 1;
            static char arg0[] = "directory";
            static char *args[] = {arg0, nullptr};
            if (QCoreApplication::instance() == nullptr) {
                new QCoreApplication(count, args);
            }
        });
    }

    fn process_events() {
        cpp!(unsafe [] { QCoreApplication::processEvents(QEventLoop::AllEvents, 10); });
    }

    #[test]
    fn a_change_while_the_folder_rests_lists_again_once_the_rest_is_over() {
        own_process!();
        qt_app();
        let boxed = QObjectBox::new(on_server());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        {
            let mut m = pinned.borrow_mut();
            m.quiet_until = Some(std::time::Instant::now() + std::time::Duration::from_millis(50));
            let generation = m.generation;
            m.on_watch(generation);
            assert!(!m.loading, "resting");
        }
        crate::wait::eventually_blocking("listing after the rest", || {
            process_events();
            pinned.borrow().loading
        });
    }
}
