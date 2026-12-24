// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{error_parts, Guard};
use crate::runtime::queued_callback;
use crate::runtime::{core, handle, spawn_then};
use lautta_core::app::Core;
use lautta_core::bridge::{BridgeStatus, FEATURE_STORAGE_SETTINGS};
use lautta_core::sys::InstalledBuild;
use lautta_core::{ErrorKind, Uri};
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QSingletonInit, QVariant, QVariantList};
use std::path::Path;
use std::sync::{Arc, Once, OnceLock};

static PURGE: Once = Once::new();
static RUNNING_BUILD: OnceLock<InstalledBuild> = OnceLock::new();

pub(crate) fn note_running_build(stamp: &Path) {
    RUNNING_BUILD.get_or_init(|| InstalledBuild::note(stamp));
}

fn program_replaced() -> bool {
    RUNNING_BUILD.get().is_some_and(InstalledBuild::replaced)
}

pub fn status_name(s: BridgeStatus) -> &'static str {
    match s {
        BridgeStatus::Absent => "absent",
        BridgeStatus::Connecting => "connecting",
        BridgeStatus::ConsentUnknown => "consentUnknown",
        BridgeStatus::Ready => "ready",
        BridgeStatus::Reconnecting => "reconnecting",
        BridgeStatus::Unavailable => "unavailable",
    }
}

fn is_outdated(status: BridgeStatus, replaced: bool) -> bool {
    replaced && matches!(status, BridgeStatus::Reconnecting | BridgeStatus::Unavailable)
}

const DEFAULT_PROVIDER: &str = "sftp";

#[derive(Default)]
struct Busy(Vec<String>);

impl Busy {
    fn begin(&mut self, drive: &str) {
        if !self.has(drive) {
            self.0.push(drive.to_owned());
        }
    }

    fn has(&self, drive: &str) -> bool {
        self.0.iter().any(|d| d == drive)
    }

    fn end(&mut self, drive: &str) {
        self.0.retain(|d| d != drive);
    }

    fn list(&self) -> QVariantList {
        self.0
            .iter()
            .map(|d| QVariant::from(QString::from(d.as_str())))
            .collect()
    }
}

#[derive(QObject, Default)]
pub struct Bridge {
    base: qt_base_class!(trait QObject),
    status: qt_property!(QString; NOTIFY statusChanged),
    statusChanged: qt_signal!(),
    version: qt_property!(QString; NOTIFY statusChanged),
    ready: qt_property!(bool; NOTIFY statusChanged),
    outdated: qt_property!(bool; NOTIFY statusChanged),
    storageSettings: qt_property!(bool; NOTIFY statusChanged),
    busyDrives: qt_property!(QVariantList; NOTIFY statusChanged),

    requestConsent: qt_method!(fn(&mut self)),
    addServer: qt_method!(fn(&mut self, provider: QString)),
    openStorageSettings: qt_method!(fn(&mut self)),
    mountDrive: qt_method!(fn(&mut self, drive: QString, name: QString)),
    unmountDrive: qt_method!(fn(&mut self, drive: QString, name: QString)),
    editAccount: qt_method!(fn(&mut self, location_uri: QString)),
    setDiscover: qt_method!(fn(&mut self, on: bool)),
    setForeground: qt_method!(fn(&mut self, foreground: bool)),
    poke: qt_method!(fn(&mut self)),

    mounted: qt_signal!(locationUri: QString),
    failed: qt_signal!(kind: QString, message: QString, subject: QString),

    guard: Guard,
    busy: Busy,
}

impl QSingletonInit for Bridge {
    fn init(&mut self) {
        let Some(core) = core() else { return };
        self.publish_status(&core);
        PURGE.call_once(|| {
            let core = core.clone();
            handle().spawn(async move { core.spawn_account_purge(super::store_changed) });
        });
        self.follow_status(core);
    }
}

impl Bridge {
    fn publish_status(&mut self, core: &Core) {
        let (status, version, storage) = match &core.bridge {
            Some(b) => (
                b.status(),
                b.bridge_version().unwrap_or_default(),
                b.offers(FEATURE_STORAGE_SETTINGS),
            ),
            None => (BridgeStatus::Absent, String::new(), false),
        };
        self.status = QString::from(status_name(status));
        self.ready = status == BridgeStatus::Ready;
        self.outdated = is_outdated(status, program_replaced());
        self.version = QString::from(version.as_str());
        self.storageSettings = storage;
        self.statusChanged();
    }

