// SPDX-License-Identifier: LGPL-2.1-or-later

use super::events;
use crate::json::to_json;
use crate::operations::parse_uris;
use crate::runtime::{core, spawn_then};
use lautta_core::activity::{ActivityBar, BarMode, BarView, Task};
use lautta_core::app::Started;
use lautta_core::app_transfers::{Aggregate, ProgressBook, StartReport};
use lautta_core::num::Num as _;
use lautta_core::ops::OperationKind;
use lautta_core::preparing::is_preparing;
use lautta_core::transfer::{Clock, SystemClock, TransferEvent, TransferState, WaitReason};
use lautta_core::{Error, ErrorKind, Result, Uri};
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QSingletonInit};
use std::collections::HashSet;
use std::time::Duration;

#[derive(QObject, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Transfers {
    base: qt_base_class!(trait QObject),
    activeCount: qt_property!(i32; NOTIFY changed),
    pendingCount: qt_property!(i32; NOTIFY changed),
    pausedCount: qt_property!(i32; NOTIFY changed),
    waitingCount: qt_property!(i32; NOTIFY changed),
    questionCount: qt_property!(i32; NOTIFY changed),
    busy: qt_property!(bool; NOTIFY changed),
    itemsDone: qt_property!(i64; NOTIFY changed),
    bytesDone: qt_property!(i64; NOTIFY changed),
    bytesTotal: qt_property!(i64; NOTIFY changed),
    rate: qt_property!(i64; NOTIFY changed),
    eta: qt_property!(i64; NOTIFY changed),
    pendingAtStart: qt_property!(i32; NOTIFY changed),
    closing: qt_property!(bool; NOTIFY changed),
    barMode: qt_property!(QString; NOTIFY barChanged),
    barTransferId: qt_property!(i64; NOTIFY barChanged),
    barCount: qt_property!(i32; NOTIFY barChanged),
    barFraction: qt_property!(f64; NOTIFY barChanged),
    barEta: qt_property!(i64; NOTIFY barChanged),
    barReason: qt_property!(QString; NOTIFY barChanged),
    changed: qt_signal!(),
    barChanged: qt_signal!(),

    finished: qt_signal!(id: i64, ok: bool, failures: i32),
    landed: qt_signal!(urisJson: QString),
    needsAnswer: qt_signal!(id: i64, item: i32, conflictJson: QString),
    failed: qt_signal!(kind: QString, message: QString),
    queued: qt_signal!(id: i64),
    showRequested: qt_signal!(),

    start: qt_method!(fn(&mut self)),
    pauseAll: qt_method!(fn(&mut self)),
    resumeAll: qt_method!(fn(&mut self)),
    pause: qt_method!(fn(&self, id: i64) -> bool),
    resume: qt_method!(fn(&mut self, id: i64) -> bool),
    cancel: qt_method!(fn(&self, id: i64) -> bool),
    setCancelPending: qt_method!(fn(&self, id: i64, pending: bool) -> bool),
    cancelPending: qt_method!(fn(&self, id: i64) -> bool),
    retryFailed: qt_method!(fn(&mut self, id: i64) -> bool),
    keptFiles: qt_method!(fn(&self, id: i64) -> QString),
    retryAndDelete: qt_method!(fn(&mut self, id: i64, uris_json: QString) -> bool),
    moveUp: qt_method!(fn(&self, id: i64) -> bool),
    moveDown: qt_method!(fn(&self, id: i64) -> bool),
    moveToTop: qt_method!(fn(&self, id: i64) -> bool),
    answer: qt_method!(fn(&self, id: i64, item: i32, choice: QString, apply_to_all: bool) -> bool),
    questionsJson: qt_method!(fn(&self, id: i64) -> QString),
    clearHistory: qt_method!(fn(&self) -> i32),
    removeFromHistory: qt_method!(fn(&self, id: i64) -> bool),
    dismissRestored: qt_method!(fn(&mut self)),
    noteClosing: qt_method!(fn(&mut self)),
    requestShow: qt_method!(fn(&self)),
    queueCopy: qt_method!(fn(&self, uris_json: QString, dest: QString)),
    summaryJson: qt_method!(fn(&self, id: i64) -> QString),
    dismissBar: qt_method!(fn(&mut self)),
    barSeen: qt_method!(fn(&mut self)),

    book: ProgressBook,
    bar: ActivityBar,
    flash_timer: bool,
    notified: HashSet<i64>,
    started: bool,
}

lautta_core::opaque_debug!(Transfers);

