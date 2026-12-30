// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::compress::ArchiveKind;
use crate::entry::Kind;
use crate::error::{Error, ErrorKind, Result};
use crate::num::Num as _;
use crate::ops::conflict::ConflictType;
use crate::ops::{Conflict, ConflictChoice, OperationKind, Plan, PlanItem};
use crate::password::Password;
use crate::thumbs_stamp::Stamp;
use crate::uri::Uri;
use serde::{Deserialize, Serialize};

pub type TransferId = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WaitReason {
    Bridge,
    Network,
    Question,
    Volume,
    Copying,
}

impl WaitReason {
    pub const ALL: [Self; 5] = [
        Self::Bridge,
        Self::Network,
        Self::Question,
        Self::Volume,
        Self::Copying,
    ];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Bridge => "bridge",
            Self::Network => "network",
            Self::Question => "question",
            Self::Volume => "volume",
            Self::Copying => "copying",
        }
    }

    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.name() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferState {
    Queued,
    Running,
    Paused,
    Waiting(WaitReason),
    Failed,
    Completed,
    Canceled,
}

impl TransferState {
    pub const ALL: [Self; 11] = [
        Self::Queued,
        Self::Running,
        Self::Paused,
        Self::Waiting(WaitReason::Bridge),
        Self::Waiting(WaitReason::Network),
        Self::Waiting(WaitReason::Question),
        Self::Waiting(WaitReason::Volume),
        Self::Waiting(WaitReason::Copying),
        Self::Failed,
        Self::Completed,
        Self::Canceled,
    ];

    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Failed | Self::Completed | Self::Canceled)
    }

    #[must_use]
    pub fn is_waiting(self) -> bool {
        matches!(self, Self::Waiting(_))
    }

    #[must_use]
    pub fn is_runnable(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    #[must_use]
    pub fn can_transition(self, to: Self) -> bool {
        use TransferState::{Canceled, Completed, Failed, Paused, Queued, Running, Waiting};
        match (self, to) {
            (Waiting(from), Waiting(next)) => from != next,
            (Queued, Running | Paused | Waiting(_) | Canceled)
            | (Running, Paused | Waiting(_) | Failed | Completed | Canceled)
            | (Paused, Queued | Running | Canceled)
            | (Waiting(_), Queued | Running | Paused | Failed | Canceled)
            | (Failed, Queued) => true,
            _ => false,
        }
    }

    #[must_use]
    pub fn to_db(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Queued => ("queued", None),
            Self::Running => ("running", None),
            Self::Paused => ("paused", None),
            Self::Waiting(r) => ("waiting", Some(r.name())),
            Self::Failed => ("failed", None),
            Self::Completed => ("completed", None),
            Self::Canceled => ("canceled", None),
        }
    }

    pub fn from_db(state: &str, reason: Option<&str>) -> Result<Self> {
        Ok(match state {
            "queued" | "scanning" => Self::Queued,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "waiting" => Self::Waiting(
                reason
                    .and_then(WaitReason::from_name)
                    .unwrap_or(WaitReason::Question),
            ),
            "failed" => Self::Failed,
            "completed" => Self::Completed,
            "canceled" => Self::Canceled,
            other => {
                return Err(Error::new(
                    ErrorKind::Internal,
                    format!("unknown transfer state {other}"),
                ))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemState {
    Pending,
    Running,
    Done,
    Skipped,
    Failed,
    NeedsAnswer,
}

impl ItemState {
    #[must_use]
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Done | Self::Skipped | Self::Failed)
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::NeedsAnswer => "needs-answer",
        }
    }

    #[must_use]
    pub fn from_name(s: &str) -> Self {
        [
            Self::Pending,
            Self::Running,
            Self::Done,
            Self::Skipped,
            Self::Failed,
            Self::NeedsAnswer,
        ]
        .into_iter()
        .find(|i| i.name() == s)
        .unwrap_or(Self::Pending)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Packing {
    #[serde(with = "crate::ops::uris_serde")]
    pub sources: Vec<Uri>,
    pub kind: ArchiveKind,
    pub locked: bool,
    #[serde(skip)]
    pub password: Option<Password>,
}

impl Packing {
    #[must_use]
    pub fn new(sources: Vec<Uri>, kind: ArchiveKind, password: Option<Password>) -> Self {
        Self {
            sources,
            kind,
            locked: password.is_some(),
            password,
        }
    }

    #[must_use]
    pub fn lost_its_password(&self) -> bool {
        self.locked && self.password.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct TransferOptions {
    pub verify_checksums: bool,
    pub preserve_mtime: bool,
    pub preserve_mode: bool,
    pub resolve_all: Option<ConflictChoice>,
    pub merge_folders: bool,
    pub trash: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packing: Option<Box<Packing>>,
    #[serde(with = "crate::ops::uris_serde", skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<Uri>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<Box<ArchiveSource>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveSource {
    pub location: String,
    #[serde(with = "crate::ops::uri_serde")]
    pub file: Uri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<Stamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<Box<Self>>,
}

impl ArchiveSource {
    pub fn files(&self) -> impl Iterator<Item = &Uri> + Clone {
        std::iter::successors(Some(self), |source| source.inside.as_deref()).map(|source| &source.file)
    }
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            verify_checksums: false,
            preserve_mtime: true,
            preserve_mode: false,
            resolve_all: None,
            merge_folders: false,
            trash: false,
            restore: None,
            packing: None,
            archive: None,
            archives: Vec::new(),
        }
    }
}

impl TransferOptions {
    #[must_use]
    pub fn answer_for(&self, conflict: &Conflict) -> Option<ConflictChoice> {
        if self.merge_folders && ConflictType::of(conflict) == ConflictType::FolderOnFolder {
            Some(ConflictChoice::Merge)
        } else {
            self.resolve_all
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    Size,
    Checksum,
}

impl Check {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Checksum => "checksum",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemExtra {
    pub mtime_ms: Option<i64>,
    pub mode: Option<u32>,
    pub link_target: Option<Vec<u8>>,
    pub conflict: Option<Conflict>,
    pub proposed_name: Option<Vec<u8>>,
    pub resolution: Option<ConflictChoice>,
    #[serde(default)]
    pub keep_source: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferItem {
    pub seq: u32,
    pub plan: PlanItem,
    pub state: ItemState,
    pub committed: u64,
    pub temp_name: Option<Vec<u8>>,
    pub attempts: u32,
    pub error: Option<String>,
    pub placed: bool,
    pub unreadable: Option<Uri>,
    pub check: Option<Check>,
}

impl TransferItem {
    fn planned(at: usize, plan: PlanItem) -> Self {
        Self {
            seq: u32::try_from(at).unwrap_or(u32::MAX),
            state: if plan.failure.is_some() {
                ItemState::Failed
            } else {
                ItemState::Pending
            },
            error: plan.failure.clone(),
            plan,
            committed: 0,
            temp_name: None,
            attempts: 0,
            placed: false,
            unreadable: None,
            check: None,
        }
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.plan.size.unwrap_or(0)
    }

    pub fn extra(&self) -> ItemExtra {
        ItemExtra {
            mtime_ms: self.plan.mtime_ms,
            mode: self.plan.mode,
            link_target: self.plan.link_target.clone(),
            conflict: self.plan.conflict.clone(),
            proposed_name: self.plan.proposed_name.clone(),
            resolution: self.plan.resolution,
            keep_source: self.plan.keep_source,
            failure: self.plan.failure.clone(),
            placed: self.placed,
            unreadable: self.unreadable.as_ref().map(Uri::to_string),
            check: self.check,
        }
    }
}

#[must_use]
pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Unknown => "unknown",
        Kind::File => "file",
        Kind::Dir => "dir",
        Kind::Symlink => "symlink",
        Kind::Special => "special",
    }
}

#[must_use]
pub fn kind_from_name(s: &str) -> Kind {
    [Kind::File, Kind::Dir, Kind::Symlink, Kind::Special]
        .into_iter()
        .find(|k| kind_name(*k) == s)
        .unwrap_or(Kind::Unknown)
}

#[must_use]
pub fn operation_name(k: OperationKind) -> &'static str {
    match k {
        OperationKind::Copy => "copy",
        OperationKind::Move => "move",
        OperationKind::Delete => "delete",
        OperationKind::Compress => "compress",
        OperationKind::Extract => "extract",
    }
}

#[must_use]
pub fn operation_from_name(s: &str) -> OperationKind {
    [
        OperationKind::Move,
        OperationKind::Delete,
        OperationKind::Compress,
        OperationKind::Extract,
    ]
    .into_iter()
    .find(|k| operation_name(*k) == s)
    .unwrap_or(OperationKind::Copy)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSummary {
    pub id: TransferId,
    pub kind: OperationKind,
    pub title: String,
    pub state: TransferState,
    pub dest: Uri,
    pub position: i64,
    pub created_ms: i64,
    pub finished_ms: Option<i64>,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub items_total: u64,
    pub items_done: u64,
    pub items_failed: u64,
    pub items_skipped: u64,
    pub error: Option<String>,
    pub options: TransferOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub id: TransferId,
    pub kind: OperationKind,
    pub title: String,
    pub state: TransferState,
    pub dest: Uri,
    pub position: i64,
    pub created_ms: i64,
    pub finished_ms: Option<i64>,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub items_total: u64,
    pub items_done: u64,
    pub items_failed: u64,
    pub items_skipped: u64,
    pub error: Option<String>,
    pub options: TransferOptions,
    pub items: Vec<TransferItem>,
}

impl Transfer {
    #[must_use]
    pub fn from_plan(id: TransferId, plan: Plan, title: &str, options: TransferOptions, now_ms: i64) -> Self {
        let mut plan_items = plan.items;
        if plan.kind == OperationKind::Delete {
            plan_items.sort_by_key(|i| {
                let depth = i.src.path.depth();
                if options.trash {
                    depth.to_i64()
                } else {
                    depth.to_i64().saturating_neg()
                }
            });
        }
        let items = plan_items
            .into_iter()
            .enumerate()
            .map(|(n, p)| TransferItem::planned(n, p))
            .collect();
        let mut t = Self {
            id,
            kind: plan.kind,
            title: if title.is_empty() {
                default_title(plan.kind, plan.totals.files.saturating_add(plan.totals.dirs))
            } else {
                title.to_owned()
            },
            state: TransferState::Queued,
            dest: plan.destination,
            position: 0,
            created_ms: now_ms,
            finished_ms: None,
            bytes_total: 0,
            bytes_done: 0,
            items_total: 0,
            items_done: 0,
            items_failed: 0,
            items_skipped: 0,
            error: None,
            options,
            items,
        };
        t.recount();
        t
    }

    pub fn append(&mut self, plan: Vec<PlanItem>) -> &[TransferItem] {
        let first = self.items.len();
        let more = plan.into_iter().zip(first..);
        self.items.extend(more.map(|(p, n)| TransferItem::planned(n, p)));
        self.recount();
        self.items.get(first..).unwrap_or_default()
    }

    pub fn transition(&mut self, to: TransferState) -> Result<()> {
        if !self.state.can_transition(to) {
            return Err(Error::new(
                ErrorKind::InvalidArgument,
                format!("transfer cannot go from {:?} to {:?}", self.state, to),
            ));
        }
        self.state = to;
        Ok(())
    }

    pub fn recount(&mut self) {
        self.items_total = self.items.len() as u64;
        self.items_done = self
            .items
            .iter()
            .filter(|i| matches!(i.state, ItemState::Done | ItemState::Skipped))
            .count() as u64;
        self.items_failed = self.items.iter().filter(|i| i.state == ItemState::Failed).count() as u64;
        self.items_skipped = self
            .items
            .iter()
            .filter(|i| i.state == ItemState::Skipped)
            .count() as u64;
        self.bytes_total = self
            .items
            .iter()
            .filter(|i| i.state != ItemState::Skipped)
            .map(TransferItem::size)
            .sum();
        self.bytes_done = self
            .items
            .iter()
            .filter(|i| i.state == ItemState::Done)
            .map(TransferItem::size)
            .sum();
    }

    pub fn set_item_state(&mut self, seq: u32, to: ItemState) {
        let Some(item) = self.items.get_mut(seq as usize) else {
            return;
        };
        let (from, size) = (item.state, item.size());
        item.state = to;
        let done = |s: ItemState| matches!(s, ItemState::Done | ItemState::Skipped);
        self.items_done = self
            .items_done
            .saturating_add(u64::from(done(to)))
            .saturating_sub(u64::from(done(from)));
        self.items_failed = self
            .items_failed
            .saturating_add(u64::from(to == ItemState::Failed))
            .saturating_sub(u64::from(from == ItemState::Failed));
        self.items_skipped = self
            .items_skipped
            .saturating_add(u64::from(to == ItemState::Skipped))
            .saturating_sub(u64::from(from == ItemState::Skipped));
        if to == ItemState::Skipped {
            self.bytes_total = self.bytes_total.saturating_sub(size);
        } else if from == ItemState::Skipped {
            self.bytes_total = self.bytes_total.saturating_add(size);
        }
        if to == ItemState::Done {
            self.bytes_done = self.bytes_done.saturating_add(size);
        } else if from == ItemState::Done {
            self.bytes_done = self.bytes_done.saturating_sub(size);
        }
    }

    #[must_use]
    pub fn summary(&self) -> TransferSummary {
        TransferSummary {
            id: self.id,
            kind: self.kind,
            title: self.title.clone(),
            state: self.state,
            dest: self.dest.clone(),
            position: self.position,
            created_ms: self.created_ms,
            finished_ms: self.finished_ms,
            bytes_total: self.bytes_total,
            bytes_done: self.bytes_done,
            items_total: self.items_total,
            items_done: self.items_done,
            items_failed: self.items_failed,
            items_skipped: self.items_skipped,
            error: self.error.clone(),
            options: self.options.clone(),
        }
    }

    #[must_use]
    pub fn dest_location(&self) -> &str {
        &self.dest.location
    }

    pub fn questions(&self) -> impl Iterator<Item = &TransferItem> {
        self.items.iter().filter(|i| i.state == ItemState::NeedsAnswer)
    }

    #[must_use]
    pub fn kind_of(&self, seq: u32) -> Kind {
        self.items
            .get(seq as usize)
            .map_or(Kind::File, |item| item.plan.kind)
    }

    #[must_use]
    pub fn subtree_end(&self, at: usize) -> usize {
        let root = self.items.get(at);
        let below = self
            .items
            .get(at.saturating_add(1)..)
            .unwrap_or_default()
            .iter()
            .take_while(|it| root.is_some_and(|root| Self::is_below(it, root)))
            .count();
        at.saturating_add(1).saturating_add(below)
    }

    #[must_use]
    pub fn folders_with_every_file_skipped(&self) -> Vec<u32> {
        let mut open: Vec<(usize, bool)> = Vec::new();
        let mut found = Vec::new();
        let close = |open: &mut Vec<(usize, bool)>, found: &mut Vec<u32>, at: usize, all_skipped: bool| {
            let Some(dir) = self.items.get(at) else {
                return;
            };
            let has_content = self
                .items
                .get(at.saturating_add(1))
                .is_some_and(|next| Self::is_below(next, dir));
            let emptied = has_content && all_skipped && dir.state == ItemState::Done;
            if emptied {
                found.push(dir.seq);
            }
            if let Some(parent) = open.last_mut() {
                parent.1 &= emptied || dir.state == ItemState::Skipped;
            }
        };
        for (index, item) in self.items.iter().enumerate() {
            while let Some(&(at, all_skipped)) = open.last() {
                if self.items.get(at).is_some_and(|dir| Self::is_below(item, dir)) {
                    break;
                }
                open.pop();
                close(&mut open, &mut found, at, all_skipped);
            }
            if item.plan.kind == Kind::Dir {
                open.push((index, true));
            } else if let Some(parent) = open.last_mut() {
                parent.1 &= item.state == ItemState::Skipped;
            }
        }
        while let Some((at, all_skipped)) = open.pop() {
            close(&mut open, &mut found, at, all_skipped);
        }
        found
    }

    fn is_below(item: &TransferItem, dir: &TransferItem) -> bool {
        item.plan.dst.path != dir.plan.dst.path && item.plan.dst.is_inside(&dir.plan.dst)
    }

    #[must_use]
    pub fn landed(&self) -> Vec<Uri> {
        let mut out: Vec<Uri> = self
            .items
            .iter()
            .filter(|i| i.state == ItemState::Done && i.plan.dst.parent().as_ref() == Some(&self.dest))
            .map(|i| i.plan.dst.clone())
            .collect();
        if self.kind == OperationKind::Extract {
            out.push(self.dest.clone());
        }
        out
    }
}

fn default_title(kind: OperationKind, count: u64) -> String {
    let verb = match kind {
        OperationKind::Copy => "Copy",
        OperationKind::Move => "Move",
        OperationKind::Delete => "Delete",
        OperationKind::Compress => "Compress",
        OperationKind::Extract => "Extract",
    };
    if count == 1 {
        format!("{verb} 1 item")
    } else {
        format!("{verb} {count} items")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::testutil::{plan, plan_item};

    fn allowed(from: TransferState, to: TransferState) -> bool {
        use TransferState::*;
        let waiting = |s: TransferState| matches!(s, Waiting(_));
        match from {
            Queued => matches!(to, Running | Paused | Canceled) || waiting(to),
            Running => matches!(to, Paused | Failed | Completed | Canceled) || waiting(to),
            Paused => matches!(to, Queued | Running | Canceled),
            Waiting(r) => {
                matches!(to, Queued | Running | Paused | Failed | Canceled)
                    || matches!(to, Waiting(n) if n != r)
            }
            Failed => to == Queued,
            Completed | Canceled => false,
        }
    }

    #[test]
    fn landed_lists_done_items_straight_in_the_destination() {
        let made = |kind: OperationKind| {
            let items = vec![
                plan_item("/a", "/new.txt", Kind::File, 1),
                plan_item("/b", "/Sub", Kind::Dir, 0),
                plan_item("/b/c", "/Sub/inner.txt", Kind::File, 1),
                plan_item("/d", "/skipped.txt", Kind::File, 1),
                plan_item("/e", "/failed.txt", Kind::File, 1),
                plan_item("/f", "/pending.txt", Kind::File, 1),
            ];
            let mut t = Transfer::from_plan(1, plan(kind, items), "t", TransferOptions::default(), 0);
            for (seq, state) in [(0, ItemState::Done), (1, ItemState::Done), (2, ItemState::Done)] {
                t.set_item_state(seq, state);
            }
            t.set_item_state(3, ItemState::Skipped);
            t.set_item_state(4, ItemState::Failed);
            t.landed().iter().map(Uri::to_string).collect::<Vec<_>>()
        };
        assert_eq!(
            made(OperationKind::Copy),
            ["lautta://b/new.txt", "lautta://b/Sub"]
        );
        assert_eq!(
            made(OperationKind::Move),
            ["lautta://b/new.txt", "lautta://b/Sub"]
        );
        assert_eq!(
            made(OperationKind::Extract),
            ["lautta://b/new.txt", "lautta://b/Sub", "lautta://b/"]
        );
    }

    #[test]
    fn transition_table_is_exhaustive() {
        for from in TransferState::ALL {
            for to in TransferState::ALL {
                assert_eq!(from.can_transition(to), allowed(from, to), "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn transition_mutates_only_when_allowed() {
        let mut t = Transfer::from_plan(
            1,
            plan(OperationKind::Copy, vec![]),
            "t",
            TransferOptions::default(),
            0,
        );
        t.transition(TransferState::Running).unwrap();
        let err = t.transition(TransferState::Queued).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidArgument);
        assert_eq!(t.state, TransferState::Running);
        t.transition(TransferState::Completed).unwrap();
        assert!(t.transition(TransferState::Running).is_err());
    }

    #[test]
    fn finished_runnable_waiting_flags() {
        assert!(TransferState::Failed.is_finished());
        assert!(TransferState::Completed.is_finished());
        assert!(TransferState::Canceled.is_finished());
        assert!(!TransferState::Paused.is_finished());
        assert!(TransferState::Waiting(WaitReason::Volume).is_waiting());
        assert!(!TransferState::Paused.is_waiting() && !TransferState::Queued.is_waiting());
        assert!(TransferState::ALL.iter().filter(|s| s.is_waiting()).count() == WaitReason::ALL.len());
        assert!(TransferState::Queued.is_runnable());
        assert!(TransferState::Running.is_runnable());
        assert!(!TransferState::Paused.is_runnable());
        assert!(!TransferState::Waiting(WaitReason::Bridge).is_runnable());
    }

    #[test]
    fn db_encoding_round_trips() {
        for s in TransferState::ALL {
            let (name, reason) = s.to_db();
            assert_eq!(TransferState::from_db(name, reason).unwrap(), s);
        }
        TransferState::from_db("bogus", None).unwrap_err();
        assert_eq!(
            TransferState::from_db("scanning", None).unwrap(),
            TransferState::Queued,
            "a stored scanning row waits in the queue"
        );
        for i in [
            ItemState::Pending,
            ItemState::Running,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Failed,
            ItemState::NeedsAnswer,
        ] {
            assert_eq!(ItemState::from_name(i.name()), i);
        }
        for k in [
            OperationKind::Copy,
            OperationKind::Move,
            OperationKind::Delete,
            OperationKind::Compress,
            OperationKind::Extract,
        ] {
            assert_eq!(operation_from_name(operation_name(k)), k);
        }
        for k in [Kind::File, Kind::Dir, Kind::Symlink, Kind::Special, Kind::Unknown] {
            assert_eq!(kind_from_name(kind_name(k)), k);
        }
    }

    #[test]
    fn from_plan_counts_and_titles() {
        let items = vec![
            plan_item("x", "x", Kind::File, 10),
            plan_item("d", "d", Kind::Dir, 0),
            plan_item("d/y", "d/y", Kind::File, 5),
        ];
        let mut t = Transfer::from_plan(
            7,
            plan(OperationKind::Copy, items),
            "",
            TransferOptions::default(),
            42,
        );
        assert_eq!((t.items_total, t.bytes_total), (3, 15));
        assert_eq!(t.title, "Copy 0 items");
        assert_eq!(t.created_ms, 42);
        assert_eq!(t.dest_location(), "b");
        t.items[0].state = ItemState::Done;
        t.items[2].state = ItemState::Skipped;
        t.items[1].state = ItemState::Failed;
        t.recount();
        assert_eq!(
            (
                t.items_done,
                t.items_failed,
                t.items_skipped,
                t.bytes_total,
                t.bytes_done
            ),
            (2, 1, 1, 10, 10)
        );
        let s = t.summary();
        assert_eq!((s.id, s.items_done, s.items_skipped, s.bytes_done), (7, 2, 1, 10));
        assert_eq!(default_title(OperationKind::Delete, 1), "Delete 1 item");
    }

    #[test]
    fn only_folders_whose_every_file_was_skipped_are_found() {
        let items = vec![
            plan_item("d", "d", Kind::Dir, 0),
            plan_item("d/a", "d/a", Kind::File, 1),
            plan_item("d/sub", "d/sub", Kind::Dir, 0),
            plan_item("d/sub/b", "d/sub/b", Kind::File, 1),
            plan_item("e", "e", Kind::Dir, 0),
            plan_item("e/c", "e/c", Kind::File, 1),
            plan_item("e/x", "e/x", Kind::File, 1),
            plan_item("empty", "empty", Kind::Dir, 0),
            plan_item("g", "g", Kind::File, 1),
            plan_item("h", "h", Kind::Dir, 0),
            plan_item("h/y", "h/y", Kind::File, 1),
            plan_item("k", "k", Kind::Dir, 0),
            plan_item("k/empty", "k/empty", Kind::Dir, 0),
            plan_item("m", "m", Kind::Dir, 0),
            plan_item("m/new", "m/new", Kind::Dir, 0),
            plan_item("m/z", "m/z", Kind::File, 1),
            plan_item("links/photos", "p", Kind::Dir, 0),
            plan_item("Pictures/me", "p/me", Kind::File, 1),
            plan_item("other/p", "p", Kind::Dir, 0),
            plan_item("other/p/q", "p/q", Kind::File, 1),
        ];
        let mut t = Transfer::from_plan(
            1,
            plan(OperationKind::Move, items),
            "t",
            TransferOptions::default(),
            0,
        );
        let states = [
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Failed,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Skipped,
            ItemState::Done,
            ItemState::Done,
        ];
        for (seq, s) in states.into_iter().enumerate() {
            t.set_item_state(u32::try_from(seq).unwrap(), s);
        }
        assert_eq!(t.folders_with_every_file_skipped(), vec![2, 0, 11, 16]);
    }

    #[test]
    fn default_title_counts_files_and_folders() {
        let mut p = plan(OperationKind::Move, Vec::new());
        p.totals.files = 4;
        p.totals.dirs = 3;
        let t = Transfer::from_plan(1, p, "", TransferOptions::default(), 0);
        assert_eq!(t.title, "Move 7 items");
    }

    #[test]
    fn incremental_counters_match_a_recount() {
        let items = vec![
            plan_item("a", "a", Kind::File, 10),
            plan_item("b", "b", Kind::File, 20),
            plan_item("c", "c", Kind::File, 30),
        ];
        let mut t = Transfer::from_plan(
            1,
            plan(OperationKind::Copy, items),
            "t",
            TransferOptions::default(),
            0,
        );
        let steps = [
            (0, ItemState::Running),
            (0, ItemState::Done),
            (1, ItemState::Skipped),
            (2, ItemState::Failed),
            (2, ItemState::Pending),
            (2, ItemState::Done),
            (0, ItemState::Pending),
            (1, ItemState::Pending),
            (1, ItemState::Failed),
        ];
        let expected = [
            (0, 0, 0, 60, 0),
            (1, 0, 0, 60, 10),
            (2, 0, 1, 40, 10),
            (2, 1, 1, 40, 10),
            (2, 0, 1, 40, 10),
            (3, 0, 1, 40, 40),
            (2, 0, 1, 40, 30),
            (1, 0, 0, 60, 30),
            (1, 1, 0, 60, 30),
        ];
        for ((seq, to), want) in steps.into_iter().zip(expected) {
            t.set_item_state(seq, to);
            assert_eq!(t.items[seq as usize].state, to);
            let got = (
                t.items_done,
                t.items_failed,
                t.items_skipped,
                t.bytes_total,
                t.bytes_done,
            );
            assert_eq!(got, want, "after {seq} -> {to:?}");
            let mut fresh = t.clone();
            fresh.recount();
            assert_eq!(t, fresh, "after {seq} -> {to:?}");
        }
        t.set_item_state(99, ItemState::Done);
    }

    #[test]
    fn deletes_are_ordered_by_depth() {
        let items = vec![
            plan_item("d", "d", Kind::Dir, 0),
            plan_item("d/e/f", "d/e/f", Kind::File, 1),
            plan_item("d/e", "d/e", Kind::Dir, 0),
        ];
        let names =
            |t: &Transfer| -> Vec<String> { t.items.iter().map(|i| i.plan.src.path.display()).collect() };
        let t = Transfer::from_plan(
            1,
            plan(OperationKind::Delete, items.clone()),
            "t",
            TransferOptions::default(),
            0,
        );
        assert_eq!(names(&t), vec!["d/e/f", "d/e", "d"]);
        let trash = TransferOptions {
            trash: true,
            ..TransferOptions::default()
        };
        let t = Transfer::from_plan(1, plan(OperationKind::Delete, items), "t", trash, 0);
        assert_eq!(names(&t), vec!["d", "d/e", "d/e/f"]);
    }

    #[test]
    fn options_defaults_survive_partial_json() {
        let o: TransferOptions = serde_json::from_str("{\"verify_checksums\":true}").unwrap();
        assert!(o.verify_checksums);
        assert!(o.preserve_mtime);
        let o: TransferOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(o, TransferOptions::default());
    }
}
