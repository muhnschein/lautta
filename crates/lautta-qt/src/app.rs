// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::json::{from_json, json_value_to_qvariant, to_json};
use crate::runtime::{blocking_then, core, handle, spawn_then};
use cpp::cpp;
use lautta_core::app_directory::file_url;
use lautta_core::clipboard::{Clipboard, ClipboardMode};
use lautta_core::entry::Capabilities;
use lautta_core::locations::PathToCopy;
use lautta_core::mime::{category_of_name, viewer_of, Viewer};
use lautta_core::num::Num as _;
use lautta_core::org::RecentKind;
use lautta_core::settings::Settings;
use lautta_core::transfer::scheduler::is_bridge_location;
use lautta_core::trash::now_secs;
use lautta_core::volumes::VolumeWords;
use lautta_core::Uri;
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QSingletonInit};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use tokio::sync::oneshot;

cpp! {{
    #include <QtCore/QSysInfo>
}}

#[derive(QObject, Default)]
pub struct App {
    base: qt_base_class!(trait QObject),
    ready: qt_property!(bool; NOTIFY ready_changed),
    ready_changed: qt_signal!(),
    startError: qt_property!(QString; NOTIFY ready_changed),
    version: qt_property!(QString; CONST),
    monoFont: qt_property!(QString; CONST),
    settingsJson: qt_property!(QString; NOTIFY settingsJsonChanged),
    settingsJsonChanged: qt_signal!(),
    clipboardCount: qt_property!(i32; NOTIFY clipboard_changed),
    clipboardCut: qt_property!(bool; NOTIFY clipboard_changed),
    clipboard_changed: qt_signal!(),

    osName: qt_method!(fn(&self) -> QString),

    loadSettings: qt_method!(fn(&mut self, json: QString)),
    setting: qt_method!(fn(&self, key: QString) -> QVariant),
    setSetting: qt_method!(fn(&mut self, key: QString, value_json: QString) -> bool),
    setVolumeNames: qt_method!(fn(&self, card: QString, usb: QString, any: QString)),
    setFolderNames: qt_method!(fn(&self, names_json: QString)),
    setAppActive: qt_method!(fn(&self, active: bool)),
    setSearchOpen: qt_method!(fn(&self, open: bool)),

    clearingAppData: qt_property!(bool; NOTIFY clearingAppDataChanged),
    clearingAppDataChanged: qt_signal!(),
    clearAppData: qt_method!(fn(&mut self)),
    appDataCleared: qt_signal!(),
    appDataFailed: qt_signal!(kind: QString, message: QString),

    childUri: qt_method!(fn(&self, parent: QString, name: QString) -> QString),
    parentUri: qt_method!(fn(&self, uri: QString) -> QString),
    nameOf: qt_method!(fn(&self, uri: QString) -> QString),
    displayAddress: qt_method!(fn(&self, uri: QString) -> QString),
    pathKind: qt_method!(fn(&self, uri: QString) -> QString),
    pathToCopy: qt_method!(fn(&self, uri: QString) -> QString),
    locationName: qt_method!(fn(&self, uri: QString) -> QString),
    isLocal: qt_method!(fn(&self, uri: QString) -> bool),
    isFavourite: qt_method!(fn(&self, uri: QString) -> bool),
    isRemote: qt_method!(fn(&self, uri: QString) -> bool),
    canChange: qt_method!(fn(&self, uri: QString) -> bool),
    canAddTo: qt_method!(fn(&self, folder_uri: QString) -> bool),
    localUrl: qt_method!(fn(&self, uri: QString) -> QString),
    noteOpened: qt_method!(fn(&self, uri: QString)),
    categoryOf: qt_method!(fn(&self, name_or_uri: QString) -> QString),
    tileOf: qt_method!(fn(&self, uri: QString) -> QString),
    viewerFor: qt_method!(fn(&self, name_or_uri: QString, mime: QString) -> QString),
    checksumAlgorithms: qt_method!(fn(&self, group: QString) -> QString),
    isChecksumList: qt_method!(fn(&self, name_or_uri: QString) -> bool),