impl QSingletonInit for Transfers {
    fn init(&mut self) {
        events::ensure_forwarder();
        let me = QPointer::from(&*self);
        events::listen(move |ev| match me.as_pinned() {
            Some(p) => {
                p.borrow_mut().on_event(ev);
                true
            }
            None => false,
        });
        self.barMode = QString::from(BarMode::Hidden.name());
        self.recompute();
        let me = QPointer::from(&*self);
        crate::timer::single_shot(Duration::from_millis(0), move || {
            if let Some(p) = me.as_pinned() {
                p.borrow_mut().start();
            }
        });
    }
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

#[allow(clippy::needless_pass_by_value, clippy::unused_self)]
impl Transfers {
    fn on_event(&mut self, ev: &TransferEvent) {
        match ev {
            TransferEvent::Progress {
                id,
                bytes_done,
                rate,
                eta_secs,
            } => self.book.update(*id, *bytes_done, *rate, *eta_secs),
            TransferEvent::Finished(id) => self.notify_finished(*id),
            TransferEvent::NeedsAnswer { id, item } => {
                self.notify_question(*id, i32::try_from(*item).unwrap_or(i32::MAX));
            }
            _ => {}
        }
        self.recompute();
    }

    fn recompute(&mut self) {
        let Some(core) = core() else { return };
        let list = core.tasks();
        let preparing = list.iter().filter(|s| is_preparing(s.id)).count();
        let ids: HashSet<i64> = list.iter().map(|s| s.id).collect();
        self.book.retain(&ids);
        self.notified.retain(|id| ids.contains(id));
        let mut agg = self.book.aggregate(&list);
        agg.unfinished = agg.unfinished.saturating_sub(preparing);
        let questions = list
            .iter()
            .filter(|s| s.state == TransferState::Waiting(WaitReason::Question))
            .count();
        let busy = core.engine.is_busy() || preparing > 0;
        if self.apply_summary(&agg, questions, busy) {
            self.changed();
        }
        let tasks: Vec<Task> = list.iter().map(|s| Task::new(s, &self.book)).collect();
        self.refresh_bar(&tasks);
    }

    fn refresh_bar(&mut self, tasks: &[Task]) {
        let now = SystemClock.now_ms();
        let view = self.bar.view(tasks, now);
        if self.apply_bar(view) {
            self.barChanged();
        }
        if let Some(ms) = self.bar.next_change_in(now) {
            self.schedule_flash_end(ms);
        }
    }

    fn apply_bar(&mut self, v: BarView) -> bool {
        let next = (
            QString::from(v.mode.name()),
            v.lead.unwrap_or(0),
            i32::try_from(v.count).unwrap_or(i32::MAX),
            v.fraction,
            v.eta_secs.map_or(-1, to_i64),
            QString::from(v.reason.map_or("", WaitReason::name)),
        );
        let now = (
            self.barMode.clone(),
            self.barTransferId,
            self.barCount,
            self.barFraction,
            self.barEta,
            self.barReason.clone(),
        );
        if now == next {
            return false;
        }
        (
            self.barMode,
            self.barTransferId,
            self.barCount,
            self.barFraction,
            self.barEta,
            self.barReason,
        ) = next;
        true
    }

    fn schedule_flash_end(&mut self, ms: i64) {
        if self.flash_timer {
            return;
        }
        self.flash_timer = true;
        let me = QPointer::from(&*self);
        let wait = Duration::from_millis(u64::try_from(ms).unwrap_or(0).saturating_add(50));
        crate::timer::single_shot(wait, move || {
            if let Some(p) = me.as_pinned() {
                let mut t = p.borrow_mut();
                t.flash_timer = false;
                t.recompute();
            }
        });
    }

    fn tasks(&self) -> Vec<Task> {
        core().map_or_else(Vec::new, |c| {
            c.tasks().iter().map(|s| Task::new(s, &self.book)).collect()
        })
    }

    fn dismissBar(&mut self) {
        let tasks = self.tasks();
        self.bar.dismiss(&tasks);
        self.refresh_bar(&tasks);
    }

    fn barSeen(&mut self) {
        self.bar.seen();
        self.refresh_bar(&self.tasks());
    }

