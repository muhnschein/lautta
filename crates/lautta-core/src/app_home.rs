// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::app_directory::file_url;
use crate::bridge::{BridgeClient, BridgeStatus, Drive, DriveKind, NearbyServer};
use crate::date_group::DateGroup;
use crate::entry::{Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::home_layout::{layout_item, Layout, NEARBY_ITEM, SECTION_ITEM, SWITCHED_SECTIONS};
use crate::locations::{Location, LocationKind, LocationStatus};
use crate::mime::{category_of, mime_of};
use crate::org::favourites::Favourite;
use crate::org::{self, Recent, RecentsFilter};
use crate::provider::SpaceInfo;
use crate::settings::{LocationPrefs, Settings};
use crate::thumbs::{app_thumbnail_url, thumbnail_source, ThumbSettings, ThumbSource};
use crate::thumbs_stamp::Stamp;
use crate::thumbs_text::{thumb_monospace, type_icon};
use crate::transfer::scheduler::is_bridge_location;
use crate::uri::Uri;
use crate::volumes::{is_volume, VolumeWords};
use crate::vpath::{display_name, VPath};
use crate::workcopy::blocking;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

const PLACE_SEPARATOR: &str = " › ";
pub(crate) const SERVER_ICON: &str = "server";
const FOLDER_ICON: &str = "file-folder";

const MOUNT_LOOKS: u32 = 10;

#[must_use]
pub fn standard_folder_icon(location_id: &str) -> &'static str {
    match location_id {
        "user-documents" | "android-documents" => "file-folder-documents",
        "user-downloads" | "android-download" => "file-folder-downloads",
        "user-pictures" | "android-pictures" => "file-folder-pictures",
        "user-music" | "android-music" => "file-folder-music",
        "user-videos" | "android-movies" => "file-folder-videos",
        "user-public" => "file-folder-public",
        "user-playlists" => "file-folder-playlists",
        "android-dcim" => "file-folder-camera",
        "android-podcasts" => "file-folder-podcasts",
        _ => FOLDER_ICON,
    }
}
const MOUNT_LOOK_EVERY: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    pub section: &'static str,
    pub kind: &'static str,
    pub uri: String,
    pub name: String,
    pub icon: String,
    pub status: &'static str,
    pub attention: String,
    pub connection: &'static str,
    pub connection_error: String,
    pub colour: String,
    pub item_id: String,
    pub place: String,
    pub provider: String,
    pub host: String,
    pub free: i64,
    pub total: i64,
    pub fs: String,
    pub is_file: bool,
    pub drive: String,
    pub tiles: Vec<RecentTile>,
}

pub const ROW_TILES: usize = 12;

pub const STRIP_MIN_TILES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentTile {
    pub id: i64,
    pub uri: String,
    pub name: String,
    pub kind: &'static str,
    #[serde(flatten)]
    pub look: RecentLook,
}

