// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{error_parts, parse_uri, parse_uris};
use crate::json::{from_json, to_json};
use crate::runtime::{core, spawn_then};
use lautta_core::app::{Core, Started};
use lautta_core::app_archives::ArchiveHold;
use lautta_core::app_operations::{parse_choice, ConflictEntry, DeleteSummary, PendingPlans, StartOptions};
use lautta_core::app_trash::Deleted;
use lautta_core::compress::ArchiveKind;
use lautta_core::num::At as _;
use lautta_core::ops::{OperationKind, Plan};
use lautta_core::password::{self, Password};
use lautta_core::{Error, ErrorKind, Result, Uri};
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QSingletonInit};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

enum Launched {
    Transfer(i64),
    Summary(Box<Plan>, String),
    Nothing,
}

#[derive(Default)]
struct State {
    pages: HashMap<String, Vec<ArchiveHold>>,
    opened: HashMap<String, ArchiveHold>,
    opening: HashMap<i32, tokio::task::AbortHandle>,
    next_open: i32,
}

#[derive(QObject, Default)]
pub struct Operations {
    base: qt_base_class!(trait QObject),

    copyTo: qt_method!(fn(&self, uris_json: QString, dest_uri: QString)),
    moveTo: qt_method!(fn(&self, uris_json: QString, dest_uri: QString)),
    startPlan: qt_method!(fn(&self, plan_id: i32)),
    startPlanWith: qt_method!(fn(&self, plan_id: i32, options_json: QString)),
    discardPlan: qt_method!(fn(&self, plan_id: i32)),
    conflictsJson: qt_method!(fn(&self, plan_id: i32) -> QString),
    resolveConflict: qt_method!(fn(&self, plan_id: i32, index: i32, choice: QString, apply_to_all: bool)),
    remove: qt_method!(fn(&self, uris_json: QString)),
    deletesPermanently: qt_method!(fn(&self, uris_json: QString) -> bool),
    deleteSummary: qt_method!(fn(&self, uris_json: QString, for_good: bool) -> QString),
    removeForGood: qt_method!(fn(&self, uris_json: QString)),
    compress: qt_method!(
        fn(&self, uris_json: QString, dest_uri: QString, name: QString, kind: QString, password: QString)
    ),
    weakPassword: qt_method!(fn(&self, text: QString) -> bool),
    extract: qt_method!(fn(&self, archive_uri: QString, password: QString)),
    openArchive: qt_method!(fn(&self, uri: QString, password: QString) -> i32),
    cancelArchiveOpen: qt_method!(fn(&self, open_id: i32)),
    holdArchive: qt_method!(fn(&self, uri: QString)),
    releaseArchive: qt_method!(fn(&self, uri: QString)),
    isArchive: qt_method!(fn(&self, uri: QString) -> bool),
    archiveSource: qt_method!(fn(&self, uri: QString) -> QString),
    saveTexts: qt_method!(fn(&self, texts_json: QString, dest_uri: QString)),
    probeShared: qt_method!(fn(&self, paths_json: QString) -> QString),
    sharePlacesJson: qt_method!(fn(&self) -> QString),

    needsSummary: qt_signal!(planId: i32, summaryJson: QString),
    started: qt_signal!(transferId: i64),
    failed: qt_signal!(kind: QString, message: QString, subject: QString),
    removed: qt_signal!(urisJson: QString, transferId: i64),
    trashFull: qt_signal!(urisJson: QString),
    conflictResolved: qt_signal!(planId: i32, remaining: i32),
    archiveOpened: qt_signal!(uri: QString, rootUri: QString),
    archiveOpenFailed: qt_signal!(uri: QString),
    locked: qt_signal!(uri: QString, action: QString, wrong: bool),

    pending: Arc<PendingPlans>,
    state: RefCell<State>,
}

lautta_core::opaque_debug!(Operations);

impl QSingletonInit for Operations {
    fn init(&mut self) {}
}

#[derive(serde::Deserialize)]
struct SharedText {
    name: String,
    data: String,
}

fn plan_id(id: u64) -> i32 {
    i32::try_from(id).unwrap_or(i32::MAX)
}

fn uris_text(uris: &[Uri]) -> QString {
    let uris: Vec<String> = uris.iter().map(Uri::to_string).collect();
    QString::from(to_json(&uris).as_str())
}

