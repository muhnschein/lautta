// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{error_parts, parse_uri, parse_uris};
use crate::json::{from_json, to_json};
use crate::runtime::{core, spawn_then};
use lautta_core::app::{Core, Started};
use lautta_core::app_archives::ArchiveHold;
use lautta_core::app_operations::{parse_choice, ConflictEntry, DeleteSummary, PendingPlans, StartOptions};
use lautta_core::compress::{ArchiveKind, CompressOptions};
use lautta_core::ops::{OperationKind, Plan};
use lautta_core::password::{self, Password};
use lautta_core::{Error, ErrorKind, Result, Uri};
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QSingletonInit};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

enum Launched {
    Transfer(i64),
    Summary(Box<Plan>, String),
}

#[derive(Default)]
struct State {
    jobs: HashMap<i64, Arc<AtomicBool>>,
    pages: HashMap<String, Vec<ArchiveHold>>,
    opened: HashMap<String, ArchiveHold>,
    opening: HashMap<i32, tokio::task::AbortHandle>,
    next_open: i32,
}

#[derive(QObject, Default)]
pub struct Operations {
    base: qt_base_class!(trait QObject),
    jobsActive: qt_property!(i32; READ jobs_active NOTIFY jobs_changed),
    jobs_changed: qt_signal!(),

    copyTo: qt_method!(fn(&self, uris_json: QString, dest_uri: QString)),
    moveTo: qt_method!(fn(&self, uris_json: QString, dest_uri: QString)),
    startPlan: qt_method!(fn(&self, plan_id: i32)),
    startPlanWith: qt_method!(fn(&self, plan_id: i32, options_json: QString)),
    discardPlan: qt_method!(fn(&self, plan_id: i32)),
    conflictsJson: qt_method!(fn(&self, plan_id: i32) -> QString),
    resolveConflict: qt_method!(fn(&self, plan_id: i32, index: i32, choice: QString, apply_to_all: bool)),
    remove: qt_method!(fn(&self, uris_json: QString)),
    deletesPermanently: qt_method!(fn(&self, uris_json: QString) -> bool),
    deleteSummary: qt_method!(fn(&self, uris_json: QString) -> QString),
    compress: qt_method!(
        fn(&self, uris_json: QString, dest_uri: QString, name: QString, kind: QString, password: QString)
    ),
    weakPassword: qt_method!(fn(&self, text: QString) -> bool),
    cancelJob: qt_method!(fn(&self, job_id: i32)),
    extract: qt_method!(fn(&self, archive_uri: QString, password: QString)),
    openArchive: qt_method!(fn(&self, uri: QString, password: QString) -> i32),
    cancelArchiveOpen: qt_method!(fn(&self, open_id: i32)),
    holdArchive: qt_method!(fn(&self, uri: QString)),
    releaseArchive: qt_method!(fn(&self, uri: QString)),
    isArchive: qt_method!(fn(&self, uri: QString) -> bool),
    archiveSource: qt_method!(fn(&self, uri: QString) -> QString),
    probeShared: qt_method!(fn(&self, paths_json: QString) -> QString),
    sharePlacesJson: qt_method!(fn(&self) -> QString),

    needsSummary: qt_signal!(planId: i32, summaryJson: QString),
    started: qt_signal!(transferId: i64),
    failed: qt_signal!(kind: QString, message: QString, subject: QString, reading: bool),
    removed: qt_signal!(trashedCount: i32, transferId: i64),
    conflictResolved: qt_signal!(planId: i32, remaining: i32),
    jobStarted: qt_signal!(jobId: i32),
    jobProgress: qt_signal!(jobId: i32, done: i64, total: i64),
    jobFinished: qt_signal!(jobId: i32, ok: bool, resultUri: QString),
    archiveOpened: qt_signal!(uri: QString, rootUri: QString),
    archiveOpenFailed: qt_signal!(uri: QString),
    locked: qt_signal!(uri: QString, action: QString, wrong: bool),

