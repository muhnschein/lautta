// SPDX-License-Identifier: LGPL-2.1-or-later

pub mod clock;
pub mod conflict;
pub mod engine;
pub mod exec;
pub mod model;
mod pack;
pub mod progress;
pub mod scheduler;
pub mod store;
pub mod throttle;

use crate::app_archives::ArchiveHold;
use crate::error::{Error, ErrorKind, Result};
use crate::provider::ProgressSink;
use crate::uri::Uri;
use async_trait::async_trait;

pub use clock::{Clock, ManualClock, SystemClock};
pub use engine::{Engine, EngineConfig, EngineDeps, ItemChanges, Reading};
pub use model::{
    ArchiveSource, Check, ItemState, Packing, Transfer, TransferId, TransferItem, TransferOptions,
    TransferState, TransferSummary, WaitReason,
};
pub use scheduler::Scheduler;
pub use store::Store;

#[async_trait]
pub trait Trasher: Send + Sync {
    async fn trash(&self, uri: &Uri, how: &TrashWatch<'_>) -> Result<bool>;

    async fn restore(&self, _id: i64, _how: &TrashWatch<'_>) -> Result<()> {
        Err(Error::kind(ErrorKind::Unsupported))
    }
}

pub struct TrashWatch<'a> {
    pub progress: ProgressSink,
    pub commit: &'a (dyn Fn(bool) -> bool + Send + Sync),
    pub waiting: &'a (dyn Fn(bool) + Send + Sync),
}

crate::opaque_debug!(TrashWatch<'_>);

#[async_trait]
pub trait LeftoverKeeper: Send + Sync {
    async fn keep(&self, part: Uri);
}

#[async_trait]
pub trait ArchiveOpener: Send + Sync {
    fn source(&self, location: &str) -> Option<ArchiveSource>;
    fn is_open(&self, archive: &ArchiveSource) -> bool;
    async fn reopen(&self, engine: &Engine, archive: &ArchiveSource) -> Result<ArchiveHold>;
}

pub trait MoveListener: Send + Sync {
    fn moved(&self, from: &Uri, to: &Uri);
    fn deleted(&self, uri: &Uri);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    Added(TransferId),
    Changed(TransferId),
    Progress {
        id: TransferId,
        bytes_done: u64,
        rate: u64,
        eta_secs: Option<u64>,
    },
    Finished(TransferId),
    NeedsAnswer {
        id: TransferId,
        item: u32,
    },
    Busy(bool),
}

#[cfg(test)]
pub(crate) mod testutil {
    use crate::entry::Kind;
    use crate::ops::{OperationKind, Plan, PlanItem, PlanTotals};
    use crate::uri::Uri;
    use crate::vpath::VPath;

    pub(crate) fn plan_item(src: &str, dst: &str, kind: Kind, size: u64) -> PlanItem {
        PlanItem {
            src: Uri::new("a", VPath::parse(src.as_bytes()).unwrap()),
            dst: Uri::new("b", VPath::parse(dst.as_bytes()).unwrap()),
            kind,
            size: Some(size),
            mtime_ms: Some(1000),
            mode: None,
            link_target: None,
            conflict: None,
            proposed_name: None,
            resolution: None,
            keep_source: false,
            failure: None,
        }
    }

    pub(crate) fn plan(kind: OperationKind, items: Vec<PlanItem>) -> Plan {
        Plan {
            kind,
            destination: Uri::root("b"),
            items,
            totals: PlanTotals::default(),
            needs_summary: false,
            hold: crate::ops::PlanHold::default(),
        }
    }
}
