// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::Entry;
use crate::filter::FilterOptions;
use crate::num::At as _;
use crate::num::Num as _;
use crate::sort::{compare_rows, sort_indices, SortKey, SortOptions, SortRecord};
use crate::viewprefs::ViewPrefs;
use std::collections::{HashMap, HashSet};

pub const LARGE_FOLDER_THRESHOLD: usize = 20_000;
pub const MAX_INSERT_RUNS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListChange {
    Insert { index: usize, count: usize },
    Remove { index: usize, count: usize },
    Update { index: usize },
    Reset,
}

pub struct ListingState {
    raw: Vec<Entry>,
    records: Vec<SortRecord>,
    by_name: HashMap<Vec<u8>, u32>,
    visible: Vec<u32>,
    sort: SortOptions,
    filter: FilterOptions,
    selection: HashSet<Vec<u8>>,
    stale: bool,
    loading: bool,
}

crate::opaque_debug!(ListingState);

impl Default for ListingState {
    fn default() -> Self {
        Self::new(SortOptions::default(), FilterOptions::default())
    }
}

impl ListingState {
    #[must_use]
    pub fn new(sort: SortOptions, filter: FilterOptions) -> Self {
        Self {
            raw: Vec::new(),
            records: Vec::new(),
            by_name: HashMap::new(),
            visible: Vec::new(),
            sort,
            filter,
            selection: HashSet::new(),
            stale: false,
            loading: true,
        }
    }

    #[must_use]
    pub fn from_prefs(prefs: &ViewPrefs) -> Self {
        Self::new(
            prefs.sort_options(),
            FilterOptions::with_hidden(prefs.show_hidden),
        )
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    #[must_use]
    pub fn total_len(&self) -> usize {
        self.raw.len()
    }

    pub fn has_folders(&self) -> bool {
        self.raw.iter().any(Entry::is_dir)
    }

    #[must_use]
    pub fn entry_at(&self, visible_index: usize) -> Option<&Entry> {
        let raw_index = *self.visible.get(visible_index)?;
        self.raw.get(raw_index as usize)
    }

    #[must_use]
    pub fn index_of(&self, name: &[u8]) -> Option<usize> {
        let raw_index = *self.by_name.get(name)?;
        self.visible.iter().position(|&r| r == raw_index)
    }

    pub fn visible_entries(&self) -> impl Iterator<Item = &Entry> + '_ {
        self.visible.iter().filter_map(|&r| self.raw.get(r as usize))
    }

    #[must_use]
    pub fn permutation(&self) -> &[u32] {
        &self.visible
    }

    #[must_use]
    pub fn entry_named(&self, name: &[u8]) -> Option<&Entry> {
        self.by_name.get(name).and_then(|&i| self.raw.get(i as usize))
    }

    #[must_use]
    pub fn sort(&self) -> &SortOptions {
        &self.sort
    }

    #[must_use]
    pub fn filter(&self) -> &FilterOptions {
        &self.filter
    }

    #[must_use]
    pub fn effective_sort(&self) -> SortOptions {
        if self.is_large() {
            SortOptions {
                key: SortKey::Name,
                descending: false,
                folders_first: self.sort.folders_first,
            }
        } else {
            self.sort
        }
    }

    #[must_use]
    pub fn is_large(&self) -> bool {
        self.raw.len() > LARGE_FOLDER_THRESHOLD
    }

    #[must_use]
    pub fn sections_enabled(&self) -> bool {
        !self.is_large()
    }

    #[must_use]
    pub fn thumbnails_enabled(&self) -> bool {
        !self.is_large()
    }

    #[must_use]
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    pub fn set_stale(&mut self, stale: bool) {
        self.stale = stale;
    }

    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn apply_batch(&mut self, batch: Vec<Entry>) -> Vec<ListChange> {
        let was_large = self.is_large();
        let first_new = self.raw.len();
        let mut changed = HashSet::new();
        for entry in batch {
            if let Some(i) = self.upsert(entry) {
                changed.insert(i);
            }
        }
        if changed.is_empty() && was_large == self.is_large() {
            return self.merge_new(first_new);
        }
        let old_visible = self.visible.clone();
        self.reconcile(&old_visible, was_large, &changed)
    }

