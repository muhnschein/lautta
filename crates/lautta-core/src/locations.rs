// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::bridge::DriveKind;
use crate::entry::cap;
use crate::error::{Error, ErrorKind, Result};
use crate::paths::AppPaths;
use crate::provider::local::{lexical_normalize, new_io_semaphore, LocalProvider};
use crate::provider::{Provider, ProviderResolver};
use crate::uri::{LocationId, Uri};
use crate::volumes::{self, Volume, VolumeEvent, VolumeWatcher, VolumeWords};
use crate::vpath::{display_name, VPath};
use percent_encoding::{percent_encode, AsciiSet, CONTROLS};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{watch, Semaphore};

pub const USER_FOLDERS: [(&str, &str); 7] = [
    ("Documents", "user-documents"),
    ("Downloads", "user-downloads"),
    ("Pictures", "user-pictures"),
    ("Music", "user-music"),
    ("Videos", "user-videos"),
    ("Public", "user-public"),
    ("Playlists", "user-playlists"),
];

pub const ANDROID_FOLDERS: [(&str, &str); 7] = [
    ("Documents", "android-documents"),
    ("Download", "android-download"),
    ("Pictures", "android-pictures"),
    ("DCIM", "android-dcim"),
    ("Music", "android-music"),
    ("Podcasts", "android-podcasts"),
    ("Movies", "android-movies"),
];

const ANDROID_DIR: &str = "android_storage";

pub(crate) const ADDRESS_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