    pending: Arc<PendingPlans>,
    next_job: Cell<i32>,
    jobs_count: Cell<i32>,
    state: RefCell<State>,
}

impl QSingletonInit for Operations {
    fn init(&mut self) {}
}

fn plan_id(id: u64) -> i32 {
    i32::try_from(id).unwrap_or(i32::MAX)
}

async fn launch(core: &Core, started: Result<Started>) -> Result<Launched> {
    Ok(match started? {
        Started::Transfer(id) => Launched::Transfer(id),
        Started::NeedsSummary(plan) => {
            let summary = to_json(&core.plan_summary(&plan).await);
            Launched::Summary(plan, summary)
        }
    })
}

fn password_of(text: &QString) -> Option<Password> {
    Password::from_text(text.to_string())
}

fn asks_password(e: &Error) -> Option<bool> {
    match e.kind {
        ErrorKind::PasswordRequired => Some(false),
        ErrorKind::WrongPassword => Some(true),
        _ => None,
    }
}

fn bad_arguments() -> Error {
    Error::new(ErrorKind::InvalidArgument, "bad arguments")
}

fn plan_gone() -> Error {
    Error::new(ErrorKind::NotFound, "the planned operation is no longer pending")
}

pub(crate) fn local_path(text: &str) -> std::path::PathBuf {
    let raw = text.strip_prefix("file://").unwrap_or(text);
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        let escaped = match (
            bytes[i],
            bytes.get(i + 1).copied().and_then(hex),
            bytes.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(hi), Some(lo)) if text.starts_with("file://") => u8::try_from(hi * 16 + lo).ok(),
            _ => None,
        };
        match escaped {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&out).into()
}

impl Operations {
    fn jobs_active(&self) -> i32 {
        self.jobs_count.get()
    }

    fn emit_failed(&self, e: &Error) {
        self.report_failure(e, false);
    }

    fn report_failure(&self, e: &Error, reading: bool) {
        let (kind, message) = error_parts(e);
        let subject = e.subject.as_ref().map(Uri::to_string).unwrap_or_default();
        self.failed(kind, message, QString::from(subject.as_str()), reading);
    }

    fn change_jobs(&self, delta: i32) {
        self.jobs_count.set((self.jobs_count.get() + delta).max(0));
        self.jobs_changed();
    }

    fn copyTo(&self, uris_json: QString, dest_uri: QString) {
        self.transfer_op(OperationKind::Copy, &uris_json, &dest_uri);
    }

    fn moveTo(&self, uris_json: QString, dest_uri: QString) {
        self.transfer_op(OperationKind::Move, &uris_json, &dest_uri);
    }

    fn transfer_op(&self, kind: OperationKind, uris_json: &QString, dest_uri: &QString) {
        let (Some(core), Some(sources), Some(dest)) = (core(), parse_uris(uris_json), parse_uri(dest_uri))
        else {
            return self.emit_failed(&bad_arguments());
        };
        let me = QPointer::from(self);
        spawn_then(
            async move { launch(&core, core.copy_or_move(kind, sources, dest).await).await },
            move |res| {
                if let Some(p) = me.as_pinned() {
                    p.borrow().arrived(res);
                }
            },
        );
    }

    fn arrived(&self, res: Result<Launched>) {
        match res {
            Ok(Launched::Transfer(id)) => self.started(id),
            Ok(Launched::Summary(plan, summary)) => {
                let id = self.pending.insert(*plan);
                self.needsSummary(plan_id(id), QString::from(summary.as_str()));
            }
            Err(e) => self.emit_failed(&e),
        }
    }

    fn startPlan(&self, plan_id: i32) {
        self.start_pending(plan_id, None);
    }

    fn startPlanWith(&self, plan_id: i32, options_json: QString) {
        self.start_pending(plan_id, Some(options_json.to_string()));
    }