    fn merge_new(&mut self, first_new: usize) -> Vec<ListChange> {
        let mut fresh: Vec<u32> = (first_new.to_u32()..self.raw.len().to_u32())
            .filter(|&i| self.raw.get(i as usize).is_some_and(|e| self.filter.matches(e)))
            .collect();
        if fresh.is_empty() {
            return Vec::new();
        }
        let opts = self.effective_sort();
        sort_indices(&mut fresh, &self.raw, &self.records, &opts);
        let old = std::mem::take(&mut self.visible);
        let mut merged = Vec::with_capacity(old.len().saturating_add(fresh.len()));
        let mut changes: Vec<ListChange> = Vec::new();
        let mut old_iter = old.into_iter().peekable();
        for f in fresh {
            while let Some(&o) = old_iter.peek() {
                if compare_rows(&self.raw, &self.records, f, o, &opts) == std::cmp::Ordering::Less {
                    break;
                }
                merged.push(o);
                old_iter.next();
            }
            let at = merged.len();
            match changes.last_mut() {
                Some(ListChange::Insert { index, count }) if (*index).saturating_add(*count) == at => {
                    *count = (*count).saturating_add(1);
                }
                _ => changes.push(ListChange::Insert { index: at, count: 1 }),
            }
            merged.push(f);
        }
        merged.extend(old_iter);
        self.visible = merged;
        if changes.len() > MAX_INSERT_RUNS {
            return vec![ListChange::Reset];
        }
        changes
    }

    pub fn finish(&mut self) {
        self.loading = false;
        self.stale = false;
    }

    pub fn show_cached(&mut self, cached: Vec<Entry>) -> Vec<ListChange> {
        let changes = self.apply_batch(cached);
        self.stale = true;
        changes
    }

    pub fn replace_with_fresh(&mut self, fresh: Vec<Entry>) -> Vec<ListChange> {
        if self.same_entries(&fresh) {
            self.stale = false;
            self.loading = false;
            return Vec::new();
        }
        let was_large = self.is_large();
        let old_raw = std::mem::take(&mut self.raw);
        let old_visible = std::mem::take(&mut self.visible);
        let old_by_name = std::mem::take(&mut self.by_name);
        let mut old_records = std::mem::take(&mut self.records);
        for entry in fresh {
            let kept = old_by_name
                .get(&entry.name)
                .map(|&o| o as usize)
                .filter(|&o| old_raw.get(o) == Some(&entry) && !self.by_name.contains_key(&entry.name))
                .and_then(|o| old_records.get_mut(o))
                .map(|record| std::mem::replace(record, SortRecord::empty()));
            match kept {
                Some(record) => {
                    self.by_name.insert(entry.name.clone(), self.raw.len().to_u32());
                    self.records.push(record);
                    self.raw.push(entry);
                }
                None => {
                    self.upsert(entry);
                }
            }
        }
        let by_name = &self.by_name;
        self.selection.retain(|n| by_name.contains_key(n));
        self.stale = false;
        self.loading = false;

        let new_visible = self.compute_visible();
        let changes = if was_large == self.is_large() {
            let mut old_pos = vec![None; old_raw.len()];
            for (i, &r) in old_visible.iter().enumerate() {
                old_pos.put(r as usize, Some(i));
            }
            let mapping: Vec<Option<usize>> = new_visible
                .iter()
                .map(|&r| {
                    let name = &self.raw.get(r as usize)?.name;
                    old_by_name.get(name).and_then(|&o| old_pos.at(o as usize))
                })
                .collect();
            diff_from_mapping(old_visible.len(), &mapping, |j, i| {
                old_raw.get(old_visible.at(i) as usize) != self.raw.get(new_visible.at(j) as usize)
            })
        } else {
            vec![ListChange::Reset]
        };
        self.visible = new_visible;
        changes
    }

    pub fn set_sort(&mut self, sort: SortOptions) -> Vec<ListChange> {
        if sort == self.sort {
            return Vec::new();
        }
        self.sort = sort;
        let old_visible = self.visible.clone();
        self.reconcile(&old_visible, self.is_large(), &HashSet::new())
    }

    pub fn set_filter(&mut self, filter: FilterOptions) -> Vec<ListChange> {
        if filter == self.filter {
            return Vec::new();
        }
        self.filter = filter;
        let old_visible = self.visible.clone();
        self.reconcile(&old_visible, self.is_large(), &HashSet::new())
    }

    #[must_use]
    pub fn is_selected(&self, name: &[u8]) -> bool {
        self.selection.contains(name)
    }

    #[must_use]
    pub fn selection_len(&self) -> usize {
        self.selection.len()
    }

    #[must_use]
    pub fn selected_folders(&self) -> usize {
        self.selection
            .iter()
            .filter(|n| self.entry_named(n).is_some_and(Entry::is_dir))
            .count()
    }