impl Row {
    fn new(section: &'static str, kind: &'static str) -> Self {
        Self {
            section,
            kind,
            status: "ready",
            free: -1,
            total: -1,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn key(&self) -> (&'static str, &'static str, &str, &str) {
        (self.section, self.kind, &self.uri, &self.item_id)
    }
}

pub const SECTION_KIND: &str = "section";

const SECTIONS: [&str; 6] = ["recents", "favourites", "device", "android", "volumes", "servers"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutRow {
    pub section: &'static str,
    pub kind: &'static str,
    pub item: String,
    pub name: String,
    pub hidden: bool,
}

fn is_hidden(layout: &Layout, row: &Row) -> bool {
    layout_item(row.kind, &row.item_id).is_some_and(|item| layout.is_hidden(row.section, &item))
}

fn layout_row(layout: &Layout, row: &Row) -> Option<LayoutRow> {
    let item = match row.kind {
        "favourite" => Some(row.item_id.clone()),
        _ => layout_item(row.kind, &row.item_id),
    }?;
    Some(LayoutRow {
        section: row.section,
        kind: row.kind,
        hidden: is_hidden(layout, row),
        item,
        name: row.name.clone(),
    })
}

#[derive(Debug, Clone, Copy)]
struct Offered {
    bridge_there: bool,
    recents_on: bool,
}

fn section_rows(
    section: &'static str,
    rows: Vec<LayoutRow>,
    layout: &Layout,
    offered: Offered,
) -> Vec<LayoutRow> {
    if !SWITCHED_SECTIONS.contains(&section) {
        return rows;
    }
    if (section == "servers" && !offered.bridge_there) || (section == "recents" && !offered.recents_on) {
        return Vec::new();
    }
    let shown = layout.section_shown(section);
    let switch = LayoutRow {
        section,
        kind: SECTION_KIND,
        item: SECTION_ITEM.to_owned(),
        name: String::new(),
        hidden: !shown,
    };
    let mut out = vec![switch];
    if shown {
        out.extend(rows);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    pub free: u64,
    pub total: u64,
    pub fs: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentRow {
    pub id: i64,
    pub uri: String,
    pub name: String,
    pub kind: &'static str,
    pub place: String,
    pub at_ms: i64,
    pub date_group: DateGroup,
    pub look: RecentLook,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentLook {
    pub category: &'static str,
    pub mime_type: String,
    pub thumbnail_source: String,
    pub text_thumb: bool,
    pub text_mono: bool,
    pub type_icon: &'static str,
}

#[must_use]
pub fn fs_kind_name(magic: u64) -> &'static str {
    match magic {
        0x2011_BAB0 => "exFAT",
        0x4d44 => "vfat",
        0x5346_544e => "NTFS",
        0x6573_5546 => "FUSE",
        0xEF53 => "ext4",
        0x9123_683E => "btrfs",
        0xF2F5_2010 => "f2fs",
        0x5846_5342 => "XFS",
        0x0102_1994 => "tmpfs",
        _ => "",
    }
}

#[must_use]
pub fn provider_label(provider: &str) -> String {
    match provider {
        "sftp" | "ssh" => "SFTP".to_owned(),
        "smb" | "cifs" => "SMB".to_owned(),
        "webdav" | "davs" | "https" => "WebDAV".to_owned(),
        "ftps" => "FTPS".to_owned(),
        "nfs" => "NFS".to_owned(),
        other => other.to_uppercase(),
    }
}

#[must_use]
pub fn nearby_url(n: &NearbyServer) -> String {
    let default_port = match n.provider.as_str() {
        "sftp" | "ssh" => 22,
        "smb" | "cifs" => 445,
        _ => 0,
    };
    let port = if n.port == 0 || n.port == default_port {
        String::new()
    } else {
        format!(":{}", n.port)
    };
    format!("{}://{}{port}/", n.provider, n.host)
}

fn status_name(s: LocationStatus) -> &'static str {
    match s {
        LocationStatus::Ready => "ready",
        LocationStatus::Connecting => "connecting",
        LocationStatus::Offline => "offline",
        LocationStatus::NeedsAttention => "attention",
    }
}

fn clamp_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn account_ids(list: &[crate::bridge::RemoteLocation]) -> BTreeSet<String> {
    list.iter().map(|l| l.id.clone()).collect()
}

fn location_of(uri: &str) -> Option<&str> {
    uri.strip_prefix("lautta://")?.split('/').next()
}

impl Core {
    pub fn place_of(&self, uri: &Uri) -> String {
        let location = self.location(&uri.location);
        if location.is_none() && is_bridge_location(&uri.location) {
            return format!("/{}", uri.path.display());
        }
        let name = location
            .map(|l| l.name)
            .or_else(|| self.locations.volume_words().name_of_absent(&uri.location))
            .unwrap_or_else(|| uri.location.clone());
        if uri.path.is_root() {
            return name;
        }
        let remote = self.location(&uri.location).is_some_and(|l| !l.is_local());
        if remote {
            return format!("{name}{PLACE_SEPARATOR}/{}", uri.path.display());
        }
        let parts: Vec<String> = uri.path.components().map(display_name).collect();
        format!("{name}{PLACE_SEPARATOR}{}", parts.join(PLACE_SEPARATOR))
    }

    pub fn location_icon(&self, location: &Location) -> &'static str {
        match location.kind {
            LocationKind::Volume => {
                drive_icon(self.locations.volume_kind(&location.id).unwrap_or(DriveKind::Usb))
            }
            LocationKind::Server { .. } => SERVER_ICON,
            _ => standard_folder_icon(&location.id),
        }
    }

    pub fn favourite_place(&self, f: &Favourite) -> String {
        match f.uri.parent().filter(|_| !f.is_dir) {
            Some(folder) => self.place_of(&folder),
            None => self.place_of(&f.uri),
        }
    }

    pub async fn volume_info(&self, uri: &Uri) -> Result<VolumeInfo> {
        let provider = self.provider(&uri.location)?;
        let space = provider.space(&VPath::root()).await?;
        let path = self.locations.to_local_path(uri);
        let fs = match path {
            Some(p) => tokio::task::spawn_blocking(move || crate::sys::fs_magic(&p).ok())
                .await
                .ok()
                .flatten()
                .map(|m| fs_kind_name(m).to_owned())
                .unwrap_or_default(),
            None => String::new(),
        };
        Ok(VolumeInfo {
            free: space.free,
            total: space.total,
            fs,
        })
    }

    pub async fn home_rows(self: &Arc<Self>) -> Vec<Row> {
        let (rows, layout) = self.arranged_rows().await;
        rows.into_iter()
            .filter(|r| layout.section_shown(r.section) && !is_hidden(&layout, r))
            .collect()
    }

    pub async fn home_layout_rows(self: &Arc<Self>) -> Vec<LayoutRow> {
        let (rows, layout) = self.arranged_rows().await;
        let bridge_there = self
            .bridge
            .as_ref()
            .is_some_and(|b| b.status() != BridgeStatus::Absent);
        let items: Vec<LayoutRow> = rows
            .iter()
            .filter(|r| r.kind != "nearby")
            .filter_map(|r| layout_row(&layout, r))
            .collect();
        let offered = Offered {
            bridge_there,
            recents_on: self.settings().recents_enabled,
        };
        let mut out: Vec<LayoutRow> = SECTIONS
            .into_iter()
            .flat_map(|section| {
                let own = items.iter().filter(|r| r.section == section).cloned().collect();
                section_rows(section, own, &layout, offered)
            })
            .collect();
        if bridge_there {
            out.push(LayoutRow {
                section: "nearby",
                kind: "nearby",
                item: NEARBY_ITEM.to_owned(),
                name: String::new(),
                hidden: layout.is_hidden("nearby", NEARBY_ITEM),
            });
        }
        out
    }

    pub async fn move_home_row(self: &Arc<Self>, section: &str, item: &str, index: usize) -> Result<()> {
        let core = Arc::clone(self);
        if section == "favourites" {
            let id: i64 = item.parse().map_err(|_cause| Error::kind(ErrorKind::NotFound))?;
            return blocking(move || core.favourites.move_to(id, index)).await;
        }
        let mut items: Vec<String> = self
            .home_layout_rows()
            .await
            .into_iter()
            .filter(|r| r.section == section && r.kind != SECTION_KIND)
            .map(|r| r.item)
            .collect();
        let from = items
            .iter()
            .position(|i| i == item)
            .ok_or_else(|| Error::kind(ErrorKind::NotFound))?;
        let moving = items.remove(from);
        items.insert(index.min(items.len()), moving);
        let section = section.to_owned();
        blocking(move || core.home_layout.set_order(&section, &items)).await
    }

    async fn arranged_rows(self: &Arc<Self>) -> (Vec<Row>, Layout) {
        let core = Arc::clone(self);
        let blocking = tokio::task::spawn_blocking(move || {
            core.locations.refresh();
            core.local_rows()
        })
        .await
        .unwrap_or_default();
        let mut rows = blocking.recents;
        rows.extend(blocking.favourites);
        rows.extend(blocking.device);
        rows.extend(blocking.android);
        rows.extend(self.volume_rows().await);
        rows.extend(self.server_rows(&blocking.prefs));
        rows.extend(self.nearby_rows());
        let layout = blocking.layout;
        let rows = layout.arrange(rows, |r| (r.section.to_owned(), layout_item(r.kind, &r.item_id)));
        (rows, layout)
    }

    fn local_rows(&self) -> LocalRows {
        let prefs: BTreeMap<String, LocationPrefs> = self
            .location_prefs
            .list()
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.location_id.clone(), p))
            .collect();
        let settings = self.settings();
        let mut device = self.folder_rows("device", &LocationKind::UserFolder, &prefs);
        if settings.recently_deleted || self.trash.holds_something() {
            let mut row = Row::new("device", "deleted");
            "image://theme/icon-m-delete".clone_into(&mut row.icon);
            device.push(row);
        }
        LocalRows {
            recents: self.strip_rows(&settings),
            favourites: self.favourite_rows(),
            device,
            android: self.folder_rows("android", &LocationKind::Android, &prefs),
            prefs,
            layout: self.home_layout.load().unwrap_or_default(),
        }
    }

    fn strip_rows(&self, settings: &Settings) -> Vec<Row> {
        if !settings.recents_enabled {
            return Vec::new();
        }
        let tiles = self.recent_tiles(ROW_TILES, settings).unwrap_or_default();
        if tiles.len() < STRIP_MIN_TILES {
            return Vec::new();
        }
        let mut row = Row::new("recents", "recent-strip");
        row.tiles = tiles;
        vec![row]
    }

    pub fn recent_tiles(&self, limit: usize, settings: &Settings) -> Result<Vec<RecentTile>> {
        let thumbs = ThumbSettings::new(settings);
        let mut seen = BTreeSet::new();
        Ok(self
            .recents
            .list(&RecentsFilter::default())?
            .into_iter()
            .filter(|r| !self.known_gone(r))
            .filter(|r| seen.insert(r.uri.to_string()))
            .take(limit)
            .map(|r| self.recent_tile(r, settings.thumbnails_local, thumbs))
            .collect())
    }

    fn recent_tile(&self, r: Recent, shown: bool, thumbs: ThumbSettings) -> RecentTile {
        RecentTile {
            look: self.recent_look(&r.uri, AsOf::Recent(r.at_ms), shown, thumbs),
            id: r.id,
            uri: r.uri.to_string(),
            name: r.name,
            kind: r.kind.as_str(),
        }
    }

    pub fn item_look(&self, uri: &Uri, is_dir: bool, settings: &Settings) -> RecentLook {
        self.look_as_of(uri, is_dir, AsOf::Unknown, settings)
    }

    pub fn entry_look(&self, uri: &Uri, entry: &Entry, settings: &Settings) -> RecentLook {
        self.look_as_of(uri, entry.is_dir(), AsOf::Entry(entry), settings)
    }

    fn look_as_of(&self, uri: &Uri, is_dir: bool, as_of: AsOf<'_>, settings: &Settings) -> RecentLook {
        if is_dir {
            return RecentLook::default();
        }
        self.recent_look(
            uri,
            as_of,
            settings.thumbnails_local,
            ThumbSettings::new(settings),
        )
    }

    pub fn file_tile(&self, uri: &Uri, settings: &Settings) -> RecentTile {
        let entry = Entry::new(uri.name().unwrap_or_default(), Kind::File);
        RecentTile {
            look: self.item_look(uri, false, settings),
            id: 0,
            uri: uri.to_string(),
            name: display_name(&entry.name),
            kind: "",
        }
    }

    fn recent_look(&self, uri: &Uri, as_of: AsOf<'_>, shown: bool, thumbs: ThumbSettings) -> RecentLook {
        let name = uri.name().unwrap_or_default();
        let entry = Entry::new(name, Kind::File);
        let local = self.locations.to_local_path(uri);
        let source = thumbnail_source(&entry, local.is_some(), shown, &thumbs);
        let text_thumb = source == ThumbSource::Text;
        let address = match (source, &local) {
            (ThumbSource::System, Some(path)) => file_url(path),
            (ThumbSource::App, _) => app_thumbnail_url(uri),
            _ => String::new(),
        };
        let thumbnail_source = if address.is_empty() {
            address
        } else {
            as_of.on(address, local.as_deref())
        };
        RecentLook {
            category: category_of(&entry).icon_name(),
            mime_type: mime_of(&entry).unwrap_or_default(),
            thumbnail_source,
            text_thumb,
            text_mono: thumb_monospace(name),
            type_icon: type_icon(name),
        }
    }

    pub async fn device_space(&self) -> Option<SpaceInfo> {
        let folder = self
            .locations
            .locations()
            .into_iter()
            .find(|l| l.kind == LocationKind::UserFolder)?;
        let provider = self.provider(&folder.id).ok()?;
        provider.space(&VPath::root()).await.ok()
    }

    fn folder_rows(
        &self,
        section: &'static str,
        kind: &LocationKind,
        prefs: &BTreeMap<String, LocationPrefs>,
    ) -> Vec<Row> {
        self.locations
            .locations()
            .into_iter()
            .filter(|l| &l.kind == kind)
            .map(|l| {
                let mut row = Row::new(section, "folder");
                row.uri = Uri::root(l.id.clone()).to_string();
                row.name = display_of(&l, prefs);
                self.location_icon(&l).clone_into(&mut row.icon);
                row.item_id = l.id;
                row
            })
            .collect()
    }

    fn favourite_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for f in self.favourites.list().unwrap_or_default() {
            let mut row = Row::new("favourites", "favourite");
            row.uri = f.uri.to_string();
            row.place = self.favourite_place(&f);
            row.icon = f.icon_source();
            row.is_file = !f.is_dir;
            row.item_id = f.id.to_string();
            row.name = f.label;
            row.colour = f.colour.unwrap_or_default();
            rows.push(row);
        }
        rows
    }

