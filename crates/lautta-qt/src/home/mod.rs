// SPDX-License-Identifier: LGPL-2.1-or-later

mod bridge;
mod favourites;
mod layout;
mod locations;
mod recents;
mod textthumb;

pub(crate) use bridge::note_running_build;

use crate::runtime::handle;
use crate::runtime::queued_callback;
use cpp::cpp;
use lautta_core::app::Core;
use lautta_core::num::Num as _;
use qmetaobject::prelude::*;
use qmetaobject::QPointer;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Cell {
    Str(String),
    Int(i64),
    Bool(bool),
}

impl Cell {
    pub(crate) fn s(v: &str) -> Self {
        Self::Str(v.to_owned())
    }

    fn variant(&self) -> QVariant {
        match self {
            Self::Str(s) => QVariant::from(QString::from(s.as_str())),
            Self::Int(i) => QVariant::from(*i),
            Self::Bool(b) => QVariant::from(*b),
        }
    }
}

cpp! {{
    #include <QtCore/QCoreApplication>
    #include <QtCore/QEvent>
    #include <QtCore/QEventLoop>
}}

#[allow(clippy::disallowed_methods)]
pub fn pump_events(ms: i32) {
    let until = lautta_core::sys::later(
        std::time::Instant::now(),
        Duration::from_millis(u64::try_from(ms).unwrap_or(0)),
    );
    while std::time::Instant::now() < until {
        cpp!(unsafe [] {
            QCoreApplication::processEvents(QEventLoop::AllEvents, 5);
            QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
        });
        std::thread::sleep(Duration::from_millis(2));
    }
}

const FIRST_ROLE: i32 = 0x100;

pub(crate) fn role_names(names: &[&str]) -> HashMap<i32, QByteArray> {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| (FIRST_ROLE.saturating_add(i.to_i32()), QByteArray::from(*n)))
        .collect()
}

pub(crate) fn cell_data(rows: &[Vec<Cell>], row: i32, role: i32) -> QVariant {
    let Ok(row) = usize::try_from(row) else {
        return QVariant::default();
    };
    let Ok(col) = usize::try_from(role.saturating_sub(FIRST_ROLE)) else {
        return QVariant::default();
    };
    rows.get(row)
        .and_then(|r| r.get(col))
        .map(Cell::variant)
        .unwrap_or_default()
}

pub(crate) struct Guard(watch::Sender<()>);

impl Default for Guard {
    fn default() -> Self {
        Self(watch::channel(()).0)
    }
}

impl Guard {
    pub(crate) fn subscribe(&self) -> watch::Receiver<()> {
        self.0.subscribe()
    }
}

static STORE: OnceLock<watch::Sender<u64>> = OnceLock::new();

fn store_channel() -> &'static watch::Sender<u64> {
    STORE.get_or_init(|| watch::channel(0).0)
}

pub(crate) fn store_changed() {
    store_channel().send_modify(|g| *g = (*g).saturating_add(1));
}

pub(crate) fn store_subscribe() -> watch::Receiver<u64> {
    store_channel().subscribe()
}

const SETTLE: Duration = Duration::from_millis(80);

pub(crate) fn watch_sources<T: QObject + 'static>(
    me: QPointer<T>,
    core: &Arc<Core>,
    guard: &Guard,
    on_change: fn(&mut T),
) {
    let notify = queued_callback(move |()| {
        if let Some(model) = me.as_pinned() {
            on_change(&mut model.borrow_mut());
        }
    });
    handle().spawn(source_changes(core, guard, move || notify(())));
}

fn source_changes(
    core: &Core,
    guard: &Guard,
    notify: impl Fn() + Send + 'static,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let mut stop = guard.subscribe();
    let mut locations = core.locations.subscribe();
    let mut store = store_subscribe();
    let mut status = core
        .bridge
        .as_ref()
        .map(lautta_core::bridge::BridgeClient::watch_status);
    let mut nearby = core
        .bridge
        .as_ref()
        .map(lautta_core::bridge::BridgeClient::watch_nearby);
    let mut drives = core
        .bridge
        .as_ref()
        .map(lautta_core::bridge::BridgeClient::watch_drives);
    async move {
        loop {
            tokio::select! {
                r = locations.changed() => if r.is_err() { return },
                r = store.changed() => if r.is_err() { return },
                ok = changed(&mut status) => if !ok { return },
                ok = changed(&mut nearby) => if !ok { return },
                ok = changed(&mut drives) => if !ok { return },
                _ = stop.changed() => return,
            }
            tokio::time::sleep(SETTLE).await;
            locations.borrow_and_update();
            store.borrow_and_update();
            notify();
        }
    }
}