    fn apply_summary(&mut self, a: &Aggregate, questions: usize, busy: bool) -> bool {
        let next = (
            a.active.to_i32(),
            a.unfinished.to_i32(),
            a.paused.to_i32(),
            a.waiting.to_i32(),
            questions.to_i32(),
            busy,
            to_i64(a.items_done),
            to_i64(a.bytes_done),
            to_i64(a.bytes_total),
            to_i64(a.rate),
            a.eta_secs.map_or(-1, to_i64),
        );
        let now = (
            self.activeCount,
            self.pendingCount,
            self.pausedCount,
            self.waitingCount,
            self.questionCount,
            self.busy,
            self.itemsDone,
            self.bytesDone,
            self.bytesTotal,
            self.rate,
            self.eta,
        );
        if now == next {
            return false;
        }
        (
            self.activeCount,
            self.pendingCount,
            self.pausedCount,
            self.waitingCount,
            self.questionCount,
            self.busy,
            self.itemsDone,
            self.bytesDone,
            self.bytesTotal,
            self.rate,
            self.eta,
        ) = next;
        true
    }

    fn notify_finished(&mut self, id: i64) {
        let Some(s) = core().and_then(|c| c.engine.get(id)) else {
            return;
        };
        self.bar.finished(id, s.state, SystemClock.now_ms());
        if s.state == TransferState::Canceled || !self.notified.insert(id) {
            return;
        }
        let landed: Vec<String> = core()
            .map_or_else(Vec::new, |c| c.engine.landed(id))
            .iter()
            .map(Uri::to_string)
            .collect();
        if !landed.is_empty() {
            self.landed(QString::from(to_json(&landed).as_str()));
        }
        let ok = s.state == TransferState::Completed && s.items_failed == 0;
        self.finished(id, ok, i32::try_from(s.items_failed).unwrap_or(i32::MAX));
    }

    fn notify_question(&self, id: i64, item: i32) {
        let Some(core) = core() else { return };
        let Ok(list) = core.question_list(id) else {
            return;
        };
        if let Some(q) = list.iter().find(|q| q["item"] == item) {
            self.needsAnswer(id, item, QString::from(to_json(q).as_str()));
        }
    }

    fn report(&self, res: Result<()>) -> bool {
        match res {
            Ok(()) => true,
            Err(e) => {
                self.failed(QString::from(e.kind.name()), QString::from(e.message.as_str()));
                false
            }
        }
    }

    fn start(&mut self) {
        if self.started {
            return;
        }
        let Some(core) = core() else { return };
        self.started = true;
        let auto = core.settings().auto_resume;
        let me = QPointer::from(&*self);
        spawn_then(async move { core.start_transfers(auto).await }, move |res| {
            if let Some(p) = me.as_pinned() {
                p.borrow_mut().after_start(res);
            }
        });
    }

    fn after_start(&mut self, res: Result<StartReport>) {
        match res {
            Ok(report) => {
                self.pendingAtStart = i32::try_from(report.paused).unwrap_or(i32::MAX);
                self.changed();
            }
            Err(e) => {
                self.failed(QString::from(e.kind.name()), QString::from(e.message.as_str()));
            }
        }
        self.recompute();
        events::reload();
    }

    fn pauseAll(&mut self) {
        if let Some(core) = core() {
            core.engine.pause_all();
        }
    }

    fn resumeAll(&mut self) {
        if let Some(core) = core() {
            core.engine.resume_all();
        }
        self.dismissRestored();
    }

    fn pause(&self, id: i64) -> bool {
        self.report(core().map_or(Ok(()), |c| c.engine.pause(id)))
    }

    fn resume(&mut self, id: i64) -> bool {
        let ok = self.report(core().map_or(Ok(()), |c| c.engine.resume(id)));
        if ok && self.pendingAtStart > 0 {
            self.pendingAtStart = self.pendingAtStart.saturating_sub(1);
            self.changed();
        }
        ok
    }

    fn cancel(&self, id: i64) -> bool {
        let Some(core) = core() else { return true };
        if is_preparing(id) {
            core.preparations.cancel(id);
            return true;
        }
        self.report(core.engine.cancel(id))
    }

    fn setCancelPending(&self, id: i64, pending: bool) -> bool {
        self.report(core().map_or(Ok(()), |c| c.engine.set_cancel_pending(id, pending)))
    }

    fn cancelPending(&self, id: i64) -> bool {
        core().is_some_and(|c| c.engine.cancel_pending(id).unwrap_or(false))
    }

    fn retryFailed(&mut self, id: i64) -> bool {
        self.notified.remove(&id);
        self.report(core().map_or(Ok(()), |c| c.engine.retry_failed(id)))
    }

