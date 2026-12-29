// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::{Error, ErrorKind, Result};
use crate::ops::OperationKind;
use crate::sys;
use crate::transfer::{Reading, TransferId, TransferOptions, TransferState, TransferSummary};
use crate::uri::Uri;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

const SHOWN_AFTER: Duration = Duration::from_secs(1);

type Announce = Box<dyn Fn(TransferId) + Send + Sync>;

#[must_use]
pub fn is_preparing(id: TransferId) -> bool {
    id < 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub kind: OperationKind,
    pub sources: Vec<Uri>,
    pub dest: Uri,
    pub trash: bool,
}

struct Entry {
    id: TransferId,
    request: Request,
    title: String,
    created_ms: i64,
    shown: bool,
    cancel: Arc<Notify>,
}

impl Entry {
    fn summary(&self) -> TransferSummary {
        TransferSummary {
            id: self.id,
            kind: self.request.kind,
            title: self.title.clone(),
            state: TransferState::Running,
            dest: self.request.dest.clone(),
            position: i64::MAX,
            created_ms: self.created_ms,
            finished_ms: None,
            bytes_total: 0,
            bytes_done: 0,
            items_total: self.request.sources.len() as u64,
            items_done: 0,
            items_failed: 0,
            items_skipped: 0,
            error: None,
            options: TransferOptions {
                trash: self.request.trash,
                ..TransferOptions::default()
            },
        }
    }
}

#[derive(Default)]
struct Table {
    last: TransferId,
    entries: Vec<Entry>,
}

struct Shared {
    table: Mutex<Table>,
    announce: Announce,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone)]
pub struct Preparations(Arc<Shared>);

crate::opaque_debug!(Preparations);

impl Preparations {
    pub fn new(announce: impl Fn(TransferId) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Shared {
            table: Mutex::default(),
            announce: Box::new(announce),
        }))
    }

    #[must_use]
    pub fn begin(&self, request: Request, title: String) -> Option<Preparing> {
        let mut table = self.0.lock();
        if table.entries.iter().any(|e| e.request == request) {
            return None;
        }
        table.last = table.last.saturating_sub(1);
        let id = table.last;
        let cancel = Arc::new(Notify::new());
        table.entries.push(Entry {
            id,
            request,
            title,
            created_ms: crate::org::now_ms(),
            shown: false,
            cancel: Arc::clone(&cancel),
        });
        drop(table);
        Some(Preparing {
            shared: Arc::clone(&self.0),
            id,
            cancel,
            show_at: sys::later_tick(Instant::now(), SHOWN_AFTER),
            reading: None,
        })
    }

    pub fn list(&self) -> Vec<TransferSummary> {
        let table = self.0.lock();
        table
            .entries
            .iter()
            .filter(|e| e.shown)
            .map(Entry::summary)
            .collect()
    }

    #[must_use]
    #[allow(clippy::significant_drop_tightening)]
    pub fn source(&self, id: TransferId) -> Option<Uri> {
        let table = self.0.lock();
        let entry = table.entries.iter().find(|e| e.id == id)?;
        entry.request.sources.first().cloned()
    }

    pub fn cancel(&self, id: TransferId) {
        if let Some(e) = self.0.lock().entries.iter().find(|e| e.id == id) {
            e.cancel.notify_one();
        }
    }
}

pub struct Preparing {
    shared: Arc<Shared>,
    id: TransferId,
    cancel: Arc<Notify>,
    show_at: Instant,
    reading: Option<Arc<Reading>>,
}

crate::opaque_debug!(Preparing);

impl Preparing {
    pub(crate) fn reads(&mut self, reading: Reading) {
        self.reading = Some(Arc::new(reading));
    }

    pub(crate) fn reading(&self) -> Option<Arc<Reading>> {
        self.reading.clone()
    }

