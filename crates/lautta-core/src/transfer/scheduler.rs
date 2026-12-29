// SPDX-License-Identifier: LGPL-2.1-or-later

use super::model::TransferId;
use crate::num::At as _;
use std::collections::{HashMap, HashSet, VecDeque};

pub const LOCAL_LIMIT: usize = 2;
pub const DEFAULT_REMOTE_LIMIT: usize = 2;
pub const MIN_REMOTE_LIMIT: usize = 1;
pub const MAX_REMOTE_LIMIT: usize = 2;

#[must_use]
pub fn is_bridge_location(location: &str) -> bool {
    location.starts_with("nv-")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemRef {
    pub transfer: TransferId,
    pub seq: u32,
}

#[derive(Debug, Clone)]
struct Entry {
    id: TransferId,
    location: String,
    reads: Vec<String>,
    runnable: bool,
    pending: VecDeque<(u32, bool)>,
    running: u32,
    barrier_running: bool,
    aside: HashSet<u32>,
}

impl Entry {
    fn busy(&self) -> usize {
        (self.running as usize).saturating_sub(self.aside.len())
    }

    fn uses(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.location)
            .chain(&self.reads)
            .map(String::as_str)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Sim {
    taken: usize,
    running: u32,
    barrier_running: bool,
}

#[derive(Debug, Clone)]
pub struct Scheduler {
    entries: Vec<Entry>,
    local_limit: usize,
    remote_limit: usize,
    remote_limits: HashMap<String, usize>,
    global_limit: Option<usize>,
    cursor: usize,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            local_limit: LOCAL_LIMIT,
            remote_limit: DEFAULT_REMOTE_LIMIT,
            remote_limits: HashMap::new(),
            global_limit: None,
            cursor: 0,
        }
    }
}