    fn keptFiles(&self, id: i64) -> QString {
        let kept = core().map(|c| c.engine.kept_files(id)).unwrap_or_default();
        let uris: Vec<String> = kept.iter().map(ToString::to_string).collect();
        QString::from(to_json(&uris).as_str())
    }

    fn retryAndDelete(&mut self, id: i64, uris_json: QString) -> bool {
        let Some(uris) = parse_uris(&uris_json) else {
            return self.report(Err(Error::new(ErrorKind::InvalidArgument, "bad arguments")));
        };
        self.notified.remove(&id);
        self.report(core().map_or(Ok(()), |c| c.engine.retry_and_delete(id, &uris)))
    }

    fn moveUp(&self, id: i64) -> bool {
        core().is_some_and(|c| c.engine.move_up(id))
    }

    fn moveDown(&self, id: i64) -> bool {
        core().is_some_and(|c| c.engine.move_down(id))
    }

    fn moveToTop(&self, id: i64) -> bool {
        core().is_some_and(|c| c.engine.move_to_top(id))
    }

    fn answer(&self, id: i64, item: i32, choice: QString, apply_to_all: bool) -> bool {
        let Some(core) = core() else { return false };
        let Ok(item) = u32::try_from(item) else {
            return self.report(Err(Error::new(ErrorKind::InvalidArgument, "bad item")));
        };
        self.report(core.answer_question(id, item, &choice.to_string(), apply_to_all))
    }

    fn questionsJson(&self, id: i64) -> QString {
        let list = core().and_then(|c| c.question_list(id).ok()).unwrap_or_default();
        QString::from(to_json(&list).as_str())
    }

    fn removeFromHistory(&self, id: i64) -> bool {
        let removed = core().is_some_and(|c| c.forget_finished(id));
        events::reload();
        removed
    }

    fn clearHistory(&self) -> i32 {
        let n = core().map_or(0, |c| c.clear_history());
        events::reload();
        i32::try_from(n).unwrap_or(i32::MAX)
    }

    fn dismissRestored(&mut self) {
        if self.pendingAtStart != 0 {
            self.pendingAtStart = 0;
            self.changed();
        }
    }

    fn noteClosing(&mut self) {
        if !self.closing {
            self.closing = true;
            self.changed();
        }
    }

    fn requestShow(&self) {
        self.showRequested();
    }

    fn queueCopy(&self, uris_json: QString, dest: QString) {
        let Some(core) = core() else { return };
        let uris: Vec<Uri> = crate::json::from_json::<Vec<String>>(&uris_json.to_string())
            .unwrap_or_default()
            .iter()
            .filter_map(|s| Uri::parse(s).ok())
            .collect();
        let Ok(dest) = Uri::parse(&dest.to_string()) else {
            self.report(Err(Error::new(ErrorKind::InvalidArgument, "bad destination")));
            return;
        };
        let me = QPointer::from(self);
        spawn_then(
            async move {
                match core.copy_or_move(OperationKind::Copy, uris, dest).await? {
                    Started::Transfer(id) => Ok(Some(id)),
                    Started::NeedsSummary(plan) => core.start_plan(*plan).await.map(Some),
                    Started::Nothing => Ok(None),
                }
            },
            move |res| {
                if let Some(p) = me.as_pinned() {
                    match res {
                        Ok(Some(id)) => p.borrow().queued(id),
                        Ok(None) => {}
                        Err(e) => {
                            p.borrow().report(Err(e));
                        }
                    }
                }
            },
        );
    }