async fn launch(core: &Core, started: Result<Started>) -> Result<Launched> {
    Ok(match started? {
        Started::Transfer(id) => Launched::Transfer(id),
        Started::NeedsSummary(plan) => {
            let summary = to_json(&core.plan_summary(&plan).await);
            Launched::Summary(plan, summary)
        }
        Started::Nothing => Launched::Nothing,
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
            bytes.at(i),
            bytes.get(i.saturating_add(1)).copied().and_then(hex),
            bytes.get(i.saturating_add(2)).copied().and_then(hex),
        ) {
            (b'%', Some(hi), Some(lo)) if text.starts_with("file://") => {
                u8::try_from(hi.saturating_mul(16).saturating_add(lo)).ok()
            }
            _ => None,
        };
        if let Some(b) = escaped {
            out.push(b);
            i = i.saturating_add(3);
        } else {
            out.push(bytes.at(i));
            i = i.saturating_add(1);
        }
    }
    <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&out).into()
}

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl Operations {
    fn emit_failed(&self, e: &Error) {
        if e.kind == ErrorKind::Canceled {
            return;
        }
        let (kind, message) = error_parts(e);
        let subject = e.subject.as_ref().map(Uri::to_string).unwrap_or_default();
        self.failed(kind, message, QString::from(subject.as_str()));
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
            Ok(Launched::Nothing) => {}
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
        let pending = Arc::clone(&self.pending);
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
        self.remove_items(&uris_json, false);
    }

    fn removeForGood(&self, uris_json: QString) {
        self.remove_items(&uris_json, true);
    }

    fn remove_items(&self, uris_json: &QString, for_good: bool) {
        let (Some(core), Some(items)) = (core(), parse_uris(uris_json)) else {
            return self.emit_failed(&bad_arguments());
        };
        let me = QPointer::from(self);
        spawn_then(
            async move {
                if for_good {
                    core.delete_for_good(&items).await
                } else {
                    core.delete(&items).await
                }
            },
            move |res| {
                let Some(p) = me.as_pinned() else { return };
                let this = p.borrow();
                match res {
                    Ok(deleted) => this.emit_deleted(&deleted),
                    Err(e) => this.emit_failed(&e),
                }
            },
        );
    }

    fn emit_deleted(&self, deleted: &Deleted) {
        if !deleted.gone.is_empty() {
            self.removed(uris_text(&deleted.gone), deleted.transfer.unwrap_or(-1));
        }
        if !deleted.too_big.is_empty() {
            self.trashFull(uris_text(&deleted.too_big));
        }
        if let Some(e) = &deleted.error {
            self.emit_failed(e);
        }
    }

    fn deletesPermanently(&self, uris_json: QString) -> bool {
        match (core(), parse_uris(&uris_json)) {
            (Some(core), Some(items)) => items.iter().any(|u| !core.deletes_to_trash(u)),
            _ => true,
        }
    }

    fn deleteSummary(&self, uris_json: QString, for_good: bool) -> QString {
        let summary = match (core(), parse_uris(&uris_json)) {
            (Some(core), Some(items)) => core.delete_summary(&items, for_good),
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
        let password = password_of(&password);
        let name = name.to_string();
        let me = QPointer::from(self);
        spawn_then(
            async move {
                let started = core.compress(&sources, &dest, &name, kind, password).await;
                started.map(Launched::Transfer)
            },
            move |res| {
                if let Some(p) = me.as_pinned() {
                    p.borrow().arrived(res);
                }
            },
        );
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
            state.next_open = state.next_open.saturating_add(1);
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
                    Err(e) => {
                        if let Some(wrong) = asks_password(&e) {
                            this.locked(uri, QString::from("open"), wrong);
                        } else {
                            this.emit_failed(&e);
                            this.archiveOpenFailed(uri);
                        }
                    }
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

    fn saveTexts(&self, texts_json: QString, dest_uri: QString) {
        let texts: Option<Vec<SharedText>> = from_json(&texts_json.to_string());
        let (Some(core), Some(texts), Some(dest)) = (core(), texts, parse_uri(&dest_uri)) else {
            return self.emit_failed(&bad_arguments());
        };
        let me = QPointer::from(self);
        spawn_then(
            async move {
                for text in texts {
                    core.save_shared_text(text.data, &dest, &text.name).await?;
                }
                Ok(())
            },
            move |res: Result<()>| {
                if let (Some(p), Err(e)) = (me.as_pinned(), res) {
                    p.borrow().emit_failed(&e);
                }
            },
        );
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

#[cfg(test)]
mod tests {
    use super::*;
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