    fn start_pending(&self, id: i32, options: Option<String>) {
        let id = u64::try_from(id).unwrap_or(0);
        let Some(core) = core() else {
            return self.emit_failed(&plan_gone());
        };
        let pending = self.pending.clone();
        let me = QPointer::from(self);
        spawn_then(
            async move {
                let plan = pending.take_when_returned(id).await.ok_or_else(plan_gone)?;
                let started = match options {
                    Some(text) => {
                        let wanted = StartOptions::from_settings(&core.settings()).merged_with_json(&text);
                        core.start_plan_with(plan, wanted).await
                    }
                    None => core.start_plan(plan).await,
                };
                started.map(Launched::Transfer)
            },
            move |res| {
                if let Some(p) = me.as_pinned() {
                    p.borrow().arrived(res);
                }
            },
        );
    }

    fn discardPlan(&self, plan_id: i32) {
        self.pending.discard(u64::try_from(plan_id).unwrap_or(0));
    }

    fn conflictsJson(&self, plan_id: i32) -> QString {
        let Some(core) = core() else {
            return QString::from("[]");
        };
        let id = u64::try_from(plan_id).unwrap_or(0);
        let list: Vec<ConflictEntry> = self
            .pending
            .with(id, |plan| core.unresolved_conflicts(plan))
            .unwrap_or_default();
        QString::from(to_json(&list).as_str())
    }

    fn resolveConflict(&self, plan_id: i32, index: i32, choice: QString, apply_to_all: bool) {
        let id = u64::try_from(plan_id).unwrap_or(0);
        let (Some(core), Some(choice), Ok(index)) =
            (core(), parse_choice(&choice.to_string()), usize::try_from(index))
        else {
            return self.emit_failed(&bad_arguments());
        };
        let Some(mut plan) = self.pending.lend(id) else {
            return self.emit_failed(&plan_gone());
        };
        let me = QPointer::from(self);
        spawn_then(
            async move {
                let res = core
                    .resolve_plan_conflict(&mut plan, index, choice, apply_to_all)
                    .await;
                let remaining = core.unresolved_conflicts(&plan).len();
                (plan, res, remaining)
            },
            move |(plan, res, remaining)| {
                let Some(p) = me.as_pinned() else { return };
                let this = p.borrow();
                this.pending.put_back(id, plan);
                match res {
                    Ok(_) => this.conflictResolved(plan_id, i32::try_from(remaining).unwrap_or(i32::MAX)),
                    Err(e) => this.emit_failed(&e),
                }
            },
        );
    }

    fn remove(&self, uris_json: QString) {
        let (Some(core), Some(items)) = (core(), parse_uris(&uris_json)) else {
            return self.emit_failed(&bad_arguments());
        };
        let me = QPointer::from(self);
        spawn_then(
            async move {
                let trashed = items.iter().filter(|u| core.deletes_to_trash(u)).count();
                (core.delete(&items).await, trashed)
            },
            move |(res, trashed)| {
                let Some(p) = me.as_pinned() else { return };
                let this = p.borrow();
                match res {
                    Ok(transfer) => {
                        this.removed(i32::try_from(trashed).unwrap_or(i32::MAX), transfer.unwrap_or(-1))
                    }
                    Err(e) => this.emit_failed(&e),
                }
            },
        );
    }

    fn deletesPermanently(&self, uris_json: QString) -> bool {
        match (core(), parse_uris(&uris_json)) {
            (Some(core), Some(items)) => items.iter().any(|u| !core.deletes_to_trash(u)),
            _ => true,
        }
    }

    fn deleteSummary(&self, uris_json: QString) -> QString {
        let summary = match (core(), parse_uris(&uris_json)) {
            (Some(core), Some(items)) => core.delete_summary(&items),
            _ => DeleteSummary::default(),
        };
        QString::from(to_json(&summary).as_str())
    }