    pub fn select(&mut self, name: &[u8]) -> Vec<ListChange> {
        if !self.by_name.contains_key(name) || !self.selection.insert(name.to_vec()) {
            return Vec::new();
        }
        self.row_update(name)
    }

    pub fn toggle(&mut self, name: &[u8]) -> Vec<ListChange> {
        if self.selection.remove(name) {
            return self.row_update(name);
        }
        self.select(name)
    }

    pub fn select_all(&mut self) -> Vec<ListChange> {
        let mut changes = Vec::new();
        for (i, &r) in self.visible.iter().enumerate() {
            if self
                .raw
                .get(r as usize)
                .is_some_and(|e| self.selection.insert(e.name.clone()))
            {
                changes.push(ListChange::Update { index: i });
            }
        }
        changes
    }

    pub fn clear_selection(&mut self) -> Vec<ListChange> {
        let changes = self
            .visible
            .iter()
            .enumerate()
            .filter(|(_, &r)| {
                self.raw
                    .get(r as usize)
                    .is_some_and(|e| self.selection.contains(&e.name))
            })
            .map(|(index, _)| ListChange::Update { index })
            .collect();
        self.selection.clear();
        changes
    }

    #[must_use]
    pub fn selected_names(&self) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = self
            .visible_entries()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| e.name.clone())
            .collect();
        let shown: HashSet<&Vec<u8>> = out.iter().collect();
        let mut hidden: Vec<Vec<u8>> = self
            .selection
            .iter()
            .filter(|n| !shown.contains(n))
            .cloned()
            .collect();
        hidden.sort();
        out.extend(hidden);
        out
    }

    fn same_entries(&self, fresh: &[Entry]) -> bool {
        if fresh.len() != self.raw.len() {
            return false;
        }
        let mut seen = vec![false; self.raw.len()];
        fresh.iter().all(|e| match self.by_name.get(&e.name) {
            Some(&i) if !seen.at(i as usize) && self.raw.get(i as usize) == Some(e) => {
                seen.put(i as usize, true);
                true
            }
            _ => false,
        })
    }

    fn row_update(&self, name: &[u8]) -> Vec<ListChange> {
        self.index_of(name)
            .map(|index| vec![ListChange::Update { index }])
            .unwrap_or_default()
    }

    fn upsert(&mut self, entry: Entry) -> Option<u32> {
        if let Some(&i) = self.by_name.get(&entry.name) {
            if let (Some(raw), Some(record)) =
                (self.raw.get_mut(i as usize), self.records.get_mut(i as usize))
            {
                if *raw == entry {
                    return None;
                }
                *record = SortRecord::for_entry(&entry);
                *raw = entry;
            }
            return Some(i);
        }
        let i = self.raw.len().to_u32();
        self.by_name.insert(entry.name.clone(), i);
        self.records.push(SortRecord::for_entry(&entry));
        self.raw.push(entry);
        None
    }

    fn compute_visible(&self) -> Vec<u32> {
        let mut idx: Vec<u32> = (0..self.raw.len().to_u32())
            .filter(|&i| self.raw.get(i as usize).is_some_and(|e| self.filter.matches(e)))
            .collect();
        sort_indices(&mut idx, &self.raw, &self.records, &self.effective_sort());
        idx
    }

    fn reconcile(&mut self, old_visible: &[u32], was_large: bool, changed: &HashSet<u32>) -> Vec<ListChange> {
        let new_visible = self.compute_visible();
        if was_large != self.is_large() {
            self.visible = new_visible;
            return vec![ListChange::Reset];
        }
        let mut old_pos = vec![None; self.raw.len()];
        for (i, &r) in old_visible.iter().enumerate() {
            old_pos.put(r as usize, Some(i));
        }
        let mapping: Vec<Option<usize>> = new_visible.iter().map(|&r| old_pos.at(r as usize)).collect();
        let steps = diff_from_mapping(old_visible.len(), &mapping, |j, _| {
            changed.contains(&new_visible.at(j))
        });
        self.visible = new_visible;
        steps
    }
}

fn lis_mask(mapping: &[Option<usize>]) -> Vec<bool> {
    let items: Vec<(usize, usize)> = mapping
        .iter()
        .enumerate()
        .filter_map(|(pos, m)| m.map(|v| (pos, v)))
        .collect();
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; items.len()];
    for (k, &(_, value)) in items.iter().enumerate() {
        let at = tails.partition_point(|&t| items.at(t).1 < value);
        prev.put(k, at.checked_sub(1).map(|i| tails.at(i)));
        if at == tails.len() {
            tails.push(k);
        } else {
            tails.put(at, k);
        }
    }
    let mut mask = vec![false; mapping.len()];
    let mut cur = tails.last().copied();
    while let Some(k) = cur {
        mask.put(items.at(k).0, true);
        cur = prev.at(k);
    }
    mask
}

