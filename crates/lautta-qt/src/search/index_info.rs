// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::home::Guard;
use crate::json::to_json;
use crate::runtime::queued_callback;
use crate::runtime::{core, handle};
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use serde::Serialize;

#[derive(Serialize)]
struct Line {
    location: String,
    name: String,
    local: bool,
    kind: &'static str,
    state: &'static str,
    names: i64,
    #[serde(rename = "checkedMs")]
    checked_ms: i64,
    wanted: bool,
}

#[derive(QObject, Default)]
pub struct IndexInfo {
    base: qt_base_class!(trait QObject),
    statusJson: qt_property!(QString; NOTIFY changed),
    running: qt_property!(bool; NOTIFY changed),
    changed: qt_signal!(),

    refresh: qt_method!(fn(&mut self)),
    setServerIndexed: qt_method!(fn(&mut self, location: QString, on: bool)),
    following: bool,
    guard: Guard,
}

fn kind_of(core: &lautta_core::app::Core, location: &str) -> &'static str {
    use lautta_core::locations::LocationKind;
    match core.locations.get(location).map(|l| l.kind) {
        Some(LocationKind::Volume) => "volume",
        Some(LocationKind::Server { .. }) => "server",
        _ => "device",
    }
}

fn line_state(s: &lautta_core::app_index::IndexStatus) -> &'static str {
    if s.no_space {
        "nospace"
    } else if s.waits_for_wifi {
        "wifi"
    } else {
        s.state.name()
    }
}

fn lines(core: &lautta_core::app::Core) -> Vec<Line> {
    let mut out: Vec<Line> = core
        .index_status()
        .into_iter()
        .map(|s| Line {
            state: line_state(&s),
            kind: kind_of(core, &s.location),
            location: s.location,
            name: s.name,
            local: s.local,
            names: s.names,
            checked_ms: s.checked_ms.unwrap_or(-1),
            wanted: true,
        })
        .collect();
    for l in core.locations.locations() {
        let server = matches!(l.kind, lautta_core::locations::LocationKind::Server { .. });
        if server && !out.iter().any(|x| x.location == l.id) {
            out.push(Line {
                kind: "server",
                location: l.id,
                name: l.name,
                local: false,
                state: "off",
                names: 0,
                checked_ms: -1,
                wanted: false,
            });
        }
    }
    out
}

impl IndexInfo {
    fn refresh(&mut self) {
        let Some(core) = core() else { return };
        self.statusJson = QString::from(to_json(&lines(&core)).as_str());
        self.running = core
            .index
            .as_ref()
            .is_some_and(|i| i.running().is_some() || i.servers_running());
        self.changed();
        if !self.following {
            self.following = true;
            self.follow();
        }
    }

    fn follow(&mut self) {
        let Some(core) = core() else { return };
        let Some(index) = &core.index else { return };
        let mut changes = index.subscribe();
        let mut stop = self.guard.subscribe();
        let me = QPointer::from(&*self);
        let post = queued_callback(move |()| {
            if let Some(info) = me.as_pinned() {
                info.borrow_mut().refresh();
            }
        });
        handle().spawn(async move {
            loop {
                tokio::select! {
                    r = changes.changed() => if r.is_err() { return },
                    _ = stop.changed() => return,
                }
                post(());
            }
        });
    }