    fn summaryJson(&self, id: i64) -> QString {
        let text = core().and_then(|c| super::items::summary_json(&c, id, &self.book));
        QString::from(text.unwrap_or_default().as_str())
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use lautta_core::app::Core;
    use lautta_core::transfer::TransferOptions;
    use std::sync::Arc;

    struct World {
        _home: tempfile::TempDir,
        core: Arc<Core>,
    }

    fn world() -> World {
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents/src", "Downloads"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        crate::runtime::handle()
            .block_on(core.start_transfers(false))
            .unwrap();
        World { _home: home, core }
    }

    impl World {
        #[allow(clippy::used_underscore_binding)]
        fn file(&self, rel: &str) -> std::path::PathBuf {
            self._home.path().join(rel)
        }

        fn copy(&self, name: &str) -> i64 {
            let uri = |s: &str| Uri::parse(s).unwrap();
            let source = uri(&format!("lautta://user-documents/src/{name}"));
            crate::runtime::handle().block_on(async {
                let plan = self
                    .core
                    .plan(OperationKind::Copy, vec![source], uri("lautta://user-downloads/"))
                    .await
                    .unwrap();
                self.core
                    .engine
                    .add(plan, name, TransferOptions::default())
                    .await
                    .unwrap()
            })
        }

        fn waiting(&self, name: &str) -> i64 {
            std::fs::write(self.file(&format!("Documents/src/{name}")), "new").unwrap();
            std::fs::write(self.file(&format!("Downloads/{name}")), "old").unwrap();
            let id = self.copy(name);
            self.until(id, |s| s == TransferState::Waiting(WaitReason::Question));
            id
        }

        fn state(&self, id: i64) -> TransferState {
            self.core.engine.get(id).unwrap().state
        }

        fn until(&self, id: i64, done: impl Fn(TransferState) -> bool) {
            crate::wait::eventually_blocking("the transfer's state", || {
                self.core.engine.get(id).is_some_and(|s| done(s.state))
            });
        }
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn waiting_transfers_can_be_reordered_paused_and_resumed() {
        own_process!();
        let w = world();
        let t = Transfers::default();
        let (a, b, c) = (w.waiting("a.txt"), w.waiting("b.txt"), w.waiting("c.txt"));
        assert!(t.moveUp(c), "move up");
        assert!(t.moveDown(a), "move down");
        assert!(t.moveToTop(a), "move to the top");
        assert!(t.setCancelPending(b, true));
        assert!(t.cancelPending(b), "a cancel waits for its remorse");
        assert!(!t.cancelPending(a), "no cancel waits for another transfer");
        assert!(t.setCancelPending(b, false));
        assert!(!t.cancelPending(b), "the cancel was taken back");
        let mut t = t;
        t.pauseAll();
        for id in [a, b, c] {
            assert_eq!(w.state(id), TransferState::Paused, "pause all");
        }
        t.pendingAtStart = 3;
        assert!(t.resume(a), "a paused transfer resumes");
        assert_eq!(t.pendingAtStart, 2, "one restored transfer less to ask about");
        assert!(!t.resume(c + 1), "an unknown transfer does not resume");
        assert_eq!(t.pendingAtStart, 2, "a failed resume asks about the same");
        t.resumeAll();
        for id in [a, b, c] {
            assert_ne!(w.state(id), TransferState::Paused, "resume all");
        }
        assert_eq!(t.pendingAtStart, 0, "resuming all answers the start-up prompt");
        t.pendingAtStart = 2;
        t.dismissRestored();
        assert_eq!(t.pendingAtStart, 0, "the start-up prompt is dismissed");
    }

    #[test]
    fn a_preparation_counts_as_running_and_its_row_cancels_it() {
        own_process!();
        let w = world();
        let mut t = Transfers::default();
        let request = lautta_core::preparing::Request {
            kind: OperationKind::Extract,
            sources: vec![Uri::parse("lautta://user-documents/src/a.zip").unwrap()],
            dest: Uri::parse("lautta://user-documents/src").unwrap(),
            trash: false,
        };
        let preparing = w.core.preparations.begin(request, "a.zip".into()).unwrap();
        let prepared = crate::runtime::handle()
            .spawn(async move { preparing.watch(std::future::pending::<Result<()>>()).await });
        let shown = || w.core.preparations.list().first().map(|s| s.id);
        crate::wait::eventually_blocking("the preparation shows", || shown().is_some());
        let id = shown().unwrap();
        t.recompute();
        assert_eq!((t.activeCount, t.pendingCount, t.busy), (1, 0, true));
        assert_eq!((t.barMode.to_string().as_str(), t.barTransferId), ("running", id));
        let row = t.summaryJson(id).to_string();
        assert!(row.contains("\"state\":\"preparing\""), "{row}");
        assert!(t.cancel(id));
        let end = crate::runtime::handle().block_on(prepared).unwrap();
        assert_eq!(end.unwrap_err().kind, ErrorKind::Canceled);
        t.recompute();
        assert_eq!((t.activeCount, t.busy), (0, false));
        assert_eq!(t.barMode.to_string(), "hidden");
    }

    #[test]
    fn the_bar_tells_each_part_that_changed_once() {
        own_process!();
        let mut t = Transfers::default();
        let mut view = BarView {
            mode: BarMode::Waiting,
            lead: Some(4),
            count: 1,
            reason: Some(WaitReason::Network),
            fraction: 0.25,
            eta_secs: None,
        };
        assert!(t.apply_bar(view));
        assert_eq!(
            (t.barMode.to_string().as_str(), t.barTransferId, t.barCount),
            ("waiting", 4, 1)
        );
        assert_eq!(
            (t.barReason.to_string().as_str(), t.barFraction, t.barEta),
            ("network", 0.25, -1)
        );
        assert!(!t.apply_bar(view), "the same again is no change");
        view.fraction = 0.5;
        assert!(t.apply_bar(view));
        view.eta_secs = Some(20);
        assert!(t.apply_bar(view));
        view.count = 2;
        assert!(t.apply_bar(view));
        view.reason = None;
        assert!(t.apply_bar(view));
        assert_eq!((t.barReason.to_string().as_str(), t.barCount), ("", 2));
        assert_eq!((t.barFraction, t.barEta), (0.5, 20));
    }

    #[test]
    fn progress_of_a_paused_transfer_is_counted() {
        own_process!();
        let w = world();
        let mut t = Transfers::default();
        let a = w.waiting("a.txt");
        t.pause(a);
        t.on_event(&TransferEvent::Progress {
            id: a,
            bytes_done: 2,
            rate: 0,
            eta_secs: None,
        });
        assert_eq!((t.pausedCount, t.bytesDone), (1, 2));
        assert_eq!((t.barMode.to_string().as_str(), t.barCount), ("paused", 1));
        assert!(
            t.barFraction > 0.0,
            "the bar shows how far it got: {}",
            t.barFraction
        );
    }

    #[test]
    fn a_failed_copy_can_be_retried() {
        own_process!();
        let w = world();
        let mut t = Transfers::default();
        std::fs::write(w.file("Documents/src/gone.txt"), "x").unwrap();
        let uri = |s: &str| Uri::parse(s).unwrap();
        let id = crate::runtime::handle().block_on(async {
            let plan = w
                .core
                .plan(
                    OperationKind::Copy,
                    vec![uri("lautta://user-documents/src/gone.txt")],
                    uri("lautta://user-downloads/"),
                )
                .await
                .unwrap();
            std::fs::remove_file(w.file("Documents/src/gone.txt")).unwrap();
            w.core
                .engine
                .add(plan, "gone", TransferOptions::default())
                .await
                .unwrap()
        });
        w.until(id, TransferState::is_finished);
        assert_eq!(w.state(id), TransferState::Failed);
        std::fs::write(w.file("Documents/src/gone.txt"), "x").unwrap();
        t.notify_finished(id);
        assert!(t.notified.contains(&id), "its end is told once");
        assert!(t.retryFailed(id), "the retry is accepted");
        assert!(!t.notified.contains(&id), "and told again after a retry");
        w.until(id, |s| s == TransferState::Completed);
    }

    #[test]
    fn a_file_that_was_not_copied_is_deleted_only_when_told_so() {
        own_process!();
        let w = world();
        let mut t = Transfers::default();
        let copy = w.waiting("a.txt");
        let a = "lautta://user-documents/src/a.txt";
        let delete = crate::runtime::handle()
            .block_on(w.core.delete_for_good(&[Uri::parse(a).unwrap()]))
            .unwrap()
            .transfer
            .unwrap();
        assert!(t.cancel(copy));
        w.until(delete, |s| s == TransferState::Failed);
        let kept = format!("[\"{a}\"]");
        assert_eq!(t.keptFiles(delete).to_string(), kept);
        assert_eq!(t.keptFiles(copy).to_string(), "[]");
        assert!(!t.retryAndDelete(delete, "a.txt".into()), "not a list of files");
        assert!(
            !t.retryAndDelete(copy, kept.as_str().into()),
            "a cancelled copy has no retry"
        );
        assert!(w.file("Documents/src/a.txt").exists());
        t.notify_finished(delete);
        assert!(t.retryAndDelete(delete, kept.as_str().into()));
        assert!(!t.notified.contains(&delete), "its end is told again");
        w.until(delete, |s| s == TransferState::Completed);
        assert!(!w.file("Documents/src/a.txt").exists());
    }

    #[test]
    fn a_transfer_that_only_counts_items_still_reports_each_step() {
        own_process!();
        let mut t = Transfers::default();
        let mut a = Aggregate {
            active: 1,
            unfinished: 1,
            items_done: 1,
            ..Aggregate::default()
        };
        assert!(t.apply_summary(&a, 0, true));
        assert!(!t.apply_summary(&a, 0, true), "nothing new");
        a.items_done = 2;
        assert!(t.apply_summary(&a, 0, true), "one more item, no bytes");
        assert_eq!(t.itemsDone, 2);
    }
}