    fn follow_status(&mut self, core: Arc<Core>) {
        let Some(client) = core.bridge.clone() else {
            return;
        };
        let me = QPointer::from(&*self);
        let notify = queued_callback(move |core: Arc<Core>| {
            if let Some(b) = me.as_pinned() {
                b.borrow_mut().publish_status(&core);
            }
        });
        let mut stop = self.guard.subscribe();
        handle().spawn(async move {
            let mut status = client.watch_status();
            loop {
                tokio::select! {
                    r = status.changed() => if r.is_err() { return },
                    _ = stop.changed() => return,
                }
                notify(core.clone());
            }
        });
    }

    fn report(&self, e: &lautta_core::Error, subject: &str) {
        let (kind, message) = error_parts(e);
        self.failed(kind, message, QString::from(subject));
    }

    fn call<F>(&self, subject: String, f: impl FnOnce(Arc<Core>) -> F)
    where
        F: std::future::Future<Output = lautta_core::Result<()>> + Send + 'static,
    {
        let Some(core) = core() else { return };
        let me = QPointer::from(self);
        spawn_then(f(core), move |res| {
            if let (Err(e), Some(b)) = (res, me.as_pinned()) {
                b.borrow().report(&e, &subject);
            }
        });
    }

    fn drive_call<F>(&mut self, drive: String, subject: String, f: impl FnOnce(Arc<Core>) -> F)
    where
        F: std::future::Future<Output = lautta_core::Result<Option<Uri>>> + Send + 'static,
    {
        if self.busy.has(&drive) {
            return;
        }
        let Some(core) = core() else { return };
        self.busy.begin(&drive);
        self.publish_busy();
        let me = QPointer::from(&*self);
        spawn_then(f(core), move |res| {
            let Some(b) = me.as_pinned() else { return };
            b.borrow_mut().drive_done(&drive);
            let b = b.borrow();
            match res {
                Ok(Some(uri)) => b.mounted(QString::from(uri.to_string().as_str())),
                Ok(None) => {}
                Err(e) if e.kind == ErrorKind::Unsupported => {
                    b.failed(
                        "DriveUnreadable".into(),
                        e.message.as_str().into(),
                        subject.into(),
                    );
                }
                Err(e) => b.report(&e, &subject),
            }
        });
    }

    fn drive_done(&mut self, drive: &str) {
        self.busy.end(drive);
        self.publish_busy();
    }

    fn publish_busy(&mut self) {
        self.busyDrives = self.busy.list();
        self.statusChanged();
    }

    fn requestConsent(&mut self) {
        self.call(String::new(), |core| async move {
            match &core.bridge {
                Some(b) => b.request_consent().await,
                None => Ok(()),
            }
        });
    }

    fn addServer(&mut self, provider: QString) {
        let provider = match provider.to_string() {
            p if p.is_empty() => DEFAULT_PROVIDER.to_owned(),
            p => p,
        };
        self.call(String::new(), |core| async move {
            match &core.bridge {
                Some(b) => b.add_account(&provider).await,
                None => Ok(()),
            }
        });
    }

    fn openStorageSettings(&mut self) {
        self.call(String::new(), |core| async move {
            match &core.bridge {
                Some(b) => b.open_storage_settings().await,
                None => Ok(()),
            }
        });
    }

    fn mountDrive(&mut self, drive: QString, name: QString) {
        let drive = drive.to_string();
        self.drive_call(drive.clone(), name.to_string(), |core| async move {
            core.mount_drive(&drive).await.map(Some)
        });
    }

    fn unmountDrive(&mut self, drive: QString, name: QString) {
        let drive = drive.to_string();
        self.drive_call(drive.clone(), name.to_string(), |core| async move {
            core.unmount_drive(&drive).await.map(|()| None)
        });
    }

    fn editAccount(&mut self, location_uri: QString) {
        let id = location_id(&location_uri.to_string());
        self.call(name_of(&id), |core| async move {
            match &core.bridge {
                Some(b) => b.open_account_settings(&id).await,
                None => Ok(()),
            }
        });
    }

    fn setDiscover(&mut self, on: bool) {
        self.call(String::new(), |core| async move {
            match &core.bridge {
                Some(b) => b.discover(on).await,
                None => Ok(()),
            }
        });
    }

    fn setForeground(&mut self, foreground: bool) {
        if let Some(b) = core().and_then(|c| c.bridge.clone()) {
            b.set_foreground(foreground);
        }
    }

    fn poke(&mut self) {
        if let Some(b) = core().and_then(|c| c.bridge.clone()) {
            b.poke();
        }
    }
}

fn name_of(id: &str) -> String {
    core()
        .and_then(|c| c.location(id))
        .map(|l| l.name)
        .unwrap_or_default()
}