async fn changed<T>(rx: &mut Option<watch::Receiver<T>>) -> bool {
    match rx {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

pub(crate) fn error_parts(e: &lautta_core::Error) -> (QString, QString) {
    (QString::from(e.kind.name()), QString::from(e.message.as_str()))
}

pub fn register() {
    let uri = crate::qml_uri();
    qmetaobject::qml_register_singleton_type::<bridge::Bridge>(&uri, 1, 0, &crate::cstr("Bridge"));
    qml_register_type::<locations::LocationsModel>(&uri, 1, 0, &crate::cstr("LocationsModel"));
    qml_register_type::<favourites::FavouritesModel>(&uri, 1, 0, &crate::cstr("FavouritesModel"));
    qml_register_type::<recents::RecentsModel>(&uri, 1, 0, &crate::cstr("RecentsModel"));
    qml_register_type::<textthumb::TextThumb>(&uri, 1, 0, &crate::cstr("TextThumb"));
    qml_register_type::<layout::HomeLayoutModel>(&uri, 1, 0, &crate::cstr("HomeLayoutModel"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_numbered_from_the_user_role() {
        own_process!();
        let names = role_names(&["a", "b"]);
        assert_eq!(names[&FIRST_ROLE].to_string(), "a");
        assert_eq!(names[&(FIRST_ROLE + 1)].to_string(), "b");
    }

    #[test]
    fn cells_become_plain_values() {
        own_process!();
        let rows = vec![vec![Cell::s("x"), Cell::Int(7), Cell::Bool(true)]];
        assert_eq!(cell_data(&rows, 0, FIRST_ROLE).to_qstring().to_string(), "x");
        assert_eq!(cell_data(&rows, 0, FIRST_ROLE + 1).to_int(), 7);
        assert!(cell_data(&rows, 0, FIRST_ROLE + 2).to_bool());
        assert!(!cell_data(&rows, 1, FIRST_ROLE).is_valid());
        assert!(!cell_data(&rows, 0, FIRST_ROLE + 3).is_valid());
        assert!(!cell_data(&rows, -1, FIRST_ROLE).is_valid());
        assert!(!cell_data(&rows, 0, 3).is_valid());
    }

    #[test]
    fn a_change_made_before_the_watch_first_runs_is_seen() {
        use lautta_core::locations::{Location, LocationKind, LocationRegistry};

        use lautta_core::paths::AppPaths;

        use lautta_core::provider::memory::MemoryProvider;

        own_process!();
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let registry = LocationRegistry::with_media_root(paths.clone(), dir.path().join("media"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let core = Core::open_with(paths, registry).await.unwrap();
            let guard = Guard::default();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let watching = source_changes(&core, &guard, move || {
                tx.send(()).ok();
            });
            core.locations.register(
                Location::remote(
                    "nv-qt-watch",
                    LocationKind::Server {
                        provider: "sftp".into(),
                    },
                    "NAS",
                    None,
                ),
                Arc::new(MemoryProvider::default()),
            );
            tokio::spawn(watching);
            tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("the change is seen")
                .expect("the watch runs");
        });
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_core_sends_no_change() {
        use lautta_core::locations::LocationRegistry;
        use lautta_core::paths::AppPaths;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let registry = LocationRegistry::with_media_root(paths.clone(), dir.path().join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        let guard = Guard::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(source_changes(&core, &guard, move || {
            tx.send(()).ok();
        }));
        tokio::time::sleep(Duration::from_mins(1)).await;
        assert!(rx.try_recv().is_err(), "a change was sent with nothing changed");
    }

    #[test]
    fn store_changes_are_signalled() {
        own_process!();
        let mut rx = store_subscribe();
        store_changed();
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        assert!(!rx.has_changed().unwrap());
    }
}