pub(crate) const COPY_SET: &AsciiSet = &ADDRESS_SET.add(b';');

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathToCopy {
    Local(String),
    Server(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationKind {
    UserFolder,
    Android,
    Volume,
    Server { provider: String },
    Archive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocationStatus {
    #[default]
    Ready,
    Connecting,
    Offline,
    NeedsAttention,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionState {
    #[default]
    Unknown,
    Disconnected,
    Connecting,
    Connected,
    Failed(String),
}

impl ConnectionState {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::Disconnected => "disconnected",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Failed(_) => "failed",
        }
    }

    #[must_use]
    pub fn error(&self) -> &str {
        match self {
            Self::Failed(error) => error,
            _ => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub id: LocationId,
    pub kind: LocationKind,
    pub name: String,
    pub local_root: Option<PathBuf>,
    pub url: Option<String>,
    pub address: Option<String>,
    pub attention: Option<String>,
    pub status: LocationStatus,
    pub connection: ConnectionState,
}

impl Location {
    pub fn local(
        id: impl Into<LocationId>,
        kind: LocationKind,
        name: impl Into<String>,
        root: PathBuf,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            name: name.into(),
            local_root: Some(root),
            url: None,
            address: None,
            attention: None,
            status: LocationStatus::Ready,
            connection: ConnectionState::Unknown,
        }
    }

    pub fn remote(
        id: impl Into<LocationId>,
        kind: LocationKind,
        name: impl Into<String>,
        url: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            name: name.into(),
            local_root: None,
            url,
            address: None,
            attention: None,
            status: LocationStatus::Ready,
            connection: ConnectionState::Unknown,
        }
    }

    #[must_use]
    pub fn is_local(&self) -> bool {
        self.local_root.is_some()
    }

    #[must_use]
    pub fn archive_file(&self) -> Option<Uri> {
        let url = self.url.as_deref().filter(|_| self.kind == LocationKind::Archive);
        Uri::parse(url?).ok()
    }
}

#[derive(Clone)]
struct Slot {
    location: Location,
    provider: Arc<dyn Provider>,
}

#[derive(Default)]
struct State {
    user: Vec<Slot>,
    android: Vec<Slot>,
    volumes: Vec<Slot>,
    remote: Vec<Slot>,
    extra: Vec<Slot>,
    gone: BTreeMap<String, String>,
    closed: BTreeMap<String, Location>,
    vols: Vec<Volume>,
    words: VolumeWords,
    drive_labels: BTreeMap<PathBuf, String>,
    folder_names: BTreeMap<String, String>,
}

impl State {
    fn all(&self) -> impl Iterator<Item = &Slot> {
        self.user
            .iter()
            .chain(&self.android)
            .chain(&self.volumes)
            .chain(&self.remote)
            .chain(&self.extra)
    }

    fn find_mut(&mut self, id: &str) -> Option<&mut Slot> {
        self.user
            .iter_mut()
            .chain(self.android.iter_mut())
            .chain(self.volumes.iter_mut())
            .chain(self.remote.iter_mut())
            .chain(self.extra.iter_mut())
            .find(|s| s.location.id == id)
    }
}

struct Inner {
    paths: AppPaths,
    media_root: PathBuf,
    io: Arc<Semaphore>,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
}

#[derive(Clone)]
pub struct LocationRegistry {
    inner: Arc<Inner>,
}

crate::opaque_debug!(LocationRegistry);

impl LocationRegistry {
    pub async fn local_io_idle(&self) {
        let all = u32::try_from(crate::provider::local::IO_PERMITS).unwrap_or(u32::MAX);
        self.inner.io.acquire_many(all).await.ok();
    }

    #[must_use]
    pub fn new(paths: AppPaths) -> Self {
        let media_root = volumes::media_root(&paths);
        Self::with_media_root(paths, media_root)
    }

    #[must_use]
    pub fn with_media_root(paths: AppPaths, media_root: PathBuf) -> Self {
        let (changed, _) = watch::channel(0);
        let reg = Self {
            inner: Arc::new(Inner {
                paths,
                media_root,
                io: new_io_semaphore(),
                state: Mutex::new(State::default()),
                changed,
            }),
        };
        reg.refresh();
        reg
    }

    #[must_use]
    pub fn io_semaphore(&self) -> Arc<Semaphore> {
        Arc::clone(&self.inner.io)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        match self.inner.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn notify(&self) {
        self.inner
            .changed
            .send_modify(|generation| *generation = (*generation).saturating_add(1));
    }

    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.changed.subscribe()
    }

    #[allow(clippy::must_use_candidate)]
    pub fn refresh(&self) -> bool {
        let names = self.state().folder_names.clone();
        let home = &self.inner.paths.home;
        let user = scan_folders(home, &USER_FOLDERS, &LocationKind::UserFolder, &names);
        let android = scan_folders(
            &home.join(ANDROID_DIR),
            &ANDROID_FOLDERS,
            &LocationKind::Android,
            &names,
        );
        let vols = volumes::scan(&self.inner.media_root);
        let mut changed = self.replace_slots(|s| &mut s.user, user);
        changed |= self.replace_slots(|s| &mut s.android, android);
        changed |= self.apply_volumes_inner(vols);
        if changed {
            self.notify();
        }
        changed
    }

    fn local_provider(&self, root: &Path, keeps_trash: bool) -> Arc<dyn Provider> {
        let mut provider = LocalProvider::new(root.to_path_buf()).with_semaphore(Arc::clone(&self.inner.io));
        if keeps_trash {
            provider = provider.with_capability(cap::TRASH);
        }
        Arc::new(provider)
    }

    fn replace_slots(&self, group: fn(&mut State) -> &mut Vec<Slot>, found: Vec<Location>) -> bool {
        let keeps_trash = !matches!(found.first().map(|l| &l.kind), Some(LocationKind::Volume));
        let old: Vec<Slot> = group(&mut self.state()).clone();
        let same =
            |a: &Location, b: &Location| a.id == b.id && a.name == b.name && a.local_root == b.local_root;
        let new: Vec<Slot> = found
            .into_iter()
            .filter_map(|loc| {
                if let Some(slot) = old.iter().find(|s| same(&s.location, &loc)) {
                    return Some(slot.clone());
                }
                let provider = self.local_provider(loc.local_root.as_deref()?, keeps_trash);
                Some(Slot {
                    location: loc,
                    provider,
                })
            })
            .collect();
        let changed =
            old.len() != new.len() || old.iter().zip(&new).any(|(o, n)| !same(&o.location, &n.location));
        *group(&mut self.state()) = new;
        changed
    }

    fn apply_volumes_inner(&self, vols: Vec<Volume>) -> bool {
        let locations = {
            let mut state = self.state();
            let locations = vols
                .iter()
                .map(|v| {
                    let label = state.drive_labels.get(&v.mount_path).cloned();
                    let name = label.unwrap_or_else(|| state.words.name_of(v));
                    Location::local(v.location_id(), LocationKind::Volume, name, v.mount_path.clone())
                })
                .collect();
            state.vols = vols;
            locations
        };
        self.replace_slots(|s| &mut s.volumes, locations)
    }

    #[allow(clippy::must_use_candidate)]
    pub fn refresh_volumes(&self) -> bool {
        let changed = self.apply_volumes_inner(volumes::scan(&self.inner.media_root));
        if changed {
            self.notify();
        }
        changed
    }

    #[allow(clippy::must_use_candidate)]
    pub fn apply_volume_event(&self, event: &VolumeEvent) -> bool {
        let mut current = self.state().vols.clone();
        match event {
            VolumeEvent::Appeared(v) => {
                current.retain(|c| c.id != v.id);
                current.push(v.clone());
            }
            VolumeEvent::Disappeared(v) => current.retain(|c| c.id != v.id),
        }
        let changed = self.apply_volumes_inner(current);
        if changed {
            self.notify();
        }
        changed
    }

    pub fn set_volume_words(&self, words: VolumeWords) {
        let vols = {
            let mut state = self.state();
            state.words = words;
            state.vols.clone()
        };
        if self.apply_volumes_inner(vols) {
            self.notify();
        }
    }

    pub fn set_drive_label(&self, mount_point: &Path, label: String) {
        self.state().drive_labels.insert(mount_point.to_owned(), label);
    }

    pub fn set_drive_labels(&self, labels: BTreeMap<PathBuf, String>) {
        let vols = {
            let mut state = self.state();
            state.drive_labels = labels;
            state.vols.clone()
        };
        if self.apply_volumes_inner(vols) {
            self.notify();
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn set_folder_names(&self, names: BTreeMap<String, String>) {
        let changed = {
            let mut state = self.state();
            let State {
                user,
                android,
                folder_names,
                ..
            } = &mut *state;
            *folder_names = names;
            let mut changed = false;
            for slot in user.iter_mut().chain(android.iter_mut()) {
                let dir = slot
                    .location
                    .local_root
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let name = folder_name(folder_names, &slot.location.id, &dir);
                if slot.location.name != name {
                    slot.location.name = name;
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.notify();
        }
    }

    #[must_use]
    pub fn volume_words(&self) -> VolumeWords {
        self.state().words.clone()
    }

    #[must_use]
    pub fn volume_kind(&self, id: &str) -> Option<DriveKind> {
        self.state()
            .vols
            .iter()
            .find(|v| v.location_id() == id)
            .map(|v| v.kind)
    }

    pub fn watch_volumes(&self) -> Result<VolumeWatcher> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_cause| Error::new(ErrorKind::Internal, "volume watching needs a tokio runtime"))?;
        let (watcher, mut rx) =
            VolumeWatcher::start(self.inner.media_root.clone(), volumes::VOLUME_DEBOUNCE)?;
        self.refresh_volumes();
        let registry = self.clone();
        runtime.spawn(async move {
            while let Some(event) = rx.recv().await {
                registry.apply_volume_event(&event);
            }
        });
        Ok(watcher)
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn set_remote(&self, remote: Vec<(Location, Arc<dyn Provider>)>) {
        let slots: Vec<Slot> = remote
            .into_iter()
            .map(|(location, provider)| Slot { location, provider })
            .collect();
        {
            let mut state = self.state();
            let old = std::mem::replace(&mut state.remote, slots);
            for slot in old {
                state.gone.insert(slot.location.id, slot.location.name);
            }
            let State { remote, gone, .. } = &mut *state;
            for slot in remote.iter() {
                gone.remove(&slot.location.id);
            }
        }
        self.notify();
    }

    #[must_use]
    #[allow(clippy::significant_drop_tightening)]
    pub fn name(&self, id: &str) -> Option<String> {
        let state = self.state();
        let name = state
            .all()
            .find(|s| s.location.id == id)
            .map(|s| s.location.name.clone());
        name.or_else(|| state.gone.get(id).cloned())
            .or_else(|| state.closed.get(id).map(|l| l.name.clone()))
    }

    pub fn register(&self, location: Location, provider: Arc<dyn Provider>) {
        {
            let mut state = self.state();
            state.extra.retain(|s| s.location.id != location.id);
            state.extra.push(Slot { location, provider });
        }
        self.notify();
    }

    #[allow(clippy::must_use_candidate)]
    pub fn unregister(&self, id: &str) -> bool {
        let removed = {
            let mut state = self.state();
            let at = state.extra.iter().position(|s| s.location.id == id);
            let removed = at.map(|at| state.extra.remove(at).location);
            if let Some(location) = removed.as_ref().filter(|l| l.kind == LocationKind::Archive) {
                state.closed.insert(location.id.clone(), location.clone());
                drop(state);
            }
            removed.is_some()
        };
        if removed {
            self.notify();
        }
        removed
    }

    #[must_use]
    pub fn set_status(&self, id: &str, status: LocationStatus, attention: Option<String>) -> bool {
        let changed = {
            let mut state = self.state();
            match state.find_mut(id) {
                Some(slot) if slot.location.status != status || slot.location.attention != attention => {
                    slot.location.status = status;
                    slot.location.attention = attention;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.notify();
        }
        changed
    }

    #[must_use]
    pub fn locations(&self) -> Vec<Location> {
        self.state().all().map(|s| s.location.clone()).collect()
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Location> {
        self.state()
            .all()
            .find(|s| s.location.id == id)
            .map(|s| s.location.clone())
    }

    pub fn display_address(&self, uri: &Uri) -> String {
        let closed = || self.state().closed.get(&uri.location).cloned();
        let Some(loc) = self.get(&uri.location).or_else(closed) else {
            return uri.to_string();
        };
        if let Some(file) = loc.archive_file() {
            let path = file.path.join_path(&uri.path);
            return self.display_address(&Uri::new(file.location, path));
        }
        if local_path_of(&loc, uri).is_some() {
            return std::iter::once(loc.name)
                .chain(uri.path.components().map(display_name))
                .collect::<Vec<_>>()
                .join(" › ");
        }
        match loc.url.as_deref().map(strip_secrets) {
            Some(base) if uri.path.is_root() => base,
            Some(base) => format!(
                "{}/{}",
                base.trim_end_matches('/'),
                percent_encode(uri.path.as_bytes(), ADDRESS_SET)
            ),
            None => uri.to_string(),
        }
    }

    #[must_use]
    pub fn path_to_copy(&self, uri: &Uri) -> Option<PathToCopy> {
        let loc = self.get(&uri.location)?;
        if let Some(path) = local_path_of(&loc, uri) {
            return path.to_str().map(|p| PathToCopy::Local(p.to_owned()));
        }
        let root = loc.address?;
        Some(PathToCopy::Server(format!(
            "{root}/{}",
            percent_encode(uri.path.as_bytes(), COPY_SET)
        )))
    }

    pub fn keeps_trash(&self, location: &str) -> bool {
        self.state()
            .all()
            .find(|s| s.location.id == location)
            .is_some_and(slot_keeps_trash)
    }

    #[must_use]
    pub fn to_local_path(&self, uri: &Uri) -> Option<PathBuf> {
        local_path_of(&self.get(&uri.location)?, uri)
    }

    #[must_use]
    pub fn uri_for_local_path(&self, path: &Path) -> Option<Uri> {
        if !path.is_absolute() {
            return None;
        }
        let path = lexical_normalize(path);
        let best = {
            let state = self.state();
            state
                .all()
                .filter_map(|s| {
                    let root = lexical_normalize(s.location.local_root.as_deref()?);
                    path.starts_with(&root)
                        .then(|| (root.components().count(), s.location.id.clone(), root))
                })
                .max_by_key(|(depth, _, _)| *depth)
        };
        let (_, id, root) = best?;
        let rel = path.strip_prefix(&root).ok()?;
        Some(Uri::new(id, VPath::parse(rel.as_os_str().as_bytes()).ok()?))
    }
}

fn scan_folders(
    base: &Path,
    table: &[(&str, &str)],
    kind: &LocationKind,
    names: &BTreeMap<String, String>,
) -> Vec<Location> {
    table
        .iter()
        .filter_map(|(dir, id)| {
            let root = base.join(dir);
            (std::fs::metadata(&root).is_ok_and(|m| m.is_dir()) && std::fs::read_dir(&root).is_ok())
                .then(|| Location::local(*id, kind.clone(), folder_name(names, id, dir), root))
        })
        .collect()
}

fn folder_name(names: &BTreeMap<String, String>, id: &str, dir: &str) -> String {
    names.get(id).cloned().unwrap_or_else(|| dir.to_owned())
}

fn slot_keeps_trash(slot: &Slot) -> bool {
    slot.location.local_root.is_some() && slot.provider.capabilities().has(cap::TRASH)
}

fn local_path_of(loc: &Location, uri: &Uri) -> Option<PathBuf> {
    let root = loc.local_root.as_ref()?;
    Some(if uri.path.is_root() {
        root.clone()
    } else {
        root.join(OsStr::from_bytes(uri.path.as_bytes()))
    })
}

impl ProviderResolver for LocationRegistry {
    fn provider(&self, location: &str) -> Result<Arc<dyn Provider>> {
        let state = self.state();
        if let Some(slot) = state.all().find(|s| s.location.id == location) {
            return Ok(Arc::clone(&slot.provider));
        }
        Err(match state.gone.get(location) {
            Some(name) => Error::new(ErrorKind::LocationGone, format!("{name} is no longer connected")),
            None => Error::new(ErrorKind::NotFound, format!("unknown location {location}")),
        })
    }
}

pub(crate) fn strip_secrets(url: &str) -> String {
    let cut = url.find(['?', '#']).unwrap_or(url.len());
    let url = url.get(..cut).unwrap_or_default();
    let Some(scheme_end) = url.find("://") else {
        return url.to_owned();
    };
    let (scheme, rest) = url.split_at(scheme_end.saturating_add(3));
    let auth_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(auth_end);
    match authority.rfind('@') {
        Some(at) => {
            let user = authority
                .get(..at)
                .unwrap_or_default()
                .split(':')
                .next()
                .unwrap_or("");
            format!(
                "{scheme}{user}@{}{path}",
                authority.get(at.saturating_add(1)..).unwrap_or_default()
            )
        }
        None => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::{list_all, Lane};
    use crate::sys;
    use std::time::Duration;

    struct Env {
        _dir: tempfile::TempDir,
        home: PathBuf,
        media: PathBuf,
        reg: LocationRegistry,
    }

    fn env_with(dirs: &[&str]) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let media = dir.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        for d in dirs {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        let reg = LocationRegistry::with_media_root(AppPaths::new(&home), media.clone());
        Env {
            _dir: dir,
            home,
            media,
            reg,
        }
    }

    fn ids(reg: &LocationRegistry) -> Vec<String> {
        reg.locations().into_iter().map(|l| l.id).collect()
    }

    fn mem() -> Arc<dyn Provider> {
        Arc::new(MemoryProvider::default())
    }

    #[test]
    fn only_existing_user_folders_are_listed_in_order() {
        let e = env_with(&["Music", "Documents", "Pictures"]);
        std::fs::write(e.home.join("Public"), "a file, not a folder").unwrap();
        assert_eq!(ids(&e.reg), ["user-documents", "user-pictures", "user-music"]);
        let docs = e.reg.get("user-documents").unwrap();
        assert_eq!(docs.kind, LocationKind::UserFolder);
        assert_eq!(docs.name, "Documents");
        assert_eq!(docs.local_root, Some(e.home.join("Documents")));
        assert_eq!(docs.status, LocationStatus::Ready);
        assert!(e.reg.get("user-videos").is_none());
    }

    #[test]
    fn no_home_or_root_location_exists() {
        let e = env_with(&["Documents"]);
        assert!(e
            .reg
            .locations()
            .iter()
            .all(|l| l.local_root.as_deref() != Some(e.home.as_path())));
        assert!(e.reg.get("user-home").is_none());
    }

    #[test]
    fn unreadable_folders_are_hidden() {
        use std::os::unix::fs::PermissionsExt;
        let e = env_with(&["Documents", "Music"]);
        std::fs::set_permissions(e.home.join("Music"), std::fs::Permissions::from_mode(0o000)).unwrap();
        e.reg.refresh();
        std::fs::set_permissions(e.home.join("Music"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let want: &[&str] = if sys::effective_ids().0 == 0 {
            &["user-documents", "user-music"]
        } else {
            &["user-documents"]
        };
        assert_eq!(ids(&e.reg), want);
    }

    #[test]
    fn android_storage_folders() {
        let e = env_with(&[
            "android_storage/DCIM",
            "android_storage/Download",
            "android_storage/Movies",
            "android_storage/Other",
        ]);
        assert_eq!(
            ids(&e.reg),
            ["android-download", "android-dcim", "android-movies"]
        );
        let dcim = e.reg.get("android-dcim").unwrap();
        assert_eq!(dcim.kind, LocationKind::Android);
        assert_eq!(dcim.local_root, Some(e.home.join("android_storage/DCIM")));
    }

    #[test]
    fn standard_folders_show_given_names_and_keep_their_paths() {
        let e = env_with(&[
            "Documents",
            "Music",
            "android_storage/Download",
            "android_storage/DCIM",
        ]);
        let mut rx = e.reg.subscribe();
        let names: BTreeMap<String, String> = [
            ("user-documents", "Asiakirjat"),
            ("user-pictures", "Kuvat"),
            ("android-download", "Lataukset"),
        ]
        .into_iter()
        .map(|(id, name)| (id.to_owned(), name.to_owned()))
        .collect();
        e.reg.set_folder_names(names.clone());
        assert!(rx.has_changed().unwrap());
        let docs = e.reg.get("user-documents").unwrap();
        assert_eq!(docs.name, "Asiakirjat");
        assert_eq!(docs.local_root, Some(e.home.join("Documents")));
        assert_eq!(e.reg.name("android-download").as_deref(), Some("Lataukset"));
        assert_eq!(
            e.reg.get("user-music").unwrap().name,
            "Music",
            "no name given, folder's own"
        );
        assert_eq!(e.reg.get("android-dcim").unwrap().name, "DCIM");
        let inside = Uri::new("user-documents", VPath::parse(b"Uni/a.txt").unwrap());
        assert_eq!(
            e.reg.to_local_path(&inside),
            Some(e.home.join("Documents/Uni/a.txt"))
        );
        assert_eq!(e.reg.display_address(&inside), "Asiakirjat › Uni › a.txt");

        rx.borrow_and_update();
        e.reg.set_folder_names(names);
        assert!(!rx.has_changed().unwrap(), "same names, nothing signalled");
        assert!(!e.reg.refresh(), "a rescan keeps the given names");
        std::fs::create_dir(e.home.join("Pictures")).unwrap();
        assert!(e.reg.refresh());
        assert_eq!(e.reg.get("user-pictures").unwrap().name, "Kuvat");

        e.reg.set_folder_names(BTreeMap::new());
        assert!(rx.has_changed().unwrap());
        assert_eq!(e.reg.get("user-documents").unwrap().name, "Documents");
        assert_eq!(e.reg.get("android-download").unwrap().name, "Download");
    }

    #[test]
    fn every_standard_user_folder_has_a_translated_name() {
        let js = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qml/components/FolderNames.js"),
        )
        .unwrap();
        for (_, id) in USER_FOLDERS {
            assert!(js.contains(&format!("names[\"{id}\"] = qsTrId(")), "{id}");
        }
    }

    #[test]
    fn volumes_appear_with_stable_ids() {
        let e = env_with(&[]);
        std::fs::create_dir(e.media.join("SD CARD")).unwrap();
        std::fs::create_dir(e.media.join("0A1B-2C3D")).unwrap();
        assert!(e.reg.refresh());
        assert_eq!(ids(&e.reg), ["vol-0A1B-2C3D", "vol-SD_20CARD"]);
        let sd = e.reg.get("vol-SD_20CARD").unwrap();
        assert_eq!(sd.kind, LocationKind::Volume);
        assert_eq!(sd.name, "SD CARD");
        assert_eq!(sd.local_root, Some(e.media.join("SD CARD")));
        std::fs::remove_dir(e.media.join("0A1B-2C3D")).unwrap();
        assert!(e.reg.refresh_volumes());
        assert_eq!(ids(&e.reg), ["vol-SD_20CARD"]);
    }

    #[test]
    fn unlabelled_volumes_get_a_name_by_kind_and_keep_their_id() {
        let e = env_with(&[]);
        std::fs::create_dir(e.media.join("0A1B-2C3D")).unwrap();
        std::fs::create_dir(e.media.join("STICK")).unwrap();
        assert!(e.reg.refresh_volumes());
        let unlabelled = e.reg.get("vol-0A1B-2C3D").unwrap();
        assert_eq!(unlabelled.name, "USB drive");
        assert_eq!(e.reg.name("vol-0A1B-2C3D").as_deref(), Some("USB drive"));
        assert_eq!(e.reg.get("vol-STICK").unwrap().name, "STICK");
        assert_eq!(e.reg.volume_kind("vol-0A1B-2C3D"), Some(DriveKind::Usb));
        assert_eq!(e.reg.volume_kind("user-documents"), None);

        let mut rx = e.reg.subscribe();
        let words = VolumeWords {
            card: "Muistikortti".into(),
            usb: "USB-asema".into(),
            any: "Muistikortti tai USB-asema".into(),
        };
        e.reg.set_volume_words(words.clone());
        assert!(rx.has_changed().unwrap());
        assert_eq!(e.reg.volume_words(), words);
        assert_eq!(e.reg.get("vol-0A1B-2C3D").unwrap().name, "USB-asema");
        assert_eq!(e.reg.get("vol-STICK").unwrap().name, "STICK");
        rx.borrow_and_update();
        e.reg.set_volume_words(words);
        assert!(!rx.has_changed().unwrap(), "same words, nothing signalled");

        let card = Volume {
            id: "1111-2222".into(),
            name: "1111-2222".into(),
            mount_path: e.media.join("STICK"),
            kind: DriveKind::Card,
        };
        assert!(e.reg.apply_volume_event(&VolumeEvent::Appeared(card)));
        assert_eq!(e.reg.get("vol-1111-2222").unwrap().name, "Muistikortti");
        assert_eq!(
            e.reg.get("vol-0A1B-2C3D").unwrap().name,
            "USB-asema",
            "others keep theirs"
        );
    }

    #[test]
    fn changes_are_signalled_only_when_something_changed() {
        let e = env_with(&["Documents"]);
        let mut rx = e.reg.subscribe();
        assert!(!rx.has_changed().unwrap());
        assert!(!e.reg.refresh());
        assert!(!rx.has_changed().unwrap(), "nothing changed, nothing signalled");
        std::fs::create_dir(e.home.join("Music")).unwrap();
        assert!(e.reg.refresh());
        assert!(rx.has_changed().unwrap());
        let seen = *rx.borrow_and_update();
        std::fs::remove_dir(e.home.join("Music")).unwrap();
        assert!(e.reg.refresh());
        assert!(*rx.borrow_and_update() > seen);
        assert_eq!(ids(&e.reg), ["user-documents"]);
    }

    #[test]
    fn a_rescan_that_finds_several_kinds_of_place_at_once_says_so() {
        let e = env_with(&["Documents"]);
        std::fs::create_dir(e.home.join("Music")).unwrap();
        std::fs::create_dir_all(e.home.join("android_storage/Download")).unwrap();
        assert!(e.reg.refresh(), "phone and Android folders");
        std::fs::create_dir(e.home.join("Pictures")).unwrap();
        std::fs::create_dir(e.media.join("CARD")).unwrap();
        assert!(e.reg.refresh(), "phone folder and memory card");
        std::fs::create_dir_all(e.home.join("android_storage/DCIM")).unwrap();
        std::fs::remove_dir(e.media.join("CARD")).unwrap();
        assert!(e.reg.refresh(), "Android folder and memory card");
    }

    #[test]
    fn volume_events_update_the_list_incrementally() {
        let e = env_with(&[]);
        let v = Volume {
            id: "CARD".into(),
            name: "CARD".into(),
            mount_path: e.media.join("CARD"),
            kind: DriveKind::Card,
        };
        std::fs::create_dir(&v.mount_path).unwrap();
        let rx = e.reg.subscribe();
        assert!(e.reg.apply_volume_event(&VolumeEvent::Appeared(v.clone())));
        assert_eq!(ids(&e.reg), ["vol-CARD"]);
        assert!(rx.has_changed().unwrap());
        assert!(
            !e.reg.apply_volume_event(&VolumeEvent::Appeared(v.clone())),
            "duplicate"
        );
        assert!(e.reg.apply_volume_event(&VolumeEvent::Disappeared(v.clone())));
        assert!(ids(&e.reg).is_empty());
        assert!(
            !e.reg.apply_volume_event(&VolumeEvent::Disappeared(v)),
            "already gone"
        );
    }

    #[tokio::test]
    async fn local_io_is_idle_only_once_no_local_operation_holds_a_permit() {
        let e = env_with(&[]);
        let busy = e.reg.io_semaphore().acquire_owned().await.unwrap();
        let mut idle = Box::pin(e.reg.local_io_idle());
        assert!(futures_util::FutureExt::now_or_never(idle.as_mut()).is_none());
        drop(busy);
        tokio::time::timeout(Duration::from_secs(10), idle)
            .await
            .expect("idle once the permit is back");
    }

    #[tokio::test]
    async fn live_volume_watching_updates_the_registry() {
        let e = env_with(&[]);
        let mut rx = e.reg.subscribe();
        let _watcher = e.reg.watch_volumes().unwrap();
        std::fs::create_dir(e.media.join("USBSTICK")).unwrap();
        tokio::time::timeout(Duration::from_secs(30), rx.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ids(&e.reg), ["vol-USBSTICK"]);
        std::fs::remove_dir(e.media.join("USBSTICK")).unwrap();
        tokio::time::timeout(Duration::from_secs(30), rx.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(ids(&e.reg).is_empty());
    }

    #[test]
    fn watching_without_a_runtime_is_an_error() {
        let e = env_with(&[]);
        assert_eq!(e.reg.watch_volumes().err().unwrap().kind, ErrorKind::Internal);
    }

    #[tokio::test]
    async fn resolver_returns_working_local_providers() {
        let e = env_with(&["Documents"]);
        std::fs::write(e.home.join("Documents/note.txt"), "hi").unwrap();
        let p = e.reg.provider("user-documents").unwrap();
        let all = list_all(p.as_ref(), &VPath::root(), Lane::Interactive)
            .await
            .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, b"note.txt");
        assert_eq!(e.reg.provider("nope").err().unwrap().kind, ErrorKind::NotFound);
    }

    #[test]
    fn providers_survive_a_refresh_unchanged() {
        let e = env_with(&["Documents"]);
        let before = e.reg.provider("user-documents").unwrap();
        std::fs::create_dir(e.home.join("Music")).unwrap();
        e.reg.refresh();
        let after = e.reg.provider("user-documents").unwrap();
        assert!(Arc::ptr_eq(&before, &after));
    }

    #[test]
    fn deletes_in_user_and_android_folders_go_to_the_trash() {
        let e = env_with(&["Documents", "android_storage/DCIM"]);
        std::fs::create_dir(e.media.join("CARD")).unwrap();
        e.reg.refresh();
        let docs = e.reg.provider("user-documents").unwrap().capabilities();
        assert!(docs.has(cap::TRASH));
        assert!(docs.has(cap::WRITE));
        assert!(e
            .reg
            .provider("android-dcim")
            .unwrap()
            .capabilities()
            .has(cap::TRASH));
        let card = e.reg.provider("vol-CARD").unwrap().capabilities();
        assert!(!card.has(cap::TRASH), "removable media delete permanently");
        assert!(e.reg.keeps_trash("user-documents"));
        assert!(e.reg.keeps_trash("android-dcim"));
        assert!(!e.reg.keeps_trash("vol-CARD"));
        assert!(!e.reg.keeps_trash("nope"));
        e.reg.register(
            Location::local("arc-1", LocationKind::Archive, "a.zip", e.home.clone()),
            mem(),
        );
        assert!(!e.reg.keeps_trash("arc-1"), "only providers that keep a trash");
    }

    #[test]
    fn folders_on_another_device_than_home_keep_a_trash() {
        let e = env_with(&[]);
        let shm = tempfile::tempdir_in("/dev/shm").expect("host tests need a tmpfs at /dev/shm");
        assert!(!sys::same_device(shm.path(), &e.home).unwrap());
        std::fs::create_dir(shm.path().join("Documents")).unwrap();
        std::os::unix::fs::symlink(shm.path().join("Documents"), e.home.join("Documents")).unwrap();
        e.reg.refresh();
        assert!(e
            .reg
            .provider("user-documents")
            .unwrap()
            .capabilities()
            .has(cap::TRASH));
    }

    #[test]
    fn remote_locations_are_replaced_as_a_set() {
        let e = env_with(&["Documents"]);
        let rx = e.reg.subscribe();
        let nas = Location::remote(
            "nv-1",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            Some("sftp://me@nas.local".into()),
        );
        let pi = Location::remote(
            "nv-2",
            LocationKind::Server {
                provider: "smb".into(),
            },
            "Pi",
            None,
        );
        e.reg.set_remote(vec![(nas, mem()), (pi, mem())]);
        assert!(rx.has_changed().unwrap());
        assert_eq!(ids(&e.reg), ["user-documents", "nv-1", "nv-2"]);
        e.reg.provider("nv-1").unwrap();
        assert!(!e.reg.get("nv-1").unwrap().is_local());
        e.reg.set_remote(Vec::new());
        assert_eq!(ids(&e.reg), ["user-documents"]);
        assert!(e.reg.provider("nv-1").is_err());
    }

    #[test]
    fn a_server_that_went_away_says_so() {
        let e = env_with(&["Documents"]);
        let nas = || {
            Location::remote(
                "nv-1",
                LocationKind::Server {
                    provider: "sftp".into(),
                },
                "NAS",
                Some("sftp://me@nas.local".into()),
            )
        };
        e.reg.set_remote(vec![(nas(), mem())]);
        e.reg.set_remote(Vec::new());
        let gone = e.reg.provider("nv-1").err().unwrap();
        assert_eq!(gone.kind, ErrorKind::LocationGone);
        assert!(gone.message.contains("NAS"), "{gone}");
        assert_eq!(e.reg.name("nv-1").as_deref(), Some("NAS"));
        assert_eq!(e.reg.provider("nv-9").err().unwrap().kind, ErrorKind::NotFound);
        assert_eq!(e.reg.name("nv-9"), None);
        assert_eq!(e.reg.name("user-documents").as_deref(), Some("Documents"));
        e.reg.set_remote(vec![(nas(), mem())]);
        e.reg.provider("nv-1").unwrap();
        e.reg.set_remote(vec![(nas(), mem())]);
        assert!(
            e.reg.provider("nv-1").is_ok(),
            "a location still there is not gone"
        );
    }

    #[test]
    fn archives_register_and_unregister() {
        let e = env_with(&[]);
        let mut rx = e.reg.subscribe();
        let loc = Location::remote("arc-ab12", LocationKind::Archive, "photos.zip", None);
        e.reg.register(loc.clone(), mem());
        assert!(rx.has_changed().unwrap());
        assert_eq!(ids(&e.reg), ["arc-ab12"]);
        e.reg.register(
            Location {
                name: "renamed.zip".into(),
                ..loc
            },
            mem(),
        );
        assert_eq!(e.reg.locations().len(), 1, "same id replaces");
        assert_eq!(e.reg.get("arc-ab12").unwrap().name, "renamed.zip");
        rx.borrow_and_update();
        assert!(e.reg.unregister("arc-ab12"));
        assert!(rx.has_changed().unwrap());
        assert!(!e.reg.unregister("arc-ab12"));
        assert!(e.reg.provider("arc-ab12").is_err());
    }

    #[test]
    fn status_and_attention_updates() {
        let e = env_with(&[]);
        let nas = Location::remote(
            "nv-1",
            LocationKind::Server {
                provider: "smb".into(),
            },
            "NAS",
            None,
        );
        e.reg.set_remote(vec![(nas, mem())]);
        let mut rx = e.reg.subscribe();
        assert!(e.reg.set_status(
            "nv-1",
            LocationStatus::NeedsAttention,
            Some("Sign in again".into())
        ));
        assert!(rx.has_changed().unwrap());
        let l = e.reg.get("nv-1").unwrap();
        assert_eq!(l.status, LocationStatus::NeedsAttention);
        assert_eq!(l.attention.as_deref(), Some("Sign in again"));
        rx.borrow_and_update();
        assert!(!e.reg.set_status(
            "nv-1",
            LocationStatus::NeedsAttention,
            Some("Sign in again".into())
        ));
        assert!(!rx.has_changed().unwrap());
        assert!(!e.reg.set_status("missing", LocationStatus::Offline, None));
        assert!(e.reg.set_status("nv-1", LocationStatus::Ready, None));
        assert_eq!(e.reg.get("nv-1").unwrap().attention, None);
        assert!(
            e.reg.set_status("nv-1", LocationStatus::Offline, None),
            "status alone"
        );
        assert_eq!(e.reg.get("nv-1").unwrap().status, LocationStatus::Offline);
        assert!(
            e.reg
                .set_status("nv-1", LocationStatus::Offline, Some("Check".into())),
            "attention alone"
        );
        assert_eq!(e.reg.get("nv-1").unwrap().attention.as_deref(), Some("Check"));
    }

    #[test]
    fn connection_states_have_names_and_errors() {
        let states = [
            ConnectionState::Unknown,
            ConnectionState::Disconnected,
            ConnectionState::Connecting,
            ConnectionState::Connected,
            ConnectionState::Failed("Timeout".into()),
        ];
        let names: Vec<(&str, &str)> = states.iter().map(|c| (c.name(), c.error())).collect();
        assert_eq!(
            names,
            [
                ("", ""),
                ("disconnected", ""),
                ("connecting", ""),
                ("connected", ""),
                ("failed", "Timeout")
            ]
        );
        assert_eq!(
            Location::remote(
                "nv-1",
                LocationKind::Server {
                    provider: "smb".into()
                },
                "x",
                None
            )
            .connection,
            ConnectionState::Unknown
        );
    }

    #[test]
    fn status_survives_a_local_refresh() {
        let e = env_with(&["Documents"]);
        assert!(e
            .reg
            .set_status("user-documents", LocationStatus::Offline, Some("why".into())));
        let mut rx = e.reg.subscribe();
        assert!(!e.reg.refresh(), "a status is not a folder change");
        assert!(!rx.has_changed().unwrap());
        std::fs::create_dir(e.home.join("Music")).unwrap();
        assert!(e.reg.refresh());
        let docs = e.reg.get("user-documents").unwrap();
        assert_eq!(docs.status, LocationStatus::Offline);
        assert_eq!(docs.attention.as_deref(), Some("why"));
        rx.borrow_and_update();
    }

    #[test]
    fn local_addresses_are_places() {
        let e = env_with(&["Documents"]);
        let u = Uri::parse("lautta://user-documents/My%20Files/caf%C3%A9%20%231.txt").unwrap();
        assert_eq!(e.reg.display_address(&u), "Documents › My Files › café #1.txt");
        assert_eq!(e.reg.display_address(&Uri::root("user-documents")), "Documents");
    }

    #[test]
    fn local_paths_to_copy_are_real_paths() {
        let e = env_with(&["Documents"]);
        let u = Uri::parse("lautta://user-documents/My%20Files/caf%C3%A9%20%231.txt").unwrap();
        let want = e.home.join("Documents/My Files/café #1.txt");
        assert_eq!(
            e.reg.path_to_copy(&u),
            Some(PathToCopy::Local(want.display().to_string()))
        );
        assert_eq!(
            e.reg.path_to_copy(&Uri::root("user-documents")),
            Some(PathToCopy::Local(e.home.join("Documents").display().to_string()))
        );
        assert_eq!(
            e.reg.path_to_copy(&Uri::root("user-music")),
            None,
            "no such folder"
        );
        let odd = Uri::new("user-documents", VPath::parse(b"caf\xe9").unwrap());
        assert_eq!(
            e.reg.path_to_copy(&odd),
            None,
            "a name that is not text has no path to paste"
        );
    }

    #[test]
    fn server_paths_to_copy_join_the_server_address() {
        let e = env_with(&[]);
        let mut nas = Location::remote(
            "nv-1",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            Some("sftp://me@nas.local/srv".into()),
        );
        nas.address = Some("sftp://me@nas.local".into());
        e.reg.register(nas, mem());
        let u = Uri::parse("lautta://nv-1/srv/My%20Photos/a%23b%3F.jpg").unwrap();
        assert_eq!(
            e.reg.path_to_copy(&u),
            Some(PathToCopy::Server(
                "sftp://me@nas.local/srv/My%20Photos/a%23b%3F.jpg".into()
            ))
        );
        assert_eq!(
            e.reg.path_to_copy(&Uri::root("nv-1")),
            Some(PathToCopy::Server("sftp://me@nas.local/".into()))
        );
    }

    #[test]
    fn server_paths_to_copy_escape_semicolons() {
        let e = env_with(&[]);
        let mut ftp = Location::remote(
            "nv-1",
            LocationKind::Server {
                provider: "ftps".into(),
            },
            "FTP",
            Some("ftps://me@ftp.example.com".into()),
        );
        ftp.address = Some("ftps://me@ftp.example.com".into());
        e.reg.register(ftp, mem());
        assert_eq!(
            e.reg
                .path_to_copy(&Uri::parse("lautta://nv-1/report%3Btype=i").unwrap()),
            Some(PathToCopy::Server(
                "ftps://me@ftp.example.com/report%3Btype=i".into()
            ))
        );
        assert_eq!(
            e.reg
                .path_to_copy(&Uri::parse("lautta://nv-1/docs/report%3Btype=i").unwrap()),
            Some(PathToCopy::Server(
                "ftps://me@ftp.example.com/docs/report%3Btype=i".into()
            ))
        );
    }

    #[test]
    fn no_path_to_copy_without_a_place_on_disk_or_server_address() {
        let e = env_with(&[]);
        e.reg.register(
            Location::remote(
                "arc-1",
                LocationKind::Archive,
                "a.zip",
                Some("lautta://user-documents/a.zip".into()),
            ),
            mem(),
        );
        e.reg.register(
            Location::remote(
                "nv-2",
                LocationKind::Server {
                    provider: "sftp".into(),
                },
                "NAS",
                Some("sftp://nas.local/".into()),
            ),
            mem(),
        );
        assert_eq!(
            e.reg.path_to_copy(&Uri::parse("lautta://arc-1/b.txt").unwrap()),
            None
        );
        assert_eq!(
            e.reg.path_to_copy(&Uri::parse("lautta://nv-2/b.txt").unwrap()),
            None
        );
        assert_eq!(
            e.reg.path_to_copy(&Uri::parse("lautta://nv-9/b.txt").unwrap()),
            None
        );
    }

    #[test]
    fn non_utf8_local_names_show_replacement_characters() {
        let e = env_with(&["Documents"]);
        let u = Uri::new("user-documents", VPath::parse(b"caf\xe9").unwrap());
        assert_eq!(e.reg.display_address(&u), "Documents › caf\u{fffd}");
    }

    #[test]
    fn remote_addresses_never_carry_secrets() {
        let e = env_with(&[]);
        let loc = |id: &str, url: &str| {
            (
                Location::remote(
                    id,
                    LocationKind::Server { provider: "x".into() },
                    id,
                    Some(url.into()),
                ),
                mem(),
            )
        };
        e.reg.set_remote(vec![
            loc("a", "sftp://me:hunter2@nas.local:2222/share?token=abc#frag"),
            loc("b", "smb://nas/media/"),
            loc("c", "smb://user@files.example.com"),
        ]);
        let at = |id: &str, path: &str| {
            e.reg
                .display_address(&Uri::new(id, VPath::parse(path.as_bytes()).unwrap()))
        };
        assert_eq!(at("a", ""), "sftp://me@nas.local:2222/share");
        assert_eq!(at("a", "x/y z.txt"), "sftp://me@nas.local:2222/share/x/y%20z.txt");
        assert_eq!(at("b", "Movies/a.mkv"), "smb://nas/media/Movies/a.mkv");
        assert_eq!(at("c", "d"), "smb://user@files.example.com/d");
        for id in ["a", "b", "c"] {
            let shown = at(id, "p");
            assert!(!shown.contains("hunter2") && !shown.contains("token") && !shown.contains("frag"));
        }
    }

    #[test]
    fn unknown_or_url_less_locations_fall_back_to_the_internal_uri() {
        let e = env_with(&[]);
        let u = Uri::parse("lautta://ghost/a/b").unwrap();
        assert_eq!(e.reg.display_address(&u), "lautta://ghost/a/b");
        e.reg.register(
            Location::remote("arc-1", LocationKind::Archive, "a.zip", None),
            mem(),
        );
        let u = Uri::parse("lautta://arc-1/inner/f").unwrap();
        assert_eq!(e.reg.display_address(&u), "lautta://arc-1/inner/f");
    }

    #[test]
    fn what_is_in_an_archive_has_the_address_of_the_file_it_is_in() {
        let e = env_with(&["Documents"]);
        let nas = LocationKind::Server { provider: "x".into() };
        let url = Some("smb://me:pw@nas/media".into());
        e.reg.register(Location::remote("nas", nas, "NAS", url), mem());
        for (id, file) in [
            ("arc-1", "lautta://user-documents/Uni/a.zip"),
            ("arc-2", "lautta://arc-1/in/b.zip"),
            ("arc-3", "lautta://nas/c d.zip"),
        ] {
            let archive = Location::remote(id, LocationKind::Archive, id, Some(file.into()));
            e.reg.register(archive, mem());
        }
        let at = |uri: &str| e.reg.display_address(&Uri::parse(uri).unwrap());
        assert_eq!(at("lautta://arc-1/"), "Documents › Uni › a.zip");
        assert_eq!(at("lautta://arc-1/x/y"), "Documents › Uni › a.zip › x › y");
        assert_eq!(at("lautta://arc-2/z"), "Documents › Uni › a.zip › in › b.zip › z");
        assert_eq!(at("lautta://arc-3/x y"), "smb://me@nas/media/c%20d.zip/x%20y");
        assert!(e.reg.unregister("arc-1"));
        assert_eq!(at("lautta://arc-2/"), "Documents › Uni › a.zip › in › b.zip");
    }

    #[test]
    fn a_closed_archive_keeps_its_name_and_address_until_opened_again() {
        let e = env_with(&[]);
        let archive = Location::remote(
            "arc-1",
            LocationKind::Archive,
            "a.zip",
            Some("lautta://user-documents/a.zip".into()),
        );
        let u = Uri::parse("lautta://arc-1/inner").unwrap();
        e.reg.register(archive, mem());
        let open_address = e.reg.display_address(&u);
        assert_eq!(open_address, "lautta://user-documents/a.zip/inner");
        assert!(e.reg.unregister("arc-1"));
        assert!(e.reg.get("arc-1").is_none());
        assert_eq!(e.reg.name("arc-1").as_deref(), Some("a.zip"));
        assert_eq!(e.reg.display_address(&u), open_address);
        assert_eq!(
            e.reg.provider("arc-1").err().map(|e| e.kind),
            Some(ErrorKind::NotFound)
        );
        e.reg.register(
            Location::remote("arc-1", LocationKind::Archive, "b.zip", None),
            mem(),
        );
        assert!(e.reg.unregister("arc-1"));
        assert_eq!(e.reg.name("arc-1").as_deref(), Some("b.zip"));
        e.reg.register(
            Location::remote("other-2", LocationKind::Volume, "card", None),
            mem(),
        );
        assert!(e.reg.unregister("other-2"));
        assert_eq!(e.reg.name("other-2"), None, "only archives are remembered");
    }

    #[test]
    fn secrets_are_stripped_from_urls() {
        assert_eq!(strip_secrets("smb://u:p@h/x"), "smb://u@h/x");
        assert_eq!(strip_secrets("smb://:p@h"), "smb://@h");
        assert_eq!(strip_secrets("smb://h/x?a=b"), "smb://h/x");
        assert_eq!(strip_secrets("smb://h/a@b"), "smb://h/a@b");
        assert_eq!(strip_secrets("not a url"), "not a url");
    }

    #[test]
    fn uri_and_path_round_trip() {
        let e = env_with(&["Documents", "Music"]);
        let u = Uri::parse("lautta://user-music/Album/01%20Song.flac").unwrap();
        let p = e.reg.to_local_path(&u).unwrap();
        assert_eq!(p, e.home.join("Music/Album/01 Song.flac"));
        assert_eq!(e.reg.uri_for_local_path(&p), Some(u));
        assert_eq!(
            e.reg.to_local_path(&Uri::root("user-music")).unwrap(),
            e.home.join("Music")
        );
        assert_eq!(
            e.reg.uri_for_local_path(&e.home.join("Music")),
            Some(Uri::root("user-music"))
        );
    }

    #[test]
    fn longest_root_wins_and_outsiders_are_rejected() {
        let e = env_with(&["Documents", "Music"]);
        std::fs::create_dir(e.home.join("Documents2")).unwrap();
        assert_eq!(e.reg.uri_for_local_path(&e.home.join("Documents2/x")), None);
        let nested = e.home.join("Documents/Shared");
        std::fs::create_dir(&nested).unwrap();
        e.reg.register(
            Location::local("vol-nested", LocationKind::Volume, "Nested", nested.clone()),
            mem(),
        );
        let u = e.reg.uri_for_local_path(&nested.join("deep/f")).unwrap();
        assert_eq!(u.location, "vol-nested");
        assert_eq!(u.path.as_bytes(), b"deep/f");
        let u = e.reg.uri_for_local_path(&e.home.join("Documents/other")).unwrap();
        assert_eq!(u.location, "user-documents");
        assert_eq!(e.reg.uri_for_local_path(Path::new("/etc/passwd")), None);
        assert_eq!(
            e.reg.uri_for_local_path(Path::new("Documents/x")),
            None,
            "relative"
        );
    }

    #[test]
    fn dot_dot_cannot_smuggle_a_path_into_another_location() {
        let e = env_with(&["Documents", "Music"]);
        let sneaky = e.home.join("Documents/../Music/song");
        let u = e.reg.uri_for_local_path(&sneaky).unwrap();
        assert_eq!(u.location, "user-music");
        assert_eq!(u.path.as_bytes(), b"song");
        let escape = e.home.join("Documents/../../elsewhere");
        assert_eq!(e.reg.uri_for_local_path(&escape), None);
    }

    #[test]
    fn non_utf8_paths_round_trip() {
        let e = env_with(&["Documents"]);
        let p = e.home.join(OsStr::from_bytes(b"Documents/caf\xe9/\xff"));
        let u = e.reg.uri_for_local_path(&p).unwrap();
        assert_eq!(u.path.as_bytes(), b"caf\xe9/\xff");
        assert_eq!(e.reg.to_local_path(&u).unwrap(), p);
        let reparsed = Uri::parse(&u.to_string()).unwrap();
        assert_eq!(reparsed, u);
    }

    #[test]
    fn remote_and_unknown_locations_have_no_local_path() {
        let e = env_with(&[]);
        e.reg.set_remote(vec![(
            Location::remote(
                "nv-1",
                LocationKind::Server {
                    provider: "sftp".into(),
                },
                "N",
                None,
            ),
            mem(),
        )]);
        assert_eq!(e.reg.to_local_path(&Uri::root("nv-1")), None);
        assert_eq!(e.reg.to_local_path(&Uri::root("zzz")), None);
    }
}