    fn compress(
        &self,
        uris_json: QString,
        dest_uri: QString,
        name: QString,
        kind: QString,
        password: QString,
    ) {
        let (Some(core), Some(sources), Some(dest), Some(kind)) = (
            core(),
            parse_uris(&uris_json),
            parse_uri(&dest_uri),
            ArchiveKind::parse(&kind.to_string()),
        ) else {
            return self.emit_failed(&bad_arguments());
        };
        let job = self.next_job.get() + 1;
        self.next_job.set(job);
        let cancel = Arc::new(AtomicBool::new(false));
        self.state
            .borrow_mut()
            .jobs
            .insert(i64::from(job), cancel.clone());
        self.change_jobs(1);
        self.jobStarted(job);
        let me = QPointer::from(self);
        let opts = CompressOptions {
            progress: self.progress_sink(job),
            cancel,
            password: password_of(&password),
            ..CompressOptions::new(kind)
        };
        let name = name.to_string();
        let read_from = sources.clone();
        spawn_then(
            async move { core.compress_to(&sources, &dest, &name, opts).await },
            move |res| {
                let Some(p) = me.as_pinned() else { return };
                let this = p.borrow();
                this.state.borrow_mut().jobs.remove(&i64::from(job));
                this.change_jobs(-1);
                match res {
                    Ok(uri) => this.jobFinished(job, true, QString::from(uri.to_string().as_str())),
                    Err(e) => {
                        this.jobFinished(job, false, QString::default());
                        if e.kind != ErrorKind::Canceled {
                            this.report_failure(&e, came_from(&e, &read_from));
                        }
                    }
                }
            },
        );
    }