    async fn volume_rows(&self) -> Vec<Row> {
        let drives = self.bridge.as_ref().map(BridgeClient::drives).unwrap_or_default();
        let mut rows = Vec::new();
        for l in self
            .locations
            .locations()
            .into_iter()
            .filter(|l| l.kind == LocationKind::Volume)
        {
            let uri = Uri::root(l.id.clone());
            let mut row = Row::new("volumes", "volume");
            row.uri = uri.to_string();
            row.name = l.name.clone();
            row.icon = self.location_icon(&l).to_owned();
            row.item_id = l.id.clone();
            if let Some(d) = drives
                .iter()
                .find(|d| d.mount_point.is_some() && d.mount_point == l.local_root)
            {
                row.drive = d.id.clone();
                drive_icon(d.kind).clone_into(&mut row.icon);
            }
            if let Ok(info) = self.volume_info(&uri).await {
                row.free = clamp_i64(info.free);
                row.total = clamp_i64(info.total);
                row.fs = info.fs;
            }
            rows.push(row);
        }
        let words = self.locations.volume_words();
        rows.extend(
            drives
                .iter()
                .filter(|d| d.mount_point.is_none())
                .map(|d| unmounted_row(d, &words)),
        );
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        rows
    }

    pub async fn mount_drive(self: &Arc<Self>, drive: &str) -> Result<Uri> {
        let client = self.drive_client()?;
        let label = client
            .drives()
            .iter()
            .find(|d| d.id == drive)
            .map(|d| d.label.clone())
            .filter(|label| !label.is_empty());
        let point = client.mount_drive(drive).await?;
        if let Some(label) = label {
            self.locations.set_drive_label(&point, label);
        }
        for look in 0..MOUNT_LOOKS {
            if look > 0 {
                tokio::time::sleep(MOUNT_LOOK_EVERY).await;
            }
            let (core, point) = (Arc::clone(self), point.clone());
            if let Some(uri) = blocking(move || Ok(core.volume_at(&point))).await? {
                return Ok(uri);
            }
        }
        Err(Error::new(
            ErrorKind::NotFound,
            format!("{} is mounted but does not show", point.display()),
        ))
    }