    copy: qt_method!(fn(&mut self, uris_json: QString) -> bool),
    cut: qt_method!(fn(&mut self, uris_json: QString) -> bool),
    clearClipboard: qt_method!(fn(&mut self)),
    canPasteInto: qt_method!(fn(&self, uri: QString) -> bool),
    clipboardJson: qt_method!(fn(&self) -> QString),
    takeClipboard: qt_method!(fn(&mut self) -> QString),

    prepareExternal: qt_method!(fn(&self, uri: QString) -> i32),
    cancelExternal: qt_method!(fn(&self, id: i32)),
    externalReady: qt_signal!(id: i32, uri: QString, fileUrl: QString),
    externalFailed: qt_signal!(id: i32, uri: QString, kind: QString, message: QString),

    external: RefCell<HashMap<i32, oneshot::Sender<()>>>,
    next_external: Cell<i32>,
    clipboard: Clipboard,
    clipboard_hold: lautta_core::app_archives::ArchiveHold,
}

lautta_core::opaque_debug!(App);

impl QSingletonInit for App {
    fn init(&mut self) {
        self.version = QString::from(env!("CARGO_PKG_VERSION"));
        self.monoFont = QString::from(lautta_core::fonts::MONO_FAMILY);
        match core() {
            Some(core) => {
                self.ready = true;
                self.settingsJson = QString::from(to_json(&core.settings().to_map()).as_str());
            }
            None => {
                self.startError = QString::from(crate::runtime::start_error().as_str());
            }
        }
    }
}

fn parse_uri(s: &QString) -> Option<Uri> {
    Uri::parse(&s.to_string()).ok()
}

fn path_to_copy(uri: &QString) -> Option<PathToCopy> {
    let (core, uri) = (core()?, parse_uri(uri)?);
    core.locations.path_to_copy(&uri)
}

fn parse_uris(json: &QString) -> Option<Vec<Uri>> {
    let list: Vec<String> = from_json(&json.to_string())?;
    list.iter().map(|s| Uri::parse(s).ok()).collect()
}

#[must_use]
pub fn viewer_name(v: Viewer) -> &'static str {
    match v {
        Viewer::Image => "image",
        Viewer::Text => "text",
        Viewer::Markdown => "markdown",
        Viewer::Prose => "prose",
        Viewer::Audio => "audio",
        Viewer::Video => "video",
        Viewer::Archive => "archive",
        Viewer::Pdf => "pdf",
        Viewer::External => "external",
    }
}