    fn progress_sink(&self, job: i32) -> lautta_core::provider::ProgressSink {
        let started = Instant::now();
        self.progress_sink_with(job, move || {
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    }

    fn progress_sink_with(
        &self,
        job: i32,
        elapsed_ms: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> lautta_core::provider::ProgressSink {
        let me = QPointer::from(self);
        let deliver = crate::runtime::queued_callback(move |(done, total): (i64, i64)| {
            if let Some(p) = me.as_pinned() {
                p.borrow().jobProgress(job, done, total);
            }
        });
        paced_progress(elapsed_ms, deliver)
    }

    fn cancelJob(&self, job_id: i32) {
        if let Some(flag) = self.state.borrow().jobs.get(&i64::from(job_id)) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn weakPassword(&self, text: QString) -> bool {
        password::is_weak(&text.to_string())
    }

    fn extract(&self, archive_uri: QString, password: QString) {
        let (Some(core), Some(archive)) = (core(), parse_uri(&archive_uri)) else {
            return self.emit_failed(&bad_arguments());
        };
        let password = password_of(&password);
        let me = QPointer::from(self);
        spawn_then(
            async move { launch(&core, core.extract(&archive, password).await).await },
            move |res| {
                let Some(p) = me.as_pinned() else { return };
                let this = p.borrow();
                match res.as_ref().err().and_then(asks_password) {
                    Some(wrong) => this.locked(archive_uri, QString::from("extract"), wrong),
                    None => this.arrived(res),
                }
            },
        );
    }

    fn openArchive(&self, uri: QString, password: QString) -> i32 {
        let (Some(core), Some(archive)) = (core(), parse_uri(&uri)) else {
            self.emit_failed(&bad_arguments());
            return -1;
        };
        let password = password_of(&password);
        let id = {
            let mut state = self.state.borrow_mut();
            state.next_open += 1;
            state.next_open
        };
        let me = QPointer::from(self);
        let task = spawn_then(
            async move { core.open_archive(&archive, password).await },
            move |res| {
                let Some(p) = me.as_pinned() else { return };
                let this = p.borrow();
                if this.state.borrow_mut().opening.remove(&id).is_none() {
                    return;
                }
                match res {
                    Ok((location, hold)) => {
                        let root = Uri::root(location.clone()).to_string();
                        let replaced = this.state.borrow_mut().opened.insert(location, hold);
                        drop(replaced);
                        this.archiveOpened(uri, QString::from(root.as_str()));
                    }
                    Err(e) => match asks_password(&e) {
                        Some(wrong) => this.locked(uri, QString::from("open"), wrong),
                        None => {
                            this.emit_failed(&e);
                            this.archiveOpenFailed(uri);
                        }
                    },
                }
            },
        );
        self.state.borrow_mut().opening.insert(id, task);
        id
    }

    fn cancelArchiveOpen(&self, open_id: i32) {
        let task = self.state.borrow_mut().opening.remove(&open_id);
        if let Some(task) = task {
            task.abort();
        }
    }

    fn holdArchive(&self, uri: QString) {
        let (Some(core), Some(u)) = (core(), parse_uri(&uri)) else {
            return;
        };
        let hold = {
            let _runtime = crate::runtime::handle().enter();
            core.hold_archive(&u.location)
        };
        let opener = {
            let mut state = self.state.borrow_mut();
            state.pages.entry(u.location.clone()).or_default().push(hold);
            state.opened.remove(&u.location)
        };
        drop(opener);
    }

    fn releaseArchive(&self, uri: QString) {
        let Some(u) = parse_uri(&uri) else { return };
        let hold = {
            let mut state = self.state.borrow_mut();
            let pages = state.pages.get_mut(&u.location);
            let hold = pages.and_then(Vec::pop);
            if state.pages.get(&u.location).is_some_and(Vec::is_empty) {
                state.pages.remove(&u.location);
            }
            hold
        };
        drop(hold);
    }

    fn isArchive(&self, uri: QString) -> bool {
        self.archive_location(&uri).is_some()
    }

    fn archiveSource(&self, uri: QString) -> QString {
        self.archive_location(&uri)
            .and_then(|l| l.url)
            .map(|u| QString::from(u.as_str()))
            .unwrap_or_default()
    }

    fn archive_location(&self, uri: &QString) -> Option<lautta_core::locations::Location> {
        let location = core()?.location(&parse_uri(uri)?.location)?;
        matches!(location.kind, lautta_core::locations::LocationKind::Archive).then_some(location)
    }

    fn probeShared(&self, paths_json: QString) -> QString {
        let paths: Vec<String> = from_json(&paths_json.to_string()).unwrap_or_default();
        let paths: Vec<std::path::PathBuf> = paths.iter().map(|p| local_path(p)).collect();
        let files = core().map(|c| c.probe_shared(&paths)).unwrap_or_default();
        QString::from(to_json(&files).as_str())
    }

    fn sharePlacesJson(&self) -> QString {
        let places = core().map(|c| c.share_places()).unwrap_or_default();
        QString::from(to_json(&places).as_str())
    }
}

fn came_from(e: &Error, sources: &[Uri]) -> bool {
    e.subject
        .as_ref()
        .is_some_and(|s| sources.iter().any(|src| s.is_inside(src)))
}

fn paced_progress(
    elapsed_ms: impl Fn() -> u64 + Send + Sync + 'static,
    deliver: impl Fn((i64, i64)) + Send + Sync + 'static,
) -> lautta_core::provider::ProgressSink {
    let interval = u64::try_from(PROGRESS_INTERVAL.as_millis()).unwrap_or(250);
    let last = AtomicU64::new(0);
    Arc::new(move |done, total| {
        let now = elapsed_ms();
        if now.saturating_sub(last.load(Ordering::Relaxed)) < interval {
            return;
        }
        last.store(now, Ordering::Relaxed);
        deliver((
            i64::try_from(done).unwrap_or(i64::MAX),
            total.and_then(|t| i64::try_from(t).ok()).unwrap_or(-1),
        ));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpp::cpp;

    #[test]
    fn a_compress_failure_is_about_reading_only_when_it_names_a_chosen_item_or_something_inside_one() {
        let uri = |s: &str| Uri::parse(s).unwrap();
        let sources = [
            uri("lautta://user-documents/c471"),
            uri("lautta://user-documents/x.txt"),
        ];
        let about = |subject: Option<&str>| {
            let mut e = Error::new(ErrorKind::PermissionDenied, "denied");
            e.subject = subject.map(uri);
            came_from(&e, &sources)
        };
        assert!(about(Some("lautta://user-documents/c471/b.txt")));
        assert!(about(Some("lautta://user-documents/x.txt")));
        assert!(!about(Some("lautta://user-documents/c471.zip")));
        assert!(!about(Some("lautta://user-downloads/c471/b.txt")));
        assert!(!about(None));
    }

    cpp! {{
        #include <QtCore/QCoreApplication>
        #include <QtCore/QEventLoop>
        #include <QtQml/QQmlComponent>
        #include <QtQml/QQmlContext>
        #include <QtQml/QQmlEngine>
    }}

    fn listen_in_qml(source: *mut std::ffi::c_void) -> *mut std::ffi::c_void {
        cpp!(unsafe [source as "QObject *"] -> *mut std::ffi::c_void as "QObject *" {
            static int count = 1;
            static char arg0[] = "operations";
            static char *args[] = {arg0, nullptr};
            if (QCoreApplication::instance() == nullptr) {
                new QCoreApplication(count, args);
            }
            static QQmlEngine *engine = new QQmlEngine;
            QQmlComponent component(engine);
            component.setData("import QtQml 2.2\n"
                              "QtObject {\n"
                              "    property QtObject source\n"
                              "    property string got: \"\"\n"
                              "    Component.onCompleted: source.jobProgress.connect(function (job, done, total) {\n"
                              "        got += job + \",\" + done + \",\" + total + \";\"\n"
                              "    })\n"
                              "}\n", QUrl());
            QObject *listener = component.beginCreate(engine->rootContext());
            listener->setProperty("source", QVariant::fromValue(source));
            component.completeCreate();
            return listener;
        })
    }

    fn heard(listener: *mut std::ffi::c_void) -> String {
        cpp!(unsafe [listener as "QObject *"] -> QString as "QString" {
            QCoreApplication::processEvents(QEventLoop::AllEvents, 10);
            return listener->property("got").toString();
        })
        .to_string()
    }

    #[test]
    fn progress_reaches_qml_as_job_bytes_and_total() {
        own_process!();
        let ops = QObjectBox::new(Operations::default());
        let ops = ops.pinned();
        let listener = listen_in_qml(ops.get_or_create_cpp_object());
        let sink = ops.borrow().progress_sink_with(7, || 250);
        sink(3, None);
        crate::wait::eventually_blocking("progress heard", || !heard(listener).is_empty());
        assert_eq!(heard(listener), "7,3,-1;");
    }

    #[test]
    fn progress_comes_once_per_interval_and_an_unknown_total_is_minus_one() {
        let now = Arc::new(AtomicU64::new(0));
        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = {
            let now = now.clone();
            let got = got.clone();
            paced_progress(
                move || now.load(Ordering::SeqCst),
                move |v| got.lock().unwrap().push(v),
            )
        };
        let at = |ms: u64, done: u64, total: Option<u64>| {
            now.store(ms, Ordering::SeqCst);
            sink(done, total);
        };
        at(0, 1, None);
        at(249, 2, None);
        at(250, 3, None);
        at(499, 4, Some(10));
        at(500, 5, Some(10));
        assert_eq!(*got.lock().unwrap(), [(3, -1), (5, 10)]);
    }

    #[test]
    fn plan_ids_fit_signals() {
        assert_eq!(plan_id(3), 3);
        assert_eq!(plan_id(u64::MAX), i32::MAX);
    }

    #[test]
    fn local_paths_from_urls_and_plain_paths() {
        assert_eq!(
            local_path("file:///home/a%20b/c.jpg"),
            std::path::PathBuf::from("/home/a b/c.jpg")
        );
        assert_eq!(local_path("/home/x%20y"), std::path::PathBuf::from("/home/x%20y"));
        assert_eq!(local_path("file:///100%"), std::path::PathBuf::from("/100%"));
        assert_eq!(local_path("file:///caf%C3%A9"), std::path::PathBuf::from("/café"));
    }
}