    pub async fn unmount_drive(self: &Arc<Self>, drive: &str) -> Result<()> {
        self.drive_client()?.unmount_drive(drive).await?;
        let core = Arc::clone(self);
        blocking(move || Ok(core.locations.refresh_volumes())).await?;
        Ok(())
    }

    fn drive_client(&self) -> Result<&BridgeClient> {
        self.bridge
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::BridgeUnavailable, "drives are mounted by netvfs"))
    }

    fn volume_at(&self, point: &Path) -> Option<Uri> {
        self.locations.refresh_volumes();
        self.locations
            .locations()
            .into_iter()
            .find(|l| l.kind == LocationKind::Volume && l.local_root.as_deref() == Some(point))
            .map(|l| Uri::root(l.id))
    }

    fn server_rows(&self, prefs: &BTreeMap<String, LocationPrefs>) -> Vec<Row> {
        let Some(client) = &self.bridge else {
            return Vec::new();
        };
        match client.status() {
            BridgeStatus::ConsentUnknown => {
                let mut row = Row::new("servers", "consent");
                SERVER_ICON.clone_into(&mut row.icon);
                vec![row]
            }
            BridgeStatus::Reconnecting | BridgeStatus::Unavailable => {
                let mut rows = vec![Row::new("servers", "unavailable")];
                rows.extend(self.listed_servers(prefs));
                rows
            }
            BridgeStatus::Ready => self.listed_servers(prefs),
            _ => Vec::new(),
        }
    }

    fn listed_servers(&self, prefs: &BTreeMap<String, LocationPrefs>) -> Vec<Row> {
        let Some(client) = &self.bridge else {
            return Vec::new();
        };
        self.locations
            .locations()
            .into_iter()
            .filter(|l| matches!(l.kind, LocationKind::Server { .. }))
            .map(|l| {
                let remote = client.location(&l.id);
                let mut row = Row::new("servers", "account");
                let start = prefs
                    .get(&l.id)
                    .and_then(|p| p.start_folder.clone())
                    .or_else(|| {
                        remote
                            .as_ref()
                            .map(|r| Uri::new(l.id.clone(), r.start_path.clone()))
                    })
                    .unwrap_or_else(|| Uri::root(l.id.clone()));
                row.uri = start.to_string();
                row.name = display_of(&l, prefs);
                row.status = status_name(l.status);
                row.attention = l.attention.clone().unwrap_or_default();
                row.connection = l.connection.name();
                l.connection.error().clone_into(&mut row.connection_error);
                SERVER_ICON.clone_into(&mut row.icon);
                row.place = l.url.clone().unwrap_or_default();
                if let Some(r) = &remote {
                    row.provider = provider_label(&r.provider);
                    row.host.clone_from(&r.host);
                }
                row.item_id = l.id;
                row
            })
            .collect()
    }

    fn nearby_rows(&self) -> Vec<Row> {
        let Some(client) = &self.bridge else {
            return Vec::new();
        };
        if client.status() != BridgeStatus::Ready {
            return Vec::new();
        }
        client
            .nearby()
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut row = Row::new("nearby", "nearby");
                row.name.clone_from(&n.name);
                row.provider = provider_label(&n.provider);
                row.host.clone_from(&n.host);
                row.uri = nearby_url(n);
                "image://theme/icon-m-wlan".clone_into(&mut row.icon);
                row.item_id = i.to_string();
                row
            })
            .collect()
    }

    pub fn purge_location_data(&self, location: &str) -> Result<()> {
        org::purge_location(&self.db, location)?;
        self.location_prefs.remove(location)?;
        self.home_layout.forget(location)?;
        self.dircache.invalidate_location(location)?;
        self.recent_searches.clear(location)?;
        if let Some(index) = &self.index {
            for root in index
                .store
                .roots()?
                .into_iter()
                .filter(|r| r.location == location)
            {
                index.store.remove_root(root.id)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn remembered_accounts(&self) -> Result<BTreeSet<String>> {
        let conn = self.db.lock();
        let mut found = BTreeSet::new();
        let mut stmt = conn.prepare("SELECT uri FROM favourites")?;
        let uris = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        found.extend(uris.iter().filter_map(|u| location_of(u)).map(str::to_owned));
        for sql in [
            "SELECT DISTINCT location_id FROM recents",
            "SELECT location_id FROM location_prefs",
            "SELECT DISTINCT item FROM home_layout",
        ] {
            let mut stmt = conn.prepare(sql)?;
            let ids = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            found.extend(ids);
        }
        found.retain(|id| id.starts_with("nv-account:"));
        Ok(found)
    }

    pub fn spawn_account_purge(self: &Arc<Self>, on_purged: impl Fn() + Send + Sync + 'static) {
        let Some(client) = self.bridge.clone() else {
            return;
        };
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut status = client.watch_status();
            let mut locations = client.watch_locations();
            let mut known: Option<BTreeSet<String>> = None;
            loop {
                let current = *status.borrow_and_update();
                let list = locations.borrow_and_update().clone();
                if purge_step(&weak, &client, current, &list, &mut known, &on_purged)
                    .await
                    .is_none()
                {
                    return;
                }
                tokio::select! {
                    changed = status.changed() => if changed.is_err() { return },
                    changed = locations.changed() => if changed.is_err() { return },
                }
            }
        });
    }

    pub fn recent_rows(&self, filter: &RecentsFilter) -> Result<Vec<RecentRow>> {
        let now = now_ms();
        let settings = self.settings();
        let thumbs = ThumbSettings::new(&settings);
        let all = RecentsFilter {
            limit: None,
            ..filter.clone()
        };
        let mut seen = BTreeSet::new();
        Ok(self
            .recents
            .list(&all)?
            .into_iter()
            .filter(|r| !self.known_gone(r))
            .filter(|r| seen.insert(r.uri.to_string()))
            .take(filter.limit.unwrap_or(usize::MAX))
            .map(|r| self.recent_row(r, now, settings.thumbnails_local, thumbs))
            .collect())
    }

    fn known_gone(&self, r: &Recent) -> bool {
        if let Some(path) = self.locations.to_local_path(&r.uri) {
            return std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        }
        if is_volume(&r.uri.location) {
            return true;
        }
        let (Some(folder), Some(name)) = (r.uri.parent(), r.uri.name()) else {
            return false;
        };
        match self.dircache.get(&folder) {
            Ok(Some(listing)) => {
                listing.fetched_ms >= r.at_ms && listing.entries.iter().all(|e| e.name != name)
            }
            _ => false,
        }
    }

    fn recent_row(&self, r: Recent, now: i64, shown: bool, thumbs: ThumbSettings) -> RecentRow {
        let folder = r.uri.parent().unwrap_or_else(|| r.uri.clone());
        let place = if r.kind == org::RecentKind::Transferred {
            self.location(&r.uri.location).map(|l| l.name).unwrap_or_default()
        } else {
            self.place_of(&folder)
        };
        RecentRow {
            id: r.id,
            uri: r.uri.to_string(),
            name: r.name,
            kind: r.kind.as_str(),
            place,
            at_ms: r.at_ms,
            date_group: DateGroup::at(r.at_ms, now),
            look: self.recent_look(&r.uri, AsOf::Recent(r.at_ms), shown, thumbs),
        }
    }
}