    pub async fn watch<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let mut work = pin!(work);
        tokio::select! {
            biased;
            () = self.cancel.notified() => return Err(Error::kind(ErrorKind::Canceled)),
            res = &mut work => return res,
            () = tokio::time::sleep_until(self.show_at) => self.show(),
        }
        tokio::select! {
            biased;
            () = self.cancel.notified() => Err(Error::kind(ErrorKind::Canceled)),
            res = work => res,
        }
    }

    fn show(&self) {
        let mut table = self.shared.lock();
        if let Some(e) = table.entries.iter_mut().find(|e| e.id == self.id) {
            e.shown = true;
        }
        drop(table);
        (self.shared.announce)(self.id);
    }
}

impl Drop for Preparing {
    fn drop(&mut self) {
        let mut table = self.shared.lock();
        let shown = table.entries.iter().any(|e| e.id == self.id && e.shown);
        table.entries.retain(|e| e.id != self.id);
        drop(table);
        if shown {
            (self.shared.announce)(self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    const HANG_GUARD: Duration = Duration::from_secs(30);

    fn request(name: &str) -> Request {
        Request {
            kind: OperationKind::Copy,
            sources: vec![Uri::parse(&format!("lautta://nv-nas/{name}")).unwrap()],
            dest: Uri::parse("lautta://user-downloads/").unwrap(),
            trash: false,
        }
    }

    fn world() -> (Preparations, Arc<Mutex<Vec<TransferId>>>) {
        let told: Arc<Mutex<Vec<TransferId>>> = Arc::default();
        let t = Arc::clone(&told);
        (Preparations::new(move |id| t.lock().unwrap().push(id)), told)
    }

    fn begin(p: &Preparations, name: &str) -> Preparing {
        p.begin(request(name), name.into()).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_long_preparation_is_shown_and_it_goes_when_done() {
        let (p, told) = world();
        let quick = begin(&p, "quick");
        assert_eq!(quick.watch(ready(Ok(7))).await.unwrap(), 7);
        drop(quick);
        assert!(told.lock().unwrap().is_empty(), "nothing flickers");

        let slow = begin(&p, "slow");
        let id = slow.id;
        let seen = slow
            .watch(async {
                tokio::time::sleep(SHOWN_AFTER.checked_sub(Duration::from_millis(1)).unwrap()).await;
                let before = p.list().len();
                tokio::time::sleep(Duration::from_millis(2)).await;
                Ok((before, p.list()))
            })
            .await
            .unwrap();
        assert_eq!(seen.0, 0, "not before a second has passed");
        let [row] = &seen.1[..] else {
            panic!("one row: {:?}", seen.1);
        };
        assert!(is_preparing(row.id));
        assert_eq!((row.id, row.title.as_str(), row.items_total), (id, "slow", 1));
        assert_eq!(
            (row.kind, row.state),
            (OperationKind::Copy, TransferState::Running)
        );
        assert_eq!(p.source(id), Some(request("slow").sources.remove(0)));
        assert_eq!(*told.lock().unwrap(), [id]);
        drop(slow);
        assert_eq!(p.list(), []);
        assert_eq!(*told.lock().unwrap(), [id, id], "its row goes");
    }

    #[tokio::test(start_paused = true)]
    async fn the_same_request_is_prepared_once_at_a_time() {
        let (p, _) = world();
        let first = begin(&p, "a");
        assert!(p.begin(request("a"), "a".into()).is_none(), "tapped twice");
        let other = begin(&p, "b");
        assert_ne!(first.id, other.id);
        drop(first);
        assert!(p.begin(request("a"), "a".into()).is_some(), "asked again later");
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_ends_only_the_one_it_names() {
        let (p, _) = world();
        let (a, b) = (begin(&p, "a"), begin(&p, "b"));
        p.cancel(a.id);
        let early = tokio::time::timeout(HANG_GUARD, a.watch(pending::<Result<()>>()));
        let early = early.await.unwrap().unwrap_err();
        assert_eq!(early.kind, ErrorKind::Canceled, "before it is shown");
        assert_eq!(p.list(), []);
        let late = b.watch(async {
            tokio::time::sleep(SHOWN_AFTER * 2).await;
            p.cancel(b.id);
            pending::<Result<()>>().await
        });
        let late = tokio::time::timeout(HANG_GUARD, late).await.unwrap().unwrap_err();
        assert_eq!(late.kind, ErrorKind::Canceled, "while it is shown");
    }
}