fn location_id(uri_or_id: &str) -> String {
    Uri::parse(uri_or_id)
        .map(|u| u.location)
        .unwrap_or_else(|_| uri_or_id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_names_are_the_documented_ones() {
        own_process!();
        assert_eq!(status_name(BridgeStatus::Absent), "absent");
        assert_eq!(status_name(BridgeStatus::ConsentUnknown), "consentUnknown");
        assert_eq!(status_name(BridgeStatus::Ready), "ready");
        assert_eq!(status_name(BridgeStatus::Reconnecting), "reconnecting");
        assert_eq!(status_name(BridgeStatus::Unavailable), "unavailable");
        assert_eq!(status_name(BridgeStatus::Connecting), "connecting");
    }

    #[test]
    fn an_updated_lautta_is_outdated_only_while_the_bridge_refuses_it() {
        own_process!();
        for status in [BridgeStatus::Reconnecting, BridgeStatus::Unavailable] {
            assert!(is_outdated(status, true));
            assert!(!is_outdated(status, false));
        }
        for status in [
            BridgeStatus::Ready,
            BridgeStatus::Absent,
            BridgeStatus::ConsentUnknown,
        ] {
            assert!(!is_outdated(status, true));
        }
    }

    #[test]
    fn installing_another_build_replaces_the_running_one() {
        own_process!();
        assert!(!program_replaced(), "nothing noted yet");
        let dir = tempfile::tempdir().unwrap();
        let stamp = dir.path().join("build");
        std::fs::write(&stamp, "one").unwrap();
        note_running_build(&stamp);
        assert!(!program_replaced());
        std::fs::write(&stamp, "two").unwrap();
        assert!(program_replaced());
    }

    #[test]
    fn a_drive_is_busy_once_until_its_call_ends() {
        own_process!();
        let names = |b: &Busy| b.0.clone();
        let mut busy = Busy::default();
        busy.begin("sda1");
        busy.begin("mmcblk1p1");
        busy.begin("sda1");
        assert_eq!(names(&busy), ["sda1", "mmcblk1p1"]);
        assert_eq!(busy.list().len(), 2);
        assert!(busy.has("sda1"));
        busy.end("sdb1");
        assert_eq!(
            names(&busy),
            ["sda1", "mmcblk1p1"],
            "an unknown drive changes nothing"
        );
        busy.end("sda1");
        assert_eq!(names(&busy), ["mmcblk1p1"]);
        assert!(!busy.has("sda1"));
        busy.end("mmcblk1p1");
        assert!(busy.list().is_empty());
    }

    #[test]
    fn locations_come_from_uris_or_ids() {
        own_process!();
        assert_eq!(location_id("lautta://nv-account:1/photos"), "nv-account:1");
        assert_eq!(location_id("nv-account:3"), "nv-account:3");
    }

    fn absent_bridge() -> (
        tempfile::TempDir,
        std::sync::Arc<lautta_core::app::Core>,
        std::path::PathBuf,
    ) {
        let home = tempfile::tempdir().unwrap();
        let paths = lautta_core::paths::AppPaths::new(home.path());
        let socket = paths.bridge_socket();
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let core = crate::runtime::init(paths).unwrap();
        crate::wait::eventually_blocking("a first look finds no bridge", || {
            looks(&core) >= 1 && status_of(&core) == BridgeStatus::Absent
        });
        (home, core, socket)
    }

    fn looks(core: &lautta_core::app::Core) -> u64 {
        core.bridge.as_ref().unwrap().socket_looks()
    }

    fn status_of(core: &lautta_core::app::Core) -> BridgeStatus {
        core.bridge.as_ref().unwrap().status()
    }

    #[test]
    fn a_poke_tries_a_failing_bridge_again_at_once() {
        own_process!();
        let (_home, core, socket) = absent_bridge();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                drop(conn);
            }
        });
        let attempts = || core.bridge.as_ref().unwrap().connection_attempts();
        for tried in 1..=6 {
            crate::wait::eventually_blocking("a failed try", || {
                attempts() >= tried && status_of(&core) == BridgeStatus::Absent
            });
            Bridge::default().poke();
        }
        crate::wait::eventually_blocking("one more try after the last wait", || attempts() >= 7);
    }

    fn stays_absent_for(core: &lautta_core::app::Core, ms: u64) -> bool {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        status_of(core) == BridgeStatus::Absent
    }

    #[test]
    fn in_the_background_the_app_does_not_look_for_the_bridge() {
        own_process!();
        let (_home, core, socket) = absent_bridge();
        let mut bridge = Bridge::default();
        bridge.setForeground(false);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let before = looks(&core);
        bridge.poke();
        assert!(stays_absent_for(&core, 300));
        assert_eq!(looks(&core), before, "looked for the bridge in the background");
        bridge.setForeground(true);
        crate::wait::eventually_blocking("bridge found", || {
            looks(&core) > before && status_of(&core) == BridgeStatus::Connecting
        });
    }
}