#[derive(Clone, Copy)]
enum AsOf<'a> {
    Entry(&'a Entry),
    Recent(i64),
    Unknown,
}

impl AsOf<'_> {
    fn on(self, address: String, local: Option<&Path>) -> String {
        match (self, local) {
            (AsOf::Entry(entry), _) => Stamp::of(entry).on(address),
            (_, Some(path)) => Stamp::of_file(path).on(address),
            (AsOf::Recent(at_ms), None) => format!("{address}#@{at_ms}"),
            (AsOf::Unknown, None) => address,
        }
    }
}

#[derive(Default)]
struct LocalRows {
    recents: Vec<Row>,
    favourites: Vec<Row>,
    device: Vec<Row>,
    android: Vec<Row>,
    prefs: BTreeMap<String, LocationPrefs>,
    layout: Layout,
}

pub(crate) fn drive_icon(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Card => "image://theme/icon-m-sd-card",
        DriveKind::Usb => "image://theme/icon-m-usb",
    }
}

fn unmounted_row(d: &Drive, words: &VolumeWords) -> Row {
    let mut row = Row::new("volumes", "volume");
    row.status = if d.locked { "locked" } else { "unmounted" };
    row.item_id = crate::volumes::location_id_of(OsStr::new(&d.mount_name()));
    row.name = if d.label.is_empty() {
        words.of(d.kind).to_owned()
    } else {
        d.label.clone()
    };
    drive_icon(d.kind).clone_into(&mut row.icon);
    row.total = d.size;
    row.drive.clone_from(&d.id);
    row
}