    fn setServerIndexed(&mut self, location: QString, on: bool) {
        let Some(core) = core() else { return };
        let id = location.to_string();
        let mut prefs = core
            .location_prefs
            .get(&id)
            .unwrap_or_else(|_| lautta_core::settings::LocationPrefs::new(&id));
        prefs.index_names = on;
        if core.location_prefs.set(&prefs).is_ok() {
            core.index_forget_unwanted();
            core.index_restart();
        }
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lautta_core::app_index::IndexStatus;
    use lautta_core::index::store::RootState;

    fn shown(info: &QObjectBox<IndexInfo>) -> Vec<serde_json::Value> {
        serde_json::from_str(&info.pinned().borrow().statusJson.to_string()).unwrap()
    }

    fn lines_of<'a>(lines: &'a [serde_json::Value], location: &str) -> Vec<&'a serde_json::Value> {
        lines.iter().filter(|l| l["location"] == location).collect()
    }

    #[test]
    fn each_place_shows_once_with_its_kind() {
        own_process!();
        use lautta_core::locations::{Location, LocationKind};
        use lautta_core::provider::memory::MemoryProvider;
        use std::sync::Arc;
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("Documents")).unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let server = LocationKind::Server {
            provider: "sftp".into(),
        };
        core.locations.register(
            Location::remote("nv-qt-info", server, "NAS", None),
            Arc::new(MemoryProvider::default()),
        );
        core.locations.register(
            Location::local(
                "vol-qt-info",
                LocationKind::Volume,
                "Card",
                home.path().join("card"),
            ),
            Arc::new(MemoryProvider::default()),
        );
        let info = QObjectBox::new(IndexInfo::default());
        info.pinned().borrow_mut().refresh();
        let lines = shown(&info);
        let nas = lines_of(&lines, "nv-qt-info");
        assert_eq!(nas.len(), 1, "{lines:?}");
        assert_eq!(
            (
                &nas[0]["kind"],
                &nas[0]["state"],
                &nas[0]["wanted"],
                &nas[0]["checkedMs"]
            ),
            (&"server".into(), &"off".into(), &false.into(), &(-1).into())
        );
        let docs = lines_of(&lines, "user-documents");
        assert_eq!(docs.len(), 1, "{lines:?}");
        assert_eq!(
            (&docs[0]["kind"], &docs[0]["checkedMs"]),
            (&"device".into(), &(-1).into())
        );
        let card = lines_of(&lines, "vol-qt-info");
        assert_eq!(card.len(), 1, "{lines:?}");
        assert_eq!(card[0]["kind"], "volume");
        info.pinned()
            .borrow_mut()
            .setServerIndexed(QString::from("nv-qt-info"), true);
        let lines = shown(&info);
        let nas = lines_of(&lines, "nv-qt-info");
        assert_eq!(nas.len(), 1, "{lines:?}");
        assert_eq!(
            (&nas[0]["kind"], &nas[0]["wanted"]),
            (&"server".into(), &true.into())
        );
    }

    #[test]
    fn a_dropped_status_object_stops_following_the_index() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let index = core.index.as_ref().unwrap();
        let before = index.followers();
        let infos: Vec<_> = (0..20)
            .map(|_| {
                let info = QObjectBox::new(IndexInfo::default());
                info.pinned().borrow_mut().refresh();
                info
            })
            .collect();
        assert_eq!(index.followers(), before + 20);
        drop(infos);
        handle().block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while index.followers() > before {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{} still follow", index.followers() - before));
        });
    }

    #[test]
    fn a_full_index_shows_before_waiting_for_wifi_and_the_stored_state() {
        own_process!();
        let status = |state, waits_for_wifi, no_space| IndexStatus {
            location: "nv-nas".into(),
            name: "NAS".into(),
            local: false,
            state,
            names: 0,
            checked_ms: None,
            waits_for_wifi,
            no_space,
        };
        assert_eq!(line_state(&status(RootState::Failed, true, true)), "nospace");
        assert_eq!(line_state(&status(RootState::Pending, true, false)), "wifi");
        assert_eq!(line_state(&status(RootState::Crawling, false, false)), "crawling");
    }

    #[test]
    fn a_crawl_of_the_phone_alone_shows_as_running() {
        own_process!();
        use lautta_core::locations::{Location, LocationKind};
        use lautta_core::provider::memory::MemoryProvider;
        use std::sync::Arc;
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let card = MemoryProvider::default();
        card.add_file("/a.txt", b"a", 1_000);
        let (release, held) = std::sync::mpsc::channel::<()>();
        card.call_on_next("list", "/", move || {
            let _ = held.recv();
        });
        core.locations.register(
            Location::local(
                "vol-qt-run",
                LocationKind::Volume,
                "Card",
                home.path().join("card"),
            ),
            Arc::new(card),
        );
        core.index_set_conditions(|c| {
            c.app_active = false;
            c.index_on_charger = true;
            c.charging = true;
            c.battery = Some(90);
            c.network = lautta_core::bridge::Network::Offline;
        });
        let index = core.index.as_ref().unwrap();
        crate::wait::eventually_blocking("crawl running", || index.running().is_some());
        assert!(!index.servers_running());
        let info = QObjectBox::new(IndexInfo::default());
        info.pinned().borrow_mut().refresh();
        assert!(info.pinned().borrow().running);
        let _ = release.send(());
    }
}