impl Scheduler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_limits(&mut self, local: usize, remote: usize) {
        self.local_limit = local.max(1);
        self.remote_limit = remote.clamp(MIN_REMOTE_LIMIT, MAX_REMOTE_LIMIT);
    }

    pub fn set_remote_limit(&mut self, location: &str, limit: usize) {
        self.remote_limits.insert(
            location.to_owned(),
            limit.clamp(MIN_REMOTE_LIMIT, MAX_REMOTE_LIMIT),
        );
    }

    pub fn set_global_limit(&mut self, limit: Option<usize>) {
        self.global_limit = limit.map(|l| l.max(1));
    }

    #[must_use]
    pub fn limit_for(&self, location: &str) -> usize {
        if !is_bridge_location(location) {
            return self.local_limit;
        }
        self.remote_limits
            .get(location)
            .copied()
            .unwrap_or(self.remote_limit)
    }

    pub fn add(&mut self, id: TransferId, location: &str, items: impl IntoIterator<Item = (u32, bool)>) {
        self.remove(id);
        self.entries.push(Entry {
            id,
            location: location.to_owned(),
            reads: Vec::new(),
            runnable: true,
            pending: items.into_iter().collect(),
            running: 0,
            barrier_running: false,
            aside: HashSet::new(),
        });
    }

    pub fn reads_from(&mut self, id: TransferId, servers: Vec<String>) {
        if let Some(e) = self.entry_mut(id) {
            e.reads = servers;
        }
    }

    pub fn remove(&mut self, id: TransferId) {
        self.entries.retain(|e| e.id != id);
    }

    #[must_use]
    pub fn contains(&self, id: TransferId) -> bool {
        self.entries.iter().any(|e| e.id == id)
    }

    pub fn set_runnable(&mut self, id: TransferId, runnable: bool) {
        if let Some(e) = self.entry_mut(id) {
            e.runnable = runnable;
        }
    }

    pub fn requeue(&mut self, id: TransferId, items: impl IntoIterator<Item = (u32, bool)>) {
        if let Some(e) = self.entry_mut(id) {
            let mut known: HashSet<u32> = e.pending.iter().map(|p| p.0).collect();
            e.pending
                .extend(items.into_iter().filter(|item| known.insert(item.0)));
            e.pending.make_contiguous().sort_by_key(|p| p.0);
        }
    }

    pub fn drop_pending(&mut self, id: TransferId, keep: impl Fn(u32) -> bool) {
        if let Some(e) = self.entry_mut(id) {
            e.pending.retain(|p| keep(p.0));
        }
    }

    #[must_use]
    pub fn pending_count(&self, id: TransferId) -> usize {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map_or(0, |e| e.pending.len())
    }

    #[must_use]
    pub fn running_count(&self, id: TransferId) -> usize {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map_or(0, |e| e.running as usize)
    }

    pub fn running_in(&self, location: &str) -> usize {
        self.entries
            .iter()
            .filter(|e| e.uses().any(|l| l == location))
            .map(Entry::busy)
            .sum()
    }

    #[must_use]
    pub fn order(&self) -> Vec<TransferId> {
        self.entries.iter().map(|e| e.id).collect()
    }

    pub fn move_up(&mut self, id: TransferId) -> bool {
        match self.entries.iter().position(|e| e.id == id) {
            Some(i) if i > 0 => {
                self.entries.swap(i, i.saturating_sub(1));
                true
            }
            _ => false,
        }
    }

    pub fn move_down(&mut self, id: TransferId) -> bool {
        match self.entries.iter().position(|e| e.id == id) {
            Some(i) if i.saturating_add(1) < self.entries.len() => {
                self.entries.swap(i, i.saturating_add(1));
                true
            }
            _ => false,
        }
    }

    pub fn move_to_top(&mut self, id: TransferId) -> bool {
        match self.entries.iter().position(|e| e.id == id) {
            Some(i) if i > 0 => {
                let e = self.entries.remove(i);
                self.entries.insert(0, e);
                true
            }
            _ => false,
        }
    }

    pub fn item_finished(&mut self, item: ItemRef) {
        if let Some(e) = self.entry_mut(item.transfer) {
            e.running = e.running.saturating_sub(1);
            e.aside.remove(&item.seq);
            if e.running == 0 {
                e.barrier_running = false;
            }
        }
    }

    pub fn step_aside(&mut self, item: ItemRef, on: bool) {
        if let Some(e) = self.entry_mut(item.transfer) {
            if on {
                e.aside.insert(item.seq);
            } else {
                e.aside.remove(&item.seq);
            }
        }
    }

    #[must_use]
    pub fn next_runnable(&self) -> Vec<ItemRef> {
        self.compute().0.into_iter().map(|(item, _)| item).collect()
    }

    pub fn start_runnable(&mut self) -> Vec<ItemRef> {
        let (picked, cursor) = self.compute();
        self.cursor = cursor;
        for (item, barrier) in &picked {
            if let Some(e) = self.entry_mut(item.transfer) {
                e.pending.pop_front();
                e.running = e.running.saturating_add(1);
                e.barrier_running = *barrier;
            }
        }
        picked.into_iter().map(|(item, _)| item).collect()
    }

    fn entry_mut(&mut self, id: TransferId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    fn locations(&self) -> Vec<&str> {
        let mut seen: Vec<&str> = Vec::new();
        for e in &self.entries {
            if !seen.contains(&e.location.as_str()) {
                seen.push(&e.location);
            }
        }
        seen
    }

    fn compute(&self) -> (Vec<(ItemRef, bool)>, usize) {
        let locations = self.locations();
        let n = locations.len();
        if n == 0 {
            return (Vec::new(), 0);
        }
        let start = self.cursor.checked_rem(n).unwrap_or(0);
        let mut sims: Vec<Sim> = self
            .entries
            .iter()
            .map(|e| Sim {
                taken: 0,
                running: e.running,
                barrier_running: e.barrier_running,
            })
            .collect();
        let mut load: HashMap<&str, usize> = HashMap::new();
        for location in self.entries.iter().flat_map(Entry::uses) {
            load.entry(location).or_insert_with(|| self.running_in(location));
        }
        let mut picked = Vec::new();
        let mut last = None;
        let mut total: usize = self.entries.iter().map(Entry::busy).sum();
        let rounds: usize = self.entries.iter().map(|e| e.pending.len()).sum();
        for _ in 0..rounds {
            let before = picked.len();
            for k in 0..n {
                let li = start.saturating_add(k).checked_rem(n).unwrap_or(0);
                let loc = locations.at(li);
                if self.global_limit.is_some_and(|g| total >= g) {
                    continue;
                }
                if let Some(item) = self.pick_from(loc, &mut sims, &mut load) {
                    total = total.saturating_add(1);
                    picked.push(item);
                    last = Some(li);
                }
            }
            if picked.len() == before {
                break;
            }
        }
        (
            picked,
            last.map_or(self.cursor, |l| l.saturating_add(1).checked_rem(n).unwrap_or(0)),
        )
    }

    fn pick_from<'a>(
        &'a self,
        location: &str,
        sims: &mut [Sim],
        load: &mut HashMap<&'a str, usize>,
    ) -> Option<(ItemRef, bool)> {
        let full = |l: &str, load: &HashMap<&str, usize>| {
            load.get(l).is_some_and(|in_use| *in_use >= self.limit_for(l))
        };
        let mut kept_free: HashSet<&str> = HashSet::new();
        for (i, e) in self.entries.iter().enumerate() {
            let blocked = e.uses().any(|l| full(l, load));
            if blocked && e.runnable && sims.at(i).running == 0 && !e.pending.is_empty() {
                kept_free.extend(e.uses());
            }
            if sims.at(i).running > 0 && e.uses().any(|l| kept_free.contains(l)) {
                continue;
            }
            if e.location != location || !e.runnable || blocked || !e.aside.is_empty() {
                continue;
            }
            let Some(sim) = sims.get_mut(i) else {
                continue;
            };
            let Some(&(seq, barrier)) = e.pending.get(sim.taken) else {
                continue;
            };
            if sim.barrier_running || (barrier && sim.running > 0) {
                continue;
            }
            sim.taken = sim.taken.saturating_add(1);
            sim.running = sim.running.saturating_add(1);
            sim.barrier_running = barrier;
            for l in e.uses() {
                let count = load.entry(l).or_default();
                *count = count.saturating_add(1);
            }
            return Some((ItemRef { transfer: e.id, seq }, barrier));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(n: u32) -> Vec<(u32, bool)> {
        (0..n).map(|i| (i, false)).collect()
    }

    fn r(transfer: TransferId, seq: u32) -> ItemRef {
        ItemRef { transfer, seq }
    }

    #[test]
    fn local_limit_is_two() {
        let mut s = Scheduler::new();
        s.add(1, "user-documents", files(5));
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(1, 1)]);
        assert!(s.start_runnable().is_empty());
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(1, 2)]);
        assert_eq!(s.running_in("user-documents"), 2);
        assert_eq!(s.pending_count(1), 2);
        assert_eq!(s.running_count(1), 2);
    }

    #[test]
    fn remote_limit_default_override_and_clamp() {
        let mut s = Scheduler::new();
        s.add(1, "nv-a", files(10));
        assert_eq!(s.limit_for("nv-a"), 2);
        assert_eq!(s.next_runnable().len(), 2);
        s.set_remote_limit("nv-a", 1);
        assert_eq!(s.next_runnable().len(), 1);
        s.set_remote_limit("nv-a", 99);
        assert_eq!(s.limit_for("nv-a"), 2);
        s.set_remote_limit("nv-a", 0);
        assert_eq!(s.limit_for("nv-a"), 1);
        assert_eq!(s.limit_for("vol-1"), 2);
        s.set_remote_limit("vol-1", 6);
        assert_eq!(s.limit_for("vol-1"), 2);
    }

    #[test]
    fn both_limits_can_be_chosen_and_one_server_may_have_its_own() {
        let mut s = Scheduler::new();
        s.set_limits(4, 1);
        s.set_remote_limit("nv-b", 2);
        let limits = |s: &Scheduler| ["vol-1", "nv-a", "nv-b"].map(|l| s.limit_for(l));
        assert_eq!(limits(&s), [4, 1, 2]);
        s.set_limits(0, 0);
        assert_eq!(limits(&s), [1, 1, 2]);
        s.set_limits(3, 9);
        assert_eq!(limits(&s), [3, 2, 2]);
    }

    #[test]
    fn an_item_that_steps_aside_frees_its_slot_and_its_transfer_starts_nothing_else() {
        let mut s = Scheduler::new();
        s.set_global_limit(Some(2));
        s.add(1, "user-documents", files(5));
        s.add(2, "user-documents", files(5));
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(1, 1)]);
        s.step_aside(r(1, 0), true);
        assert_eq!((s.running_in("user-documents"), s.running_count(1)), (1, 2));
        assert_eq!(s.start_runnable(), vec![r(2, 0)]);
        s.item_finished(r(1, 1));
        assert_eq!(s.start_runnable(), vec![r(2, 1)]);
        s.step_aside(r(1, 0), false);
        assert_eq!(s.running_in("user-documents"), 3);
        s.item_finished(r(2, 0));
        s.item_finished(r(2, 1));
        assert_eq!(s.start_runnable(), vec![r(1, 2)]);
        s.step_aside(r(1, 0), true);
        s.item_finished(r(1, 0));
        s.item_finished(r(1, 2));
        assert_eq!(s.running_in("user-documents"), 0);
        assert_eq!(s.start_runnable(), vec![r(1, 3), r(1, 4)]);
    }

    #[test]
    fn next_runnable_does_not_mutate() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(3));
        let first = s.next_runnable();
        assert_eq!(first, s.next_runnable());
        assert_eq!(s.running_count(1), 0);
        assert_eq!(s.start_runnable(), first);
    }

    #[test]
    fn fifo_within_a_location() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(1));
        s.add(2, "a", files(3));
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(2, 0)]);
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(2, 1)]);
    }

    #[test]
    fn round_robin_across_locations() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(4));
        s.add(2, "nv-b", files(4));
        s.add(3, "c", files(4));
        let order: Vec<TransferId> = s.start_runnable().iter().map(|i| i.transfer).collect();
        assert_eq!(order, vec![1, 2, 3, 1, 2, 3]);
    }

    #[test]
    fn busy_location_does_not_starve_others() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(10));
        s.add(2, "nv-b", files(10));
        assert_eq!(s.start_runnable().len(), 4);
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(1, 2)]);
        s.item_finished(r(2, 0));
        assert_eq!(s.start_runnable(), vec![r(2, 2)]);
    }

    #[test]
    fn a_download_takes_a_slot_of_the_server_it_reads_from() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(3));
        s.reads_from(1, vec!["nv-b".into()]);
        s.add(2, "nv-b", files(3));
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(2, 0)]);
        assert_eq!((s.running_in("a"), s.running_in("nv-b")), (1, 2));
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(1, 1)], "each side gets its turn");
        s.item_finished(r(2, 0));
        s.add(3, "a", files(1));
        assert_eq!(s.start_runnable(), vec![r(2, 1), r(3, 0)]);
        assert_eq!((s.running_in("a"), s.running_in("nv-b")), (2, 2));
    }

    #[test]
    fn a_download_gets_its_turn_between_a_local_copy_and_an_upload() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(2));
        s.reads_from(1, vec!["nv-b".into()]);
        s.add(2, "a", files(9));
        s.add(3, "nv-b", files(9));
        s.set_runnable(1, false);
        let mut running: VecDeque<ItemRef> = s.start_runnable().into();
        assert_eq!(running.len(), 4);
        s.set_runnable(1, true);
        let mut downloads = 0;
        for _ in 0..6 {
            s.item_finished(running.pop_front().unwrap());
            let started = s.start_runnable();
            downloads += started.iter().filter(|i| i.transfer == 1).count();
            running.extend(started);
        }
        assert_eq!(downloads, 2);
    }

    #[test]
    fn a_slot_is_kept_free_only_for_a_download_that_waits_for_its_first() {
        let left_for_the_copy = |pending: u32, runnable: bool| {
            let mut s = Scheduler::new();
            s.set_remote_limit("nv-b", 1);
            s.add(9, "nv-b", files(1));
            assert_eq!(s.start_runnable(), vec![r(9, 0)]);
            s.add(1, "a", files(pending));
            s.reads_from(1, vec!["nv-b".into()]);
            s.set_runnable(1, runnable);
            s.add(2, "a", files(5));
            s.start_runnable().len()
        };
        assert_eq!(left_for_the_copy(1, true), 1);
        assert_eq!(left_for_the_copy(1, false), 2, "paused");
        assert_eq!(left_for_the_copy(0, true), 2, "nothing left to start");
        let mut s = Scheduler::new();
        s.set_limits(3, 1);
        s.add(1, "a", files(2));
        s.reads_from(1, vec!["nv-b".into()]);
        s.add(2, "a", files(5));
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(2, 0), r(2, 1)]);
    }

    #[test]
    fn a_full_server_holds_up_its_own_downloads_only() {
        let mut s = Scheduler::new();
        s.set_remote_limit("nv-b", 1);
        for (id, server) in [(1, "nv-b"), (2, "nv-b"), (3, "nv-c")] {
            s.add(id, "a", files(1));
            s.reads_from(id, vec![server.into()]);
        }
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(3, 0)]);
        s.item_finished(r(3, 0));
        assert!(s.start_runnable().is_empty());
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(2, 0)]);
    }

    #[test]
    fn global_cap_rotates_the_first_served_location() {
        let mut s = Scheduler::new();
        s.set_global_limit(Some(3));
        s.add(1, "a", files(9));
        s.add(2, "c", files(9));
        let first: Vec<TransferId> = s.start_runnable().iter().map(|i| i.transfer).collect();
        assert_eq!(first, vec![1, 2, 1]);
        s.item_finished(r(1, 0));
        s.item_finished(r(2, 0));
        let second: Vec<TransferId> = s.start_runnable().iter().map(|i| i.transfer).collect();
        assert_eq!(second, vec![2, 1]);
        assert!(s.start_runnable().is_empty());
        s.set_global_limit(None);
        assert_eq!(s.start_runnable().len(), 1);
    }

    #[test]
    fn barriers_run_alone_and_in_order() {
        let mut s = Scheduler::new();
        s.add(
            1,
            "a",
            vec![(0, true), (1, false), (2, false), (3, true), (4, false)],
        );
        assert_eq!(s.start_runnable(), vec![r(1, 0)]);
        assert!(s.start_runnable().is_empty());
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(1, 1), r(1, 2)]);
        assert!(s.start_runnable().is_empty());
        s.item_finished(r(1, 1));
        assert!(s.start_runnable().is_empty());
        s.item_finished(r(1, 2));
        assert_eq!(s.start_runnable(), vec![r(1, 3)]);
        s.item_finished(r(1, 3));
        assert_eq!(s.start_runnable(), vec![r(1, 4)]);
    }

    #[test]
    fn barrier_waits_for_earlier_items_started_in_the_same_batch() {
        let mut s = Scheduler::new();
        s.add(1, "a", vec![(0, false), (1, true), (2, false)]);
        assert_eq!(s.start_runnable(), vec![r(1, 0)]);
        s.item_finished(r(1, 0));
        assert_eq!(s.start_runnable(), vec![r(1, 1)]);
    }

    #[test]
    fn barrier_in_one_transfer_does_not_block_another() {
        let mut s = Scheduler::new();
        s.add(1, "a", vec![(0, true), (1, false)]);
        s.add(2, "a", files(2));
        assert_eq!(s.start_runnable(), vec![r(1, 0), r(2, 0)]);
    }

    #[test]
    fn not_runnable_transfers_are_skipped() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(2));
        s.add(2, "a", files(2));
        s.set_runnable(1, false);
        assert_eq!(s.start_runnable(), vec![r(2, 0), r(2, 1)]);
        s.set_runnable(1, true);
        s.item_finished(r(2, 0));
        assert_eq!(s.start_runnable(), vec![r(1, 0)]);
    }

    #[test]
    fn reorder_changes_service_order() {
        let mut s = Scheduler::new();
        for id in 1..=3 {
            s.add(id, "a", files(1));
        }
        assert!(s.move_to_top(3));
        assert_eq!(s.order(), vec![3, 1, 2]);
        assert!(s.move_down(3));
        assert_eq!(s.order(), vec![1, 3, 2]);
        assert!(s.move_up(2));
        assert_eq!(s.order(), vec![1, 2, 3]);
        assert!(!s.move_up(1));
        assert!(!s.move_down(3));
        assert!(!s.move_to_top(1));
        assert!(!s.move_up(99) && !s.move_down(99) && !s.move_to_top(99));
        s.move_to_top(2);
        assert_eq!(s.start_runnable(), vec![r(2, 0), r(1, 0)]);
    }

    #[test]
    fn requeue_keeps_plan_order_and_ignores_duplicates() {
        let mut s = Scheduler::new();
        s.add(1, "a", vec![(5, false)]);
        s.requeue(1, vec![(2, false), (9, false), (5, false), (7, false)]);
        s.set_remote_limit("a", 1);
        assert_eq!(s.pending_count(1), 4);
        let started: Vec<u32> = s.start_runnable().iter().map(|i| i.seq).collect();
        assert_eq!(started, vec![2, 5]);
        s.requeue(99, files(1));
    }

    #[test]
    fn drop_pending_and_remove() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(4));
        s.drop_pending(1, |seq| seq >= 2);
        assert_eq!(s.pending_count(1), 2);
        assert!(s.contains(1));
        s.remove(1);
        assert!(!s.contains(1));
        assert!(s.start_runnable().is_empty());
        assert_eq!(s.pending_count(1), 0);
        assert_eq!(s.running_count(1), 0);
    }

    #[test]
    fn readding_replaces_the_entry() {
        let mut s = Scheduler::new();
        s.add(1, "a", files(1));
        s.add(1, "a", files(3));
        assert_eq!(s.order(), vec![1]);
        assert_eq!(s.pending_count(1), 3);
    }

    #[test]
    fn finishing_unknown_item_is_harmless() {
        let mut s = Scheduler::new();
        s.item_finished(r(1, 1));
        s.add(1, "a", files(1));
        s.item_finished(r(1, 0));
        assert_eq!(s.running_count(1), 0);
        assert_eq!(s.start_runnable(), vec![r(1, 0)]);
    }
}