fn display_of(l: &Location, prefs: &BTreeMap<String, LocationPrefs>) -> String {
    prefs
        .get(&l.id)
        .and_then(|p| p.display_name.clone())
        .unwrap_or_else(|| l.name.clone())
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

async fn purge_step(
    weak: &Weak<Core>,
    client: &BridgeClient,
    status: BridgeStatus,
    list: &[crate::bridge::RemoteLocation],
    known: &mut Option<BTreeSet<String>>,
    on_purged: &impl Fn(),
) -> Option<()> {
    let core = weak.upgrade()?;
    if !matches!(status, BridgeStatus::Ready | BridgeStatus::Reconnecting) {
        return Some(());
    }
    if known.is_none() && status != BridgeStatus::Ready {
        return Some(());
    }
    let current = account_ids(list);
    let c = Arc::clone(&core);
    let mut seen = tokio::task::spawn_blocking(move || c.remembered_accounts())
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .unwrap_or_default();
    seen.extend(known.take().unwrap_or_default());
    let gone: Vec<String> = seen.difference(&current).cloned().collect();
    *known = Some(current);
    let mut removed = Vec::new();
    for id in gone {
        if client.is_removed(&id).await {
            removed.push(id);
        }
    }
    let gone = removed;
    if !gone.is_empty() {
        let c = Arc::clone(&core);
        tokio::task::spawn_blocking(move || {
            for id in gone {
                if let Err(e) = c.purge_location_data(&id) {
                    log::warn!("cannot purge a removed account: {e}");
                }
            }
        })
        .await
        .ok();
        on_purged();
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_folders_get_their_emblem_in_every_glyph_set() {
        let want = [
            ("user-documents", "file-folder-documents"),
            ("user-downloads", "file-folder-downloads"),
            ("user-pictures", "file-folder-pictures"),
            ("user-music", "file-folder-music"),
            ("user-videos", "file-folder-videos"),
            ("user-public", "file-folder-public"),
            ("user-playlists", "file-folder-playlists"),
            ("android-documents", "file-folder-documents"),
            ("android-download", "file-folder-downloads"),
            ("android-pictures", "file-folder-pictures"),
            ("android-dcim", "file-folder-camera"),
            ("android-music", "file-folder-music"),
            ("android-podcasts", "file-folder-podcasts"),
            ("android-movies", "file-folder-videos"),
        ];
        let ids: Vec<&str> = crate::locations::USER_FOLDERS
            .iter()
            .chain(crate::locations::ANDROID_FOLDERS.iter())
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(ids, want.map(|(id, _)| id));
        let icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qml/icons");
        for (id, icon) in want {
            assert_eq!(standard_folder_icon(id), icon, "{id}");
            for set in [28, 32, 80] {
                assert!(
                    icons.join(format!("{icon}-{set}.svg")).is_file(),
                    "{icon}-{set}.svg"
                );
            }
        }
        assert_eq!(standard_folder_icon("user-templates"), FOLDER_ICON);
    }

    #[test]
    fn file_systems_have_names() {
        for (magic, name) in [
            (0x2011_BAB0, "exFAT"),
            (0x4d44, "vfat"),
            (0x5346_544e, "NTFS"),
            (0x6573_5546, "FUSE"),
            (0xEF53, "ext4"),
            (0x9123_683E, "btrfs"),
            (0xF2F5_2010, "f2fs"),
            (0x5846_5342, "XFS"),
            (0x0102_1994, "tmpfs"),
            (1, ""),
        ] {
            assert_eq!(fs_kind_name(magic), name, "{magic:#x}");
        }
    }

    #[test]
    fn sizes_past_i64_are_capped() {
        assert_eq!(clamp_i64(5), 5);
        assert_eq!(clamp_i64(u64::MAX), i64::MAX);
    }

    #[test]
    fn provider_labels() {
        assert_eq!(provider_label("sftp"), "SFTP");
        assert_eq!(provider_label("smb"), "SMB");
        assert_eq!(provider_label("webdav"), "WebDAV");
        assert_eq!(provider_label("https"), "WebDAV");
        assert_eq!(provider_label("ftps"), "FTPS");
        assert_eq!(provider_label("weird"), "WEIRD");
    }

    #[test]
    fn nearby_urls_skip_default_ports() {
        let mut n = NearbyServer {
            name: "Mac".into(),
            provider: "smb".into(),
            host: "mac-mini.local".into(),
            port: 445,
        };
        assert_eq!(nearby_url(&n), "smb://mac-mini.local/");
        n.port = 4445;
        assert_eq!(nearby_url(&n), "smb://mac-mini.local:4445/");
        n.port = 0;
        assert_eq!(nearby_url(&n), "smb://mac-mini.local/");
        n.provider = "sftp".into();
        n.port = 22;
        assert_eq!(nearby_url(&n), "sftp://mac-mini.local/");
        n.port = 2222;
        assert_eq!(nearby_url(&n), "sftp://mac-mini.local:2222/");
    }

    #[test]
    fn locations_in_stored_uris() {
        assert_eq!(location_of("lautta://nv-account:1/a/b"), Some("nv-account:1"));
        assert_eq!(location_of("lautta://user-documents/"), Some("user-documents"));
        assert_eq!(location_of("file:///x"), None);
    }

    #[test]
    fn row_keys_tell_rows_apart() {
        let mut a = Row::new("favourites", "favourite");
        a.item_id = "1".into();
        let mut b = a.clone();
        assert_eq!(a.key(), b.key());
        b.item_id = "2".into();
        assert_ne!(a.key(), b.key());
    }
}