fn removal_runs(kept_old: &[bool]) -> Vec<ListChange> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &kept) in kept_old.iter().enumerate() {
        match (kept, start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                runs.push(ListChange::Remove {
                    index: s,
                    count: i.saturating_sub(s),
                });
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        runs.push(ListChange::Remove {
            index: s,
            count: kept_old.len().saturating_sub(s),
        });
    }
    runs.reverse();
    runs
}

fn inserts_and_updates(
    mapping: &[Option<usize>],
    keep: &[bool],
    changed: impl Fn(usize, usize) -> bool,
) -> Vec<ListChange> {
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    for (j, m) in mapping.iter().enumerate() {
        if keep.at(j) {
            if let Some(s) = run_start.take() {
                out.push(ListChange::Insert {
                    index: s,
                    count: j.saturating_sub(s),
                });
            }
            if m.is_some_and(|i| changed(j, i)) {
                out.push(ListChange::Update { index: j });
            }
        } else if run_start.is_none() {
            run_start = Some(j);
        }
    }
    if let Some(s) = run_start {
        out.push(ListChange::Insert {
            index: s,
            count: mapping.len().saturating_sub(s),
        });
    }
    out
}

fn diff_from_mapping(
    old_len: usize,
    mapping: &[Option<usize>],
    changed: impl Fn(usize, usize) -> bool,
) -> Vec<ListChange> {
    let keep = lis_mask(mapping);
    let mut kept_old = vec![false; old_len];
    for (j, m) in mapping.iter().enumerate() {
        if let (true, Some(i)) = (keep.at(j), m) {
            kept_old.put(*i, true);
        }
    }
    let mut out = removal_runs(&kept_old);
    out.extend(inserts_and_updates(mapping, &keep, changed));
    out
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::entry::{ms_to_system_time, Kind};

    fn file(name: &str, size: u64) -> Entry {
        let mut e = Entry::new(name.as_bytes(), Kind::File);
        e.size = Some(size);
        e
    }

    fn names(s: &ListingState) -> Vec<String> {
        s.visible_entries().map(Entry::display_name).collect()
    }

    fn visible(s: &ListingState) -> Vec<Entry> {
        s.visible_entries().cloned().collect()
    }

    #[test]
    fn a_listing_knows_whether_it_holds_folders() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a.txt", 1)]);
        assert!(!s.has_folders());
        s.apply_batch(vec![Entry::new(b".cache", Kind::Dir)]);
        assert!(s.has_folders(), "a hidden folder counts too");
    }

    fn apply_to_mirror(mirror: &mut Vec<Entry>, changes: &[ListChange], s: &ListingState) {
        for c in changes {
            match *c {
                ListChange::Insert { index, count } => {
                    let items: Vec<Entry> = (index..index + count)
                        .map(|k| s.entry_at(k).cloned().expect("insert beyond the new list"))
                        .collect();
                    assert!(index <= mirror.len(), "insert index out of range: {c:?}");
                    mirror.splice(index..index, items);
                }
                ListChange::Remove { index, count } => {
                    assert!(index + count <= mirror.len(), "remove out of range: {c:?}");
                    mirror.drain(index..index + count);
                }
                ListChange::Update { index } => {
                    mirror[index] = s.entry_at(index).cloned().expect("update beyond the new list");
                }
                ListChange::Reset => *mirror = visible(s),
            }
        }
        assert_eq!(*mirror, visible(s));
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64).to_usize()
        }

        fn chance(&mut self, percent: usize) -> bool {
            self.below(100) < percent
        }
    }

    fn random_entry(rng: &mut Rng) -> Entry {
        const STEMS: [&str; 9] = ["a", "B", "\u{e9}", "file", "File", "10", "9", ".dot", "x.png"];
        let name = format!("{}{}", STEMS[rng.below(STEMS.len())], rng.below(12));
        let kind = if rng.chance(25) { Kind::Dir } else { Kind::File };
        let mut e = Entry::new(name.as_bytes(), kind);
        e.size = Some(rng.below(5) as u64);
        e.modified = Some(ms_to_system_time(rng.below(4).to_i64() * 1000));
        e
    }

    fn random_batch(rng: &mut Rng, max: usize) -> Vec<Entry> {
        (0..rng.below(max + 1)).map(|_| random_entry(rng)).collect()
    }

    fn random_sort(rng: &mut Rng) -> SortOptions {
        let key = [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Type][rng.below(4)];
        SortOptions {
            key,
            descending: rng.chance(50),
            folders_first: rng.chance(50),
        }
    }

    fn random_filter(rng: &mut Rng) -> FilterOptions {
        let mut f = FilterOptions::with_hidden(rng.chance(50));
        f.set_text(["", "a", "e", "1", "file"][rng.below(5)]);
        f
    }

    #[test]
    fn diffs_reproduce_the_new_list_in_random_sequences() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for case in 0..400 {
            let mut s = ListingState::new(random_sort(&mut rng), random_filter(&mut rng));
            let mut mirror: Vec<Entry> = Vec::new();
            for step in 0..12 {
                let changes = match rng.below(5) {
                    0 | 1 => s.apply_batch(random_batch(&mut rng, 25)),
                    2 => s.replace_with_fresh(random_batch(&mut rng, 40)),
                    3 => s.set_sort(random_sort(&mut rng)),
                    _ => s.set_filter(random_filter(&mut rng)),
                };
                let ctx = format!("case {case} step {step}");
                apply_to_mirror(&mut mirror, &changes, &s);
                assert_eq!(mirror.len(), s.len(), "{ctx}");
            }
        }
    }

    #[test]
    fn replace_with_fresh_after_edits_reproduces_the_list() {
        let mut rng = Rng(42);
        for case in 0..200 {
            let initial = random_batch(&mut rng, 40);
            let mut s = ListingState::new(random_sort(&mut rng), FilterOptions::default());
            s.apply_batch(initial.clone());
            let mut mirror = visible(&s);
            let mut fresh: Vec<Entry> = initial.into_iter().filter(|_| rng.chance(80)).collect();
            for e in &mut fresh {
                if rng.chance(20) {
                    e.size = Some(e.size.unwrap_or(0) + 7);
                }
            }
            fresh.extend(random_batch(&mut rng, 8));
            let changes = s.replace_with_fresh(fresh);
            apply_to_mirror(&mut mirror, &changes, &s);
            assert!(!s.is_stale(), "case {case}");
        }
    }

    #[test]
    fn unchanged_rows_keep_their_place() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 1), file("b", 1), file("c", 1), file("d", 1)]);
        let changes = s.replace_with_fresh(vec![file("a", 1), file("c", 9), file("d", 1), file("e", 1)]);
        assert_eq!(
            changes,
            [
                ListChange::Remove { index: 1, count: 1 },
                ListChange::Update { index: 1 },
                ListChange::Insert { index: 3, count: 1 },
            ]
        );
        assert_eq!(names(&s), ["a", "c", "d", "e"]);
    }

    #[test]
    fn identical_refresh_yields_no_changes() {
        let mut s = ListingState::default();
        let list = vec![file("a", 1), file("b", 2), Entry::new(b"dir", Kind::Dir)];
        s.apply_batch(list.clone());
        assert_eq!(s.replace_with_fresh(list), []);
        assert!(s.set_sort(SortOptions::default()).is_empty());
        assert!(s.set_filter(FilterOptions::default()).is_empty());
    }

    #[test]
    fn insert_runs_are_coalesced() {
        let mut s = ListingState::default();
        assert_eq!(
            s.apply_batch(vec![file("c", 1), file("a", 1), file("b", 1)]),
            [ListChange::Insert { index: 0, count: 3 }]
        );
        assert_eq!(
            s.apply_batch(vec![file("d", 1), file("e", 1), file("a", 1)]),
            [ListChange::Insert { index: 3, count: 2 }],
            "a duplicate of an unchanged entry changes nothing"
        );
        assert_eq!(names(&s), ["a", "b", "c", "d", "e"]);
    }

    fn interleaved(first: usize, runs: usize) -> (Vec<Entry>, Vec<Entry>) {
        let name = |i: usize| format!("f{i:04}");
        let shown = (0..first).map(|i| file(&name(2 * i + 1), 1)).collect();
        let fresh = (0..runs).map(|i| file(&name(2 * i), 1)).collect();
        (shown, fresh)
    }

    #[test]
    fn a_batch_scattered_over_more_runs_than_the_cap_resets_the_list() {
        let (shown, fresh) = interleaved(MAX_INSERT_RUNS + 1, MAX_INSERT_RUNS + 1);
        let mut s = ListingState::default();
        let mut mirror = Vec::new();
        apply_to_mirror(&mut mirror, &s.apply_batch(shown), &s);
        let changes = s.apply_batch(fresh);
        assert_eq!(changes, [ListChange::Reset]);
        apply_to_mirror(&mut mirror, &changes, &s);
        assert_eq!(s.len(), 2 * (MAX_INSERT_RUNS + 1));
    }

    #[test]
    fn a_batch_scattered_over_as_many_runs_as_the_cap_inserts_each_run() {
        let (shown, fresh) = interleaved(MAX_INSERT_RUNS, MAX_INSERT_RUNS);
        let mut s = ListingState::default();
        let mut mirror = Vec::new();
        apply_to_mirror(&mut mirror, &s.apply_batch(shown), &s);
        let changes = s.apply_batch(fresh);
        assert_eq!(changes.len(), MAX_INSERT_RUNS);
        assert!(changes
            .iter()
            .all(|c| matches!(c, ListChange::Insert { count: 1, .. })));
        apply_to_mirror(&mut mirror, &changes, &s);
    }

    #[test]
    fn streamed_batches_merge_into_order_with_inserts_only() {
        let mut s = ListingState::new(
            SortOptions {
                key: SortKey::Size,
                descending: true,
                folders_first: true,
            },
            FilterOptions::default(),
        );
        let mut mirror = Vec::new();
        for b in [
            vec![file("m", 5), file("a", 1), Entry::new(b"dir", Kind::Dir)],
            vec![file("z", 9), file("b", 1), file("hidden", 3)],
            vec![file("c", 5), file("y", 0)],
        ] {
            let changes = s.apply_batch(b);
            assert!(
                changes.iter().all(|c| matches!(c, ListChange::Insert { .. })),
                "{changes:?}"
            );
            apply_to_mirror(&mut mirror, &changes, &s);
        }
        assert_eq!(names(&s), ["dir", "z", "c", "m", "hidden", "a", "b", "y"]);
        assert_eq!(
            s.apply_batch(vec![file("d", 5), file("e", 5)]),
            [ListChange::Insert { index: 3, count: 2 }],
            "neighbours in the new order form one run"
        );
    }

    #[test]
    fn refresh_keeps_records_of_unchanged_entries() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("B", 1), file("a", 1), file("c", 1)]);
        let mut mirror = visible(&s);
        let changes = s.replace_with_fresh(vec![file("c", 2), file("a", 1), file("B", 1), file("d", 1)]);
        apply_to_mirror(&mut mirror, &changes, &s);
        assert_eq!(names(&s), ["a", "B", "c", "d"]);
        assert_eq!(
            s.records.iter().map(|r| r.name_key.as_str()).collect::<Vec<_>>(),
            ["c", "a", "b", "d"]
        );
    }

    #[test]
    fn refresh_rebuilds_records_of_changed_entries() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a.png", 1), file("b", 1)]);
        s.replace_with_fresh(vec![Entry::new(b"a.png", Kind::Dir), file("b", 1), file("c", 1)]);
        for (record, entry) in s.records.iter().zip(&s.raw) {
            assert_eq!(*record, SortRecord::for_entry(entry), "{}", entry.display_name());
        }
    }

    #[test]
    fn refresh_listing_a_name_twice_keeps_one_row() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 1), file("b", 1)]);
        s.replace_with_fresh(vec![file("a", 1), file("a", 1), file("b", 1)]);
        assert_eq!(names(&s), ["a", "b"]);
        assert_eq!(s.raw.len(), 2);
    }

    #[test]
    fn refresh_with_same_names_but_new_details_updates_rows() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 1), file("b", 2)]);
        let mut mirror = visible(&s);
        let changes = s.replace_with_fresh(vec![file("b", 6), file("a", 5)]);
        assert!(!changes.is_empty());
        apply_to_mirror(&mut mirror, &changes, &s);
        assert_eq!(visible(&s), [file("a", 5), file("b", 6)]);
    }

    #[test]
    fn batch_replacing_an_entry_updates_that_row() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 1), file("b", 1), file("c", 1)]);
        let changes = s.apply_batch(vec![file("b", 99)]);
        assert_eq!(changes, [ListChange::Update { index: 1 }]);
        assert_eq!(s.entry_at(1).and_then(|e| e.size), Some(99));
        assert_eq!(s.total_len(), 3);
    }

    #[test]
    fn resorting_moves_rows_without_losing_any() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 3), file("b", 2), file("c", 1)]);
        let mut mirror = visible(&s);
        let changes = s.set_sort(SortOptions {
            key: SortKey::Size,
            ..SortOptions::default()
        });
        assert_eq!(names(&s), ["c", "b", "a"]);
        assert!(!changes.is_empty());
        apply_to_mirror(&mut mirror, &changes, &s);
    }

    #[test]
    fn filter_removes_and_restores_rows() {
        let mut s = ListingState::default();
        s.apply_batch(vec![
            file("apple", 1),
            file("banana", 1),
            file("avocado", 1),
            file(".hid", 1),
        ]);
        assert_eq!(names(&s), ["apple", "avocado", "banana"]);
        let mut f = FilterOptions::default();
        f.set_text("AV\u{d3}");
        let changes = s.set_filter(f.clone());
        assert_eq!(names(&s), ["avocado"]);
        assert_eq!(
            changes,
            [
                ListChange::Remove { index: 2, count: 1 },
                ListChange::Remove { index: 0, count: 1 }
            ]
        );
        f.set_text("");
        f.show_hidden = true;
        let changes = s.set_filter(f);
        assert_eq!(names(&s), [".hid", "apple", "avocado", "banana"]);
        assert_eq!(
            changes,
            [
                ListChange::Insert { index: 0, count: 2 },
                ListChange::Insert { index: 3, count: 1 }
            ]
        );
        assert_eq!(s.total_len(), 4);
    }

    #[test]
    fn a_listing_with_only_hidden_entries_shows_nothing() {
        let mut s = ListingState::default();
        assert!(s.is_empty());
        s.apply_batch(vec![file(".h", 1)]);
        assert!(s.is_empty());
        assert_eq!(s.total_len(), 1);
    }

    #[test]
    fn lookup_helpers() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("b", 1), file("a", 1), file(".h", 1)]);
        assert_eq!(s.len(), 2);
        assert!(!s.is_empty());
        assert_eq!(s.index_of(b"a"), Some(0));
        assert_eq!(s.index_of(b"b"), Some(1));
        assert_eq!(s.index_of(b".h"), None, "hidden by the filter");
        assert_eq!(s.index_of(b"nope"), None);
        assert_eq!(s.entry_at(1).map(|e| e.name.as_slice()), Some(&b"b"[..]));
        assert!(s.entry_at(2).is_none());
        assert_eq!(s.permutation(), [1, 0]);
        assert!(s.entry_named(b".h").is_some());
        assert!(s.entry_named(b"zz").is_none());
        assert_eq!(s.sort().key, SortKey::Name);
        assert!(!s.filter().show_hidden);
    }

    #[test]
    fn loading_and_stale_flags() {
        let mut s = ListingState::default();
        assert!(s.is_loading());
        s.show_cached(vec![file("a", 1)]);
        assert!(s.is_stale());
        assert!(s.is_loading());
        s.replace_with_fresh(vec![file("a", 1)]);
        assert!(!s.is_stale());
        assert!(!s.is_loading());

        let mut s = ListingState::default();
        s.set_stale(true);
        s.apply_batch(vec![file("a", 1)]);
        assert!(s.is_stale(), "batches do not clear staleness");
        s.finish();
        assert!(!s.is_stale());
        assert!(!s.is_loading());
    }

    #[test]
    fn from_prefs_applies_sort_and_hidden() {
        let prefs = ViewPrefs {
            sort: SortKey::Size,
            descending: true,
            show_hidden: true,
            folders_first: false,
            ..ViewPrefs::default()
        };
        let mut s = ListingState::from_prefs(&prefs);
        s.apply_batch(vec![file(".h", 5), file("a", 1)]);
        assert_eq!(names(&s), [".h", "a"]);
        assert_eq!(s.sort().key, SortKey::Size);
    }

    #[test]
    fn selection_by_name_survives_refresh_and_resort() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 1), file("b", 2), file("c", 3)]);
        assert_eq!(s.select(b"b"), [ListChange::Update { index: 1 }]);
        assert!(s.select(b"b").is_empty(), "already selected");
        assert!(s.select(b"missing").is_empty());
        s.toggle(b"c");
        assert_eq!(s.selection_len(), 2);
        assert_eq!(s.selected_names(), [b"b".to_vec(), b"c".to_vec()]);

        s.set_sort(SortOptions {
            descending: true,
            ..SortOptions::default()
        });
        assert_eq!(s.selected_names(), [b"c".to_vec(), b"b".to_vec()]);
        assert!(s.is_selected(b"b"));

        s.replace_with_fresh(vec![file("a", 1), file("b", 20), file("d", 1)]);
        assert!(s.is_selected(b"b"));
        assert!(!s.is_selected(b"c"), "vanished entries leave the selection");
        assert_eq!(s.selected_names(), [b"b".to_vec()]);

        assert_eq!(
            s.toggle(b"b"),
            [ListChange::Update {
                index: s.index_of(b"b").unwrap()
            }]
        );
        assert_eq!(s.selection_len(), 0);
        assert!(s.toggle(b"zzz").is_empty());
    }

    #[test]
    fn selected_folders_count_only_folders() {
        let mut s = ListingState::default();
        s.apply_batch(vec![
            file("a", 1),
            Entry::new(b"docs", Kind::Dir),
            Entry::new(b"pics", Kind::Dir),
        ]);
        s.select(b"a");
        assert_eq!(s.selected_folders(), 0);
        s.select(b"docs");
        assert_eq!(s.selected_folders(), 1);
        s.select(b"pics");
        assert_eq!(s.selected_folders(), 2);
        s.toggle(b"docs");
        assert_eq!(s.selected_folders(), 1);
        s.replace_with_fresh(vec![file("a", 1)]);
        assert_eq!(s.selected_folders(), 0, "a vanished folder leaves the count");
    }

    #[test]
    fn select_all_and_clear() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("a", 1), file("b", 1), file(".h", 1)]);
        s.select(b"a");
        let changes = s.select_all();
        assert_eq!(
            changes,
            [ListChange::Update { index: 1 }],
            "a was already selected"
        );
        assert_eq!(s.selection_len(), 2);
        assert!(!s.is_selected(b".h"), "hidden rows are not selected");
        let changes = s.clear_selection();
        assert_eq!(
            changes,
            [ListChange::Update { index: 0 }, ListChange::Update { index: 1 }]
        );
        assert_eq!(s.selection_len(), 0);
        assert!(s.clear_selection().is_empty());
    }

    #[test]
    fn selected_entries_hidden_by_filter_stay_selected() {
        let mut s = ListingState::default();
        s.apply_batch(vec![file("apple", 1), file("pear", 1), file("plum", 1)]);
        s.select(b"plum");
        s.select(b"apple");
        let mut f = FilterOptions::default();
        f.set_text("pear");
        s.set_filter(f);
        s.select(b"pear");
        assert_eq!(
            s.selected_names(),
            [b"pear".to_vec(), b"apple".to_vec(), b"plum".to_vec()],
            "visible first, then hidden in byte order"
        );
        assert!(s.select(b"plum").is_empty());
        assert!(
            s.toggle(b"apple").is_empty(),
            "deselecting a hidden row changes no row"
        );
        assert!(!s.is_selected(b"apple"));
    }

    fn many(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| file(&format!("f{i:06}"), (i % 97) as u64))
            .collect()
    }

    #[test]
    fn large_folders_fall_back_to_name_order() {
        let mut s = ListingState::from_prefs(&ViewPrefs {
            sort: SortKey::Size,
            descending: true,
            ..ViewPrefs::default()
        });
        let mut mirror = Vec::new();
        let changes = s.apply_batch(many(LARGE_FOLDER_THRESHOLD));
        apply_to_mirror(&mut mirror, &changes, &s);
        assert!(!s.is_large());
        assert!(s.sections_enabled());
        assert!(s.thumbnails_enabled());
        assert_eq!(s.effective_sort().key, SortKey::Size);
        assert_eq!(s.entry_at(0).and_then(|e| e.size), Some(96));

        let changes = s.apply_batch(vec![file("zzz-extra", 1000)]);
        assert_eq!(changes, [ListChange::Reset]);
        apply_to_mirror(&mut mirror, &changes, &s);
        assert!(s.is_large());
        assert!(!s.sections_enabled());
        assert!(!s.thumbnails_enabled());
        let eff = s.effective_sort();
        assert_eq!((eff.key, eff.descending), (SortKey::Name, false));
        assert_eq!(s.entry_at(0).map(Entry::display_name).as_deref(), Some("f000000"));
        assert_eq!(s.sort().key, SortKey::Size, "the chosen order is kept for later");

        assert!(s.set_sort(SortOptions::default()).is_empty());

        let changes = s.replace_with_fresh(many(10));
        assert_eq!(changes, [ListChange::Reset]);
        apply_to_mirror(&mut mirror, &changes, &s);
        assert!(!s.is_large());
    }

    #[test]
    fn lis_keeps_the_longest_run() {
        let m = [Some(0), Some(3), Some(1), Some(2), None, Some(4)];
        let mask = lis_mask(&m);
        assert_eq!(mask, [true, false, true, true, false, true]);
        assert_eq!(lis_mask(&[]), Vec::<bool>::new());
        assert_eq!(lis_mask(&[None, None]), [false, false]);
    }
}
