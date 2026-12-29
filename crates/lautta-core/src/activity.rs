// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app_transfers::ProgressBook;
use crate::num::Num as _;
use crate::ops::OperationKind;
use crate::preparing::is_preparing;
use crate::transfer::{TransferId, TransferState, TransferSummary, WaitReason};
use std::collections::HashSet;

pub const FLASH_MS: i64 = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarMode {
    Hidden,
    Question,
    Running,
    Waiting,
    Paused,
    Failed,
    Done,
}

impl BarMode {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Hidden => "hidden",
            Self::Question => "question",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Done => "done",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Task {
    pub id: TransferId,
    pub kind: OperationKind,
    pub state: TransferState,
    pub position: i64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub items_done: u64,
    pub items_total: u64,
    pub rate: u64,
}

impl Task {
    #[must_use]
    pub fn new(s: &TransferSummary, book: &ProgressBook) -> Self {
        let (bytes_done, rate, _) = book.of(s);
        Self {
            id: s.id,
            kind: s.kind,
            state: s.state,
            position: s.position,
            bytes_done,
            bytes_total: s.bytes_total,
            items_done: s.items_done,
            items_total: s.items_total,
            rate,
        }
    }

    fn moving(&self) -> bool {
        matches!(self.state, TransferState::Running | TransferState::Queued)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarView {
    pub mode: BarMode,
    pub lead: Option<TransferId>,
    pub count: usize,
    pub reason: Option<WaitReason>,
    pub fraction: f64,
    pub eta_secs: Option<u64>,
}

impl BarView {
    fn of(mode: BarMode, lead: Option<TransferId>, count: usize) -> Self {
        Self {
            mode,
            lead,
            count,
            reason: None,
            fraction: 1.0,
            eta_secs: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct ActivityBar {
    failed: Vec<TransferId>,
    done: Option<(TransferId, i64)>,
    hidden: Option<Vec<(TransferId, TransferState)>>,
    batch: HashSet<TransferId>,
    open: HashSet<TransferId>,
}

fn urgency(state: TransferState) -> u8 {
    match state {
        TransferState::Waiting(WaitReason::Question) => 0,
        TransferState::Running => 1,
        TransferState::Queued => 2,
        TransferState::Waiting(WaitReason::Copying) => 5,
        TransferState::Waiting(_) => 3,
        _ => 4,
    }
}

fn mode_of(state: TransferState) -> BarMode {
    match state {
        TransferState::Waiting(WaitReason::Question) => BarMode::Question,
        TransferState::Waiting(_) => BarMode::Waiting,
        TransferState::Paused => BarMode::Paused,
        _ => BarMode::Running,
    }
}

fn snapshot(unfinished: &[Task]) -> Vec<(TransferId, TransferState)> {
    let mut s: Vec<_> = unfinished.iter().map(|t| (t.id, t.state)).collect();
    s.sort_by_key(|(id, _)| *id);
    s
}

fn fraction_of<'a>(tasks: impl Iterator<Item = &'a Task>) -> f64 {
    let (mut bytes, mut all_bytes, mut items, mut all_items) = (0_u64, 0_u64, 0_u64, 0_u64);
    for t in tasks {
        let ended = t.state.is_finished();
        bytes = bytes.saturating_add(if ended { t.bytes_total } else { t.bytes_done });
        all_bytes = all_bytes.saturating_add(t.bytes_total);
        items = items.saturating_add(if ended { t.items_total } else { t.items_done });
        all_items = all_items.saturating_add(t.items_total);
    }
    let (done, total) = if all_bytes > 0 {
        (bytes, all_bytes)
    } else {
        (items, all_items)
    };
    if total == 0 {
        return 0.0;
    }
    (done.to_f64() / total.to_f64()).min(1.0)
}

fn eta_of(moving: &[&Task]) -> Option<u64> {
    let unknown = |t: &&Task| is_preparing(t.id) || t.bytes_total == 0 || t.kind == OperationKind::Delete;
    if moving.iter().any(unknown) {
        return None;
    }
    let left: u64 = moving
        .iter()
        .map(|t| t.bytes_total.saturating_sub(t.bytes_done))
        .sum();
    let rate: u64 = moving
        .iter()
        .filter(|t| t.state == TransferState::Running)
        .map(|t| t.rate)
        .sum();
    (rate > 0 && left > 0).then(|| left.div_ceil(rate))
}

fn shared_reason(tasks: &[&Task]) -> Option<WaitReason> {
    let mut reasons = tasks.iter().map(|t| match t.state {
        TransferState::Waiting(r) => Some(r),
        _ => None,
    });
    let first = reasons.next()??;
    reasons.all(|r| r == Some(first)).then_some(first)
}

impl ActivityBar {
    pub fn finished(&mut self, id: TransferId, state: TransferState, now_ms: i64) {
        match state {
            TransferState::Completed => self.done = Some((id, now_ms)),
            TransferState::Failed => {
                self.failed.retain(|f| *f != id);
                self.failed.push(id);
            }
            _ => return,
        }
        self.hidden = None;
    }

    pub fn dismiss(&mut self, tasks: &[Task]) {
        let unfinished: Vec<Task> = tasks.iter().copied().filter(|t| !t.state.is_finished()).collect();
        self.hidden = Some(snapshot(&unfinished));
        self.seen();
    }

    pub fn seen(&mut self) {
        self.failed.clear();
        self.done = None;
    }

    pub fn view(&mut self, tasks: &[Task], now_ms: i64) -> BarView {
        self.follow(tasks, now_ms);
        let unfinished: Vec<Task> = tasks.iter().copied().filter(|t| !t.state.is_finished()).collect();
        let now = snapshot(&unfinished);
        match &self.hidden {
            Some(h) if *h == now => return BarView::of(BarMode::Hidden, None, 0),
            Some(_) => self.hidden = None,
            None => {}
        }
        if let Some(lead) = unfinished
            .iter()
            .min_by_key(|t| (urgency(t.state), t.position, t.id))
        {
            return self.unfinished(lead, tasks);
        }
        if let Some(id) = self.failed.last() {
            return BarView::of(BarMode::Failed, Some(*id), self.failed.len());
        }
        let listed = |id: TransferId| tasks.iter().any(|t| t.id == id);
        match self.done {
            Some((id, at)) if listed(id) && now_ms.saturating_sub(at) < FLASH_MS => {
                BarView::of(BarMode::Done, Some(id), 1)
            }
            _ => BarView::of(BarMode::Hidden, None, 0),
        }
    }

    fn follow(&mut self, tasks: &[Task], now_ms: i64) {
        let open = std::mem::take(&mut self.open);
        for t in tasks {
            if !t.state.is_finished() {
                self.open.insert(t.id);
            } else if open.contains(&t.id) {
                self.finished(t.id, t.state, now_ms);
            }
        }
        self.failed.retain(|id| {
            tasks
                .iter()
                .any(|t| t.id == *id && t.state == TransferState::Failed)
        });
        if !tasks.iter().any(Task::moving) {
            self.batch.clear();
        }
        self.batch
            .extend(tasks.iter().filter(|t| t.moving()).map(|t| t.id));
    }

    fn unfinished(&self, lead: &Task, tasks: &[Task]) -> BarView {
        let mode = mode_of(lead.state);
        let behind = TransferState::Waiting(WaitReason::Copying);
        let group: Vec<&Task> = tasks
            .iter()
            .filter(|t| {
                !t.state.is_finished()
                    && mode_of(t.state) == mode
                    && (t.state != behind || lead.state == behind)
            })
            .collect();
        let view = BarView::of(mode, Some(lead.id), group.len());
        match mode {
            BarMode::Running => BarView {
                fraction: fraction_of(tasks.iter().filter(|t| {
                    t.moving()
                        || (t.state != TransferState::Canceled
                            && t.state.is_finished()
                            && self.batch.contains(&t.id))
                })),
                eta_secs: eta_of(&group),
                ..view
            },
            BarMode::Question => view,
            _ => BarView {
                fraction: fraction_of(group.iter().copied()),
                reason: shared_reason(&group),
                ..view
            },
        }
    }

    #[must_use]
    pub fn next_change_in(&self, now_ms: i64) -> Option<i64> {
        self.done
            .map(|(_, at)| at.saturating_add(FLASH_MS).saturating_sub(now_ms))
            .filter(|ms| *ms > 0)
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;
    use TransferState::*;

    fn t(id: TransferId, state: TransferState, position: i64) -> Task {
        Task {
            id,
            kind: OperationKind::Copy,
            state,
            position,
            bytes_done: 0,
            bytes_total: 0,
            items_done: 0,
            items_total: 1,
            rate: 0,
        }
    }

    fn sized(id: TransferId, state: TransferState, bytes_done: u64, bytes_total: u64, rate: u64) -> Task {
        Task {
            bytes_done,
            bytes_total,
            rate,
            ..t(id, state, id)
        }
    }

    fn fraction(bar: &mut ActivityBar, tasks: &[Task]) -> f64 {
        bar.view(tasks, 0).fraction
    }

    fn view(bar: &mut ActivityBar, tasks: &[Task], now: i64) -> (BarMode, Option<TransferId>, usize) {
        let v = bar.view(tasks, now);
        (v.mode, v.lead, v.count)
    }

    #[test]
    fn nothing_to_show_is_hidden() {
        let mut bar = ActivityBar::default();
        assert_eq!(view(&mut bar, &[], 0), (BarMode::Hidden, None, 0));
        assert_eq!(
            view(&mut bar, &[t(1, Completed, 0), t(2, Canceled, 1)], 0),
            (BarMode::Hidden, None, 0)
        );
    }

    #[test]
    fn mode_names() {
        let names: Vec<&str> = [
            BarMode::Hidden,
            BarMode::Question,
            BarMode::Running,
            BarMode::Waiting,
            BarMode::Paused,
            BarMode::Failed,
            BarMode::Done,
        ]
        .iter()
        .map(|m| m.name())
        .collect();
        assert_eq!(
            names,
            ["hidden", "question", "running", "waiting", "paused", "failed", "done"]
        );
    }

    #[test]
    fn each_unfinished_state_has_its_mode() {
        let cases = [
            (Queued, BarMode::Running),
            (Running, BarMode::Running),
            (Paused, BarMode::Paused),
            (Waiting(WaitReason::Network), BarMode::Waiting),
            (Waiting(WaitReason::Bridge), BarMode::Waiting),
            (Waiting(WaitReason::Volume), BarMode::Waiting),
            (Waiting(WaitReason::Question), BarMode::Question),
        ];
        for (state, mode) in cases {
            let mut bar = ActivityBar::default();
            assert_eq!(
                view(&mut bar, &[t(7, state, 0)], 0),
                (mode, Some(7), 1),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_question_leads_then_running_then_queue_order() {
        let mut bar = ActivityBar::default();
        let tasks = [
            t(1, Paused, 0),
            t(2, Waiting(WaitReason::Network), 1),
            t(3, Queued, 2),
            t(4, Running, 5),
            t(5, Running, 3),
            t(6, Waiting(WaitReason::Question), 9),
            t(9, Completed, 0),
        ];
        assert_eq!(view(&mut bar, &tasks, 0), (BarMode::Question, Some(6), 1));
        assert_eq!(view(&mut bar, &tasks[..5], 0), (BarMode::Running, Some(5), 3));
        assert_eq!(view(&mut bar, &tasks[..3], 0), (BarMode::Running, Some(3), 1));
        assert_eq!(view(&mut bar, &tasks[..2], 0), (BarMode::Waiting, Some(2), 1));
        assert_eq!(
            view(&mut bar, &[t(8, Running, 4), t(4, Running, 4)], 0),
            (BarMode::Running, Some(4), 2)
        );
    }

    #[test]
    fn success_flashes_then_hides() {
        let mut bar = ActivityBar::default();
        let tasks = [t(3, Completed, 0)];
        bar.finished(3, Completed, 1000);
        assert_eq!(view(&mut bar, &tasks, 1000), (BarMode::Done, Some(3), 1));
        assert_eq!(bar.next_change_in(1000), Some(FLASH_MS));
        assert_eq!(
            view(&mut bar, &tasks, 1000 + FLASH_MS - 1),
            (BarMode::Done, Some(3), 1)
        );
        assert_eq!(bar.next_change_in(1000 + FLASH_MS - 1), Some(1));
        assert_eq!(
            view(&mut bar, &tasks, 1000 + FLASH_MS),
            (BarMode::Hidden, None, 0)
        );
        assert_eq!(bar.next_change_in(1000 + FLASH_MS), None);
    }

    #[test]
    fn failure_stays_until_seen() {
        let mut bar = ActivityBar::default();
        let tasks = [t(4, Failed, 0)];
        bar.finished(4, Failed, 0);
        assert_eq!(
            view(&mut bar, &tasks, 10 * FLASH_MS),
            (BarMode::Failed, Some(4), 1)
        );
        assert_eq!(bar.next_change_in(0), None);
        bar.seen();
        assert_eq!(view(&mut bar, &tasks, 0), (BarMode::Hidden, None, 0));
    }

    #[test]
    fn a_later_success_does_not_hide_a_failure() {
        let mut bar = ActivityBar::default();
        bar.finished(1, Failed, 0);
        bar.finished(2, Completed, 10);
        assert_eq!(
            view(&mut bar, &[t(1, Failed, 0), t(2, Completed, 1)], 20),
            (BarMode::Failed, Some(1), 1)
        );
    }

    #[test]
    fn running_work_comes_before_an_outcome() {
        let mut bar = ActivityBar::default();
        bar.finished(1, Failed, 0);
        let tasks = [t(1, Failed, 0), t(2, Running, 1)];
        assert_eq!(view(&mut bar, &tasks, 0), (BarMode::Running, Some(2), 1));
        assert_eq!(
            view(&mut bar, &[t(1, Failed, 0), t(2, Completed, 1)], 0),
            (BarMode::Failed, Some(1), 1)
        );
    }

    #[test]
    fn canceled_shows_nothing() {
        let mut bar = ActivityBar::default();
        bar.finished(5, Canceled, 0);
        assert_eq!(
            view(&mut bar, &[t(5, Canceled, 0)], 0),
            (BarMode::Hidden, None, 0)
        );
    }

    #[test]
    fn cleared_history_takes_the_outcome_away() {
        let mut bar = ActivityBar::default();
        bar.finished(1, Failed, 0);
        bar.finished(2, Completed, 0);
        assert_eq!(view(&mut bar, &[], 0), (BarMode::Hidden, None, 0));
        assert_eq!(
            view(&mut bar, &[t(2, Completed, 0)], 0),
            (BarMode::Done, Some(2), 1)
        );
    }

    #[test]
    fn swipe_hides_until_the_tasks_change() {
        let mut bar = ActivityBar::default();
        let running = [t(1, Running, 0), t(2, Queued, 1)];
        bar.dismiss(&running);
        assert_eq!(view(&mut bar, &running, 0), (BarMode::Hidden, None, 0));
        assert_eq!(view(&mut bar, &running, 500), (BarMode::Hidden, None, 0));
        let more = [t(1, Running, 0), t(2, Queued, 1), t(3, Queued, 2)];
        assert_eq!(view(&mut bar, &more, 0), (BarMode::Running, Some(1), 3));
        assert_eq!(view(&mut bar, &running, 0), (BarMode::Running, Some(1), 2));
    }

    #[test]
    fn swipe_hides_until_a_state_changes() {
        let mut bar = ActivityBar::default();
        bar.dismiss(&[t(1, Running, 0)]);
        assert_eq!(
            view(&mut bar, &[t(1, Waiting(WaitReason::Question), 0)], 0),
            (BarMode::Question, Some(1), 1)
        );
    }

    #[test]
    fn swiping_an_outcome_counts_as_seen() {
        let mut bar = ActivityBar::default();
        let tasks = [t(1, Failed, 0)];
        bar.finished(1, Failed, 0);
        bar.dismiss(&tasks);
        assert_eq!(view(&mut bar, &tasks, 0), (BarMode::Hidden, None, 0));
        assert_eq!(
            view(&mut bar, &[t(1, Failed, 0), t(2, Running, 1)], 0),
            (BarMode::Running, Some(2), 1)
        );
        bar.finished(2, Completed, 0);
        assert_eq!(
            view(&mut bar, &[t(1, Failed, 0), t(2, Completed, 1)], 0),
            (BarMode::Done, Some(2), 1)
        );
    }

    #[test]
    fn an_end_after_a_swipe_shows_without_a_view_between() {
        let mut bar = ActivityBar::default();
        bar.dismiss(&[]);
        bar.finished(1, Failed, 0);
        assert_eq!(
            view(&mut bar, &[t(1, Failed, 0)], 0),
            (BarMode::Failed, Some(1), 1)
        );
    }

    #[test]
    fn task_from_summary() {
        use crate::ops::OperationKind;
        use crate::transfer::TransferOptions;
        use crate::uri::Uri;
        let s = TransferSummary {
            id: 9,
            kind: OperationKind::Delete,
            title: "x".into(),
            state: Paused,
            dest: Uri::root("a"),
            position: 4,
            created_ms: 0,
            finished_ms: None,
            bytes_total: 0,
            bytes_done: 0,
            items_total: 1,
            items_done: 0,
            items_failed: 0,
            items_skipped: 0,
            error: None,
            options: TransferOptions::default(),
        };
        let expected = Task {
            kind: OperationKind::Delete,
            ..t(9, Paused, 4)
        };
        assert_eq!(Task::new(&s, &ProgressBook::default()), expected);
        let running = TransferSummary {
            state: Running,
            bytes_total: 100,
            items_total: 3,
            items_done: 1,
            ..s
        };
        let mut book = ProgressBook::default();
        book.update(9, 40, 7, Some(1));
        let task = Task::new(&running, &book);
        assert_eq!((task.bytes_done, task.bytes_total, task.rate), (40, 100, 7));
        assert_eq!((task.items_done, task.items_total), (1, 3));
    }

    #[test]
    fn a_delete_behind_a_stopped_copy_leaves_the_bar_to_the_copy() {
        let delete = t(1, Waiting(WaitReason::Copying), 0);
        for (state, mode) in [
            (Paused, BarMode::Paused),
            (Waiting(WaitReason::Network), BarMode::Waiting),
        ] {
            let mut bar = ActivityBar::default();
            assert_eq!(view(&mut bar, &[delete, t(2, state, 1)], 0), (mode, Some(2), 1));
        }
        let mut bar = ActivityBar::default();
        assert_eq!(view(&mut bar, &[delete], 0), (BarMode::Waiting, Some(1), 1));
    }

    #[test]
    fn tasks_that_wait_for_the_same_thing_say_what_for() {
        let mut bar = ActivityBar::default();
        let network = t(1, Waiting(WaitReason::Network), 0);
        let volume = t(3, Waiting(WaitReason::Volume), 2);
        let same = bar.view(
            &[network, t(2, Waiting(WaitReason::Network), 1), t(4, Paused, 3)],
            0,
        );
        assert_eq!((same.count, same.reason), (2, Some(WaitReason::Network)));
        let mixed = bar.view(&[network, volume], 0);
        assert_eq!((mixed.count, mixed.reason), (2, None));
        assert_eq!(bar.view(&[t(4, Paused, 3)], 0).reason, None);
    }

    #[test]
    fn progress_covers_all_that_moves_and_what_already_ended_with_it() {
        let mut bar = ActivityBar::default();
        let a = sized(1, Running, 50, 100, 10);
        let b = sized(2, Queued, 0, 300, 0);
        assert_eq!(fraction(&mut bar, &[a, b]), 0.125);
        let ended = sized(1, Completed, 100, 100, 0);
        let b = sized(2, Running, 60, 300, 10);
        assert_eq!(fraction(&mut bar, &[ended, b]), 0.4);
        let failed = sized(1, Failed, 20, 100, 0);
        assert_eq!(fraction(&mut bar, &[failed, b]), 0.4);
        let canceled = sized(1, Canceled, 50, 100, 0);
        assert_eq!(fraction(&mut bar, &[canceled, b]), 0.2);
        let paused = sized(3, Paused, 90, 100, 0);
        assert_eq!(fraction(&mut bar, &[b, paused]), 0.2);
    }

    #[test]
    fn a_new_round_starts_without_the_last_one() {
        let mut bar = ActivityBar::default();
        let paused = sized(5, Paused, 25, 100, 0);
        fraction(&mut bar, &[sized(1, Running, 50, 100, 10), paused]);
        let ended = sized(1, Completed, 100, 100, 0);
        assert_eq!(fraction(&mut bar, &[ended, paused]), 0.25);
        assert_eq!(
            fraction(&mut bar, &[ended, paused, sized(2, Running, 10, 100, 1)]),
            0.1
        );
    }

    #[test]
    fn tasks_without_bytes_move_by_items() {
        let mut bar = ActivityBar::default();
        let delete = Task {
            items_done: 1,
            items_total: 4,
            ..t(1, Running, 0)
        };
        assert_eq!(fraction(&mut bar, &[delete]), 0.25);
        assert_eq!(
            fraction(
                &mut bar,
                &[Task {
                    items_total: 0,
                    items_done: 0,
                    ..delete
                }]
            ),
            0.0
        );
        let over = sized(2, Running, 150, 100, 1);
        assert_eq!(fraction(&mut bar, &[over]), 1.0);
    }

    #[test]
    fn stopped_and_ended_modes_have_their_own_fill() {
        let mut bar = ActivityBar::default();
        let waiting = sized(1, Waiting(WaitReason::Network), 30, 100, 0);
        assert_eq!(fraction(&mut bar, &[waiting]), 0.3);
        assert_eq!(
            fraction(&mut bar, &[sized(1, Waiting(WaitReason::Question), 30, 100, 0)]),
            1.0
        );
        bar.finished(1, Failed, 0);
        assert_eq!(fraction(&mut bar, &[sized(1, Failed, 30, 100, 0)]), 1.0);
    }

    #[test]
    fn time_left_covers_every_moving_task() {
        let mut bar = ActivityBar::default();
        let a = sized(1, Running, 50, 100, 10);
        let b = sized(2, Queued, 0, 101, 0);
        assert_eq!(bar.view(&[a], 0).eta_secs, Some(5));
        assert_eq!(bar.view(&[a, b], 0).eta_secs, Some(16));
        assert_eq!(bar.view(&[a, sized(3, Paused, 0, 1000, 0)], 0).eta_secs, Some(5));
        assert_eq!(bar.view(&[sized(3, Paused, 10, 1000, 5)], 0).eta_secs, None);
        let resumed = sized(2, Queued, 0, 50, 90);
        assert_eq!(bar.view(&[a, resumed], 0).eta_secs, Some(10));
    }

    #[test]
    fn a_task_seen_moving_ends_in_view_before_its_end_is_told() {
        for (state, mode) in [(Completed, BarMode::Done), (Failed, BarMode::Failed)] {
            for before in [Running, Waiting(WaitReason::Question)] {
                let mut bar = ActivityBar::default();
                bar.view(&[t(1, before, 0)], 0);
                assert_eq!(view(&mut bar, &[t(1, state, 0)], 100), (mode, Some(1), 1));
                bar.finished(1, state, 110);
                assert_eq!(view(&mut bar, &[t(1, state, 0)], 110), (mode, Some(1), 1));
                bar.seen();
                assert_eq!(view(&mut bar, &[t(1, state, 0)], 120), (BarMode::Hidden, None, 0));
            }
        }
        let mut bar = ActivityBar::default();
        assert_eq!(view(&mut bar, &[t(1, Failed, 0)], 0), (BarMode::Hidden, None, 0));
    }

    #[test]
    fn no_time_left_when_it_would_be_wrong() {
        let mut bar = ActivityBar::default();
        let copy = sized(1, Running, 50, 100, 10);
        let delete = Task {
            kind: OperationKind::Delete,
            ..sized(3, Running, 0, 5000, 0)
        };
        for other in [t(2, Running, 1), sized(-1, Running, 0, 10, 0), delete] {
            assert_eq!(bar.view(&[copy, other], 0).eta_secs, None, "{other:?}");
        }
        assert_eq!(bar.view(&[sized(1, Running, 0, 100, 0)], 0).eta_secs, None);
        assert_eq!(bar.view(&[sized(1, Running, 100, 100, 10)], 0).eta_secs, None);
    }

    #[test]
    fn failures_add_up_until_seen_or_retried() {
        let mut bar = ActivityBar::default();
        bar.finished(1, Failed, 0);
        bar.finished(2, Failed, 0);
        bar.finished(1, Failed, 0);
        let both = [t(1, Failed, 0), t(2, Failed, 1)];
        assert_eq!(view(&mut bar, &both, 0), (BarMode::Failed, Some(1), 2));
        let retried = [t(1, Completed, 0), t(2, Failed, 1)];
        assert_eq!(view(&mut bar, &retried, 0), (BarMode::Failed, Some(2), 1));
        assert_eq!(view(&mut bar, &both, 0), (BarMode::Failed, Some(2), 1));
        bar.seen();
        assert_eq!(view(&mut bar, &both, 0), (BarMode::Hidden, None, 0));
    }
}