fn name_part(s: &str) -> Vec<u8> {
    match Uri::parse(s) {
        Ok(u) => u.name().map(<[u8]>::to_vec).unwrap_or_default(),
        Err(_) => s.as_bytes().to_vec(),
    }
}

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl App {
    fn osName(&self) -> QString {
        cpp!(unsafe [] -> QString as "QString" { return QSysInfo::prettyProductName(); })
    }

    fn loadSettings(&mut self, json: QString) {
        let Some(core) = core() else { return };
        let map = from_json(&json.to_string()).unwrap_or_default();
        core.apply_settings(Settings::from_map(&map));
        self.publish_settings();
        handle().spawn_blocking(move || {
            if let Err(e) = core.tidy_trash(now_secs()) {
                log::warn!("tidying the Trash failed: {e}");
            }
        });
    }

    fn clearAppData(&mut self) {
        let Some(core) = core() else { return };
        self.set_clearing_app_data(true);
        let me = QPointer::from(&*self);
        blocking_then(
            move || core.clear_app_data(),
            move |res| {
                let Some(app) = me.as_pinned() else { return };
                let mut app = app.borrow_mut();
                app.set_clearing_app_data(false);
                match res {
                    Ok(()) => {
                        app.loadSettings(QString::from("{}"));
                        app.appDataCleared();
                    }
                    Err(e) => {
                        app.appDataFailed(QString::from(e.kind.name()), QString::from(e.message.as_str()));
                    }
                }
            },
        );
    }

    fn set_clearing_app_data(&mut self, clearing: bool) {
        self.clearingAppData = clearing;
        self.clearingAppDataChanged();
    }

    fn setAppActive(&self, active: bool) {
        if let Some(core) = core() {
            core.set_app_active(active);
        }
    }

    fn setSearchOpen(&self, open: bool) {
        if let Some(core) = core() {
            core.index_set_conditions(|c| c.search_open = open);
        }
    }

    fn setVolumeNames(&self, card: QString, usb: QString, any: QString) {
        if let Some(core) = core() {
            core.locations.set_volume_words(VolumeWords {
                card: card.to_string(),
                usb: usb.to_string(),
                any: any.to_string(),
            });
        }
    }

    fn setFolderNames(&self, names_json: QString) {
        if let (Some(core), Some(names)) = (core(), from_json(&names_json.to_string())) {
            core.locations.set_folder_names(names);
        }
    }

    fn publish_settings(&mut self) {
        if let Some(core) = core() {
            self.settingsJson = QString::from(to_json(&core.settings().to_map()).as_str());
            self.settingsJsonChanged();
        }
    }

    fn setting(&self, key: QString) -> QVariant {
        let Some(core) = core() else {
            return QVariant::default();
        };
        core.settings()
            .to_map()
            .get(&key.to_string())
            .map(json_value_to_qvariant)
            .unwrap_or_default()
    }

    fn setSetting(&mut self, key: QString, value_json: QString) -> bool {
        let Some(core) = core() else { return false };
        let Some(value) = from_json::<serde_json::Value>(&value_json.to_string()) else {
            return false;
        };
        let mut settings = core.settings();
        if !settings.set(&key.to_string(), value) {
            return false;
        }
        core.apply_settings(settings);
        core.index_kick();
        self.publish_settings();
        true
    }

    fn childUri(&self, parent: QString, name: QString) -> QString {
        parse_uri(&parent)
            .and_then(|p| p.join(name.to_string().as_bytes()).ok())
            .map(|u| QString::from(u.to_string().as_str()))
            .unwrap_or_default()
    }

    fn parentUri(&self, uri: QString) -> QString {
        parse_uri(&uri)
            .and_then(|u| u.parent())
            .map(|u| QString::from(u.to_string().as_str()))
            .unwrap_or_default()
    }

    fn nameOf(&self, uri: QString) -> QString {
        let Some(u) = parse_uri(&uri) else {
            return QString::default();
        };
        match u.name() {
            Some(n) => QString::from(String::from_utf8_lossy(n).as_ref()),
            None => self.locationName(uri),
        }
    }

    fn displayAddress(&self, uri: QString) -> QString {
        match (core(), parse_uri(&uri)) {
            (Some(core), Some(u)) => QString::from(core.locations.display_address(&u).as_str()),
            _ => QString::default(),
        }
    }

    fn pathKind(&self, uri: QString) -> QString {
        QString::from(match path_to_copy(&uri) {
            Some(PathToCopy::Local(_)) => "local",
            Some(PathToCopy::Server(_)) => "server",
            None => "",
        })
    }

    fn pathToCopy(&self, uri: QString) -> QString {
        match path_to_copy(&uri) {
            Some(PathToCopy::Local(text) | PathToCopy::Server(text)) => QString::from(text.as_str()),
            None => QString::default(),
        }
    }

    fn locationName(&self, uri: QString) -> QString {
        let loc = parse_uri(&uri).map_or_else(|| uri.to_string(), |u| u.location);
        core()
            .and_then(|c| c.locations.name(&loc))
            .map(|name| QString::from(name.as_str()))
            .unwrap_or_default()
    }

    fn isLocal(&self, uri: QString) -> bool {
        matches!((core(), parse_uri(&uri)), (Some(c), Some(u)) if c.locations.to_local_path(&u).is_some())
    }

    fn isFavourite(&self, uri: QString) -> bool {
        matches!((core(), parse_uri(&uri)), (Some(c), Some(u)) if c.favourites.is_favourite(&u).unwrap_or(false))
    }

    fn isRemote(&self, uri: QString) -> bool {
        parse_uri(&uri).is_some_and(|u| is_bridge_location(&u.location))
    }

    fn canChange(&self, uri: QString) -> bool {
        let (Some(c), Some(u)) = (core(), parse_uri(&uri)) else {
            return false;
        };
        let flags = c.capability_flags(&u.location);
        let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        Capabilities::with(&flags).changeable()
    }

    fn canAddTo(&self, folder_uri: QString) -> bool {
        matches!((core(), parse_uri(&folder_uri)), (Some(c), Some(u)) if c.may_add_to(&u))
    }

    fn noteOpened(&self, uri: QString) {
        if let (Some(core), Some(u)) = (core(), parse_uri(&uri)) {
            core.note_viewed(&u, RecentKind::Opened);
        }
    }

    fn localUrl(&self, uri: QString) -> QString {
        match (core(), parse_uri(&uri)) {
            (Some(c), Some(u)) => c
                .locations
                .to_local_path(&u)
                .filter(|p| !lautta_core::provider::local::is_special_file(p))
                .map(|p| QString::from(file_url(&p).as_str()))
                .unwrap_or_default(),
            _ => QString::default(),
        }
    }

    fn categoryOf(&self, name_or_uri: QString) -> QString {
        QString::from(category_of_name(&name_part(&name_or_uri.to_string())).icon_name())
    }

    fn tileOf(&self, uri: QString) -> QString {
        match (core(), parse_uri(&uri)) {
            (Some(c), Some(u)) => QString::from(to_json(&c.file_tile(&u, &c.settings())).as_str()),
            _ => QString::default(),
        }
    }

    fn checksumAlgorithms(&self, group: QString) -> QString {
        QString::from(crate::checksum::algorithms_json(&group.to_string()).as_str())
    }

    fn isChecksumList(&self, name_or_uri: QString) -> bool {
        crate::checksum::is_checksum_list(&name_or_uri.to_string())
    }

    fn viewerFor(&self, name_or_uri: QString, mime: QString) -> QString {
        let local = match (core(), parse_uri(&name_or_uri)) {
            (Some(c), Some(u)) => c.locations.to_local_path(&u),
            _ => None,
        };
        let name = name_part(&name_or_uri.to_string());
        let viewer = viewer_of(&name, &mime.to_string(), local.as_deref());
        QString::from(viewer_name(viewer))
    }

    fn set_clipboard(&mut self, mode: ClipboardMode, uris_json: QString) -> bool {
        let Some(uris) = parse_uris(&uris_json) else {
            return false;
        };
        let ok = self.clipboard.set(mode, uris).is_ok();
        self.publish_clipboard();
        ok
    }

    fn publish_clipboard(&mut self) {
        let source = self.clipboard.contents().map(|c| c.source.location.clone());
        self.clipboard_hold = match (core(), source) {
            (Some(core), Some(location)) => {
                let _runtime = handle().enter();
                core.hold_archive(&location)
            }
            _ => lautta_core::app_archives::ArchiveHold::default(),
        };
        let (count, cut) = match self.clipboard.contents() {
            Some(c) => (c.items.len().to_i32(), c.mode == ClipboardMode::Cut),
            None => (0, false),
        };
        self.clipboardCount = count;
        self.clipboardCut = cut;
        self.clipboard_changed();
    }

    fn copy(&mut self, uris_json: QString) -> bool {
        self.set_clipboard(ClipboardMode::Copy, uris_json)
    }

    fn cut(&mut self, uris_json: QString) -> bool {
        self.set_clipboard(ClipboardMode::Cut, uris_json)
    }

    fn clearClipboard(&mut self) {
        self.clipboard.clear();
        self.publish_clipboard();
    }

    fn canPasteInto(&self, uri: QString) -> bool {
        parse_uri(&uri).is_some_and(|u| !self.clipboard.is_empty() && self.clipboard.can_paste_into(&u))
    }

    fn clipboardJson(&self) -> QString {
        let items: Vec<String> = self
            .clipboard
            .contents()
            .map(|c| c.items.iter().map(Uri::to_string).collect())
            .unwrap_or_default();
        QString::from(to_json(&items).as_str())
    }

    fn takeClipboard(&mut self) -> QString {
        let taken = self.clipboard.take();
        self.publish_clipboard();
        let value = taken.map(|c| {
            serde_json::json!({
                "cut": c.mode == ClipboardMode::Cut,
                "items": c.items.iter().map(Uri::to_string).collect::<Vec<_>>(),
            })
        });
        QString::from(to_json(&value).as_str())
    }

    fn prepareExternal(&self, uri: QString) -> i32 {
        let (Some(core), Some(u)) = (core(), parse_uri(&uri)) else {
            return 0;
        };
        let id = self.next_external.get().checked_add(1).unwrap_or(1);
        self.next_external.set(id);
        let (cancel, cancelled) = oneshot::channel::<()>();
        self.external.borrow_mut().insert(id, cancel);
        let me = QPointer::from(self);
        let key = uri;
        spawn_then(
            async move {
                if let Some(path) = core.locations.to_local_path(&u) {
                    return Ok(path);
                }
                let provider = core.provider(&u.location)?;
                let until = async move {
                    cancelled.await.ok();
                };
                let copy = core
                    .working_copies
                    .open_for_view_until(provider.as_ref(), &u, until)
                    .await?;
                Ok::<_, lautta_core::Error>(copy.local_path)
            },
            move |res| {
                let Some(app) = me.as_pinned() else { return };
                let app = app.borrow();
                if app.external.borrow_mut().remove(&id).is_none() {
                    return;
                }
                match res {
                    Ok(path) => app.externalReady(id, key, QString::from(file_url(&path).as_str())),
                    Err(e) => app.externalFailed(
                        id,
                        key,
                        QString::from(e.kind.name()),
                        QString::from(e.message.as_str()),
                    ),
                }
            },
        );
        id
    }

    fn cancelExternal(&self, id: i32) {
        let cancel = self.external.borrow_mut().remove(&id);
        if let Some(cancel) = cancel {
            cancel.send(()).ok();
        }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn the_system_goes_by_its_full_name_and_version() {
        let release = std::fs::read_to_string("/etc/os-release").unwrap();
        let name = release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .unwrap()
            .trim_matches('"');
        assert_eq!(App::default().osName().to_string(), name);
    }

    #[test]
    fn an_opened_file_is_kept_in_recents_as_opened() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        App::default().noteOpened(QString::from("lautta://user-documents/a.txt"));
        let kept: Vec<_> = core
            .recents
            .list(&lautta_core::org::RecentsFilter::default())
            .unwrap()
            .into_iter()
            .map(|r| (r.uri.to_string(), r.kind))
            .collect();
        assert_eq!(
            kept,
            [("lautta://user-documents/a.txt".to_owned(), RecentKind::Opened)]
        );
    }

    #[test]
    fn activity_search_and_volume_words_reach_the_core() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let index = core.index.as_ref().unwrap();
        let app = App::default();
        app.setVolumeNames(
            QString::from("Card"),
            QString::from("Stick"),
            QString::from("Drive"),
        );
        let words = core.locations.volume_words();
        assert_eq!([&words.card, &words.usb, &words.any], ["Card", "Stick", "Drive"]);
        app.setSearchOpen(true);
        assert!(index.conditions().search_open);
        app.setAppActive(true);
        assert!(index.conditions().app_active);
        let trims = core.heap_trims();
        app.setAppActive(false);
        assert!(!index.conditions().app_active);
        assert_eq!(core.heap_trims(), trims + 1);
        app.setSearchOpen(false);
        assert!(!index.conditions().search_open);
    }
}
