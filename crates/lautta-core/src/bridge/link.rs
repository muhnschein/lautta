// SPDX-License-Identifier: LGPL-2.1-or-later

use super::convert::{entry_from_wire, finished_error, map_error};
use super::registry::Registry;
use crate::entry::Entry;
use crate::error::{Error, ErrorKind, Result};
use crate::provider::{Lane, ProgressSink};
use netvfs_bridge_proto::{
    value_i64, Bridge1Proxy, BridgeError, Connection, OptsBuilder, ProxyResult, Signal, WireCheckItem,
    WireCheckResult, WireEntry, WireWalkItem,
};
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const CANCEL_TAKES_AT_MOST: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobOutcome {
    pub extra: HashMap<String, i64>,
}

impl JobOutcome {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<u64> {
        self.extra.get(key).and_then(|v| u64::try_from(*v).ok())
    }
}

pub(crate) enum ListEvent {
    Batch(Vec<WireEntry>),
    Done(Option<Error>),
}

pub(crate) enum JobEvent {
    Progress { done: i64, total: i64 },
    Checked(Vec<WireCheckResult>),
    Found(Vec<WireWalkItem>),
    Finished(Result<JobOutcome>),
}

pub(crate) fn rpc<T>(r: ProxyResult<T>) -> Result<T> {
    r.map_err(|e| map_error(BridgeError::from(e)))
}

#[derive(Clone, Copy)]
enum Kind {
    List,
    Job,
}

pub struct Link {
    conn: Connection,
    lists: Registry<ListEvent>,
    jobs: Registry<JobEvent>,
}

impl Link {
    pub(crate) fn new(conn: Connection) -> Arc<Self> {
        Arc::new(Self {
            conn,
            lists: Registry::default(),
            jobs: Registry::default(),
        })
    }

    pub(crate) fn proxy(&self) -> &Bridge1Proxy<'static> {
        self.conn.proxy()
    }

    pub(crate) fn route(&self, signal: Signal) -> Option<Signal> {
        match signal {
            Signal::ListBatch { req, entries } => self.lists.push(req, ListEvent::Batch(entries)),
            Signal::ListDone { req, error, message } => {
                let err = finished_error(&error, &message, &HashMap::new());
                self.lists.push(req, ListEvent::Done(err));
            }
            Signal::JobProgress { job, done, total } => {
                self.jobs.push(job, JobEvent::Progress { done, total });
            }
            Signal::JobFinished {
                job,
                error,
                message,
                extra,
            } => {
                let result = match finished_error(&error, &message, &extra) {
                    Some(e) => Err(e),
                    None => Ok(JobOutcome {
                        extra: extra
                            .iter()
                            .filter_map(|(k, v)| value_i64(v).map(|n| (k.clone(), n)))
                            .collect(),
                    }),
                };
                self.jobs.push(job, JobEvent::Finished(result));
            }
            Signal::WalkBatch { job, entries } => self.jobs.push(job, JobEvent::Found(entries)),
            Signal::CheckBatch { job, results } => self.jobs.push(job, JobEvent::Checked(results)),
            other => return Some(other),
        }
        None
    }

    pub(crate) fn close(&self) {
        self.lists.close();
        self.jobs.close();
    }

    fn forget(&self, kind: Kind, id: u32) {
        match kind {
            Kind::List => self.lists.forget(id),
            Kind::Job => self.jobs.forget(id),
        }
    }

    fn cancel_later(self: &Arc<Self>, id: u32) {
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let link = Arc::clone(self);
            rt.spawn(async move {
                link.proxy().cancel(id).await.ok();
            });
        }
    }

    fn cancel_and_see_it_end(
        self: &Arc<Self>,
        id: u32,
        (mut events, progress): (mpsc::UnboundedReceiver<JobEvent>, ProgressSink),
    ) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return self.jobs.forget(id);
        };
        let link = Arc::clone(self);
        rt.spawn(async move {
            let ended = async {
                link.proxy().cancel(id).await.ok();
                while !matches!(events.recv().await, None | Some(JobEvent::Finished(_))) {}
            };
            tokio::time::timeout(CANCEL_TAKES_AT_MOST, ended).await.ok();
            link.jobs.forget(id);
            drop(progress);
        });
    }

    async fn start<F>(self: &Arc<Self>, kind: Kind, call: F) -> Result<RequestGuard>
    where
        F: Future<Output = ProxyResult<u32>> + Send + 'static,
    {
        let (reply, started) = oneshot::channel();
        let link = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(Ok(id)) = reply.send(call.await) {
                link.forget(kind, id);
                link.proxy().cancel(id).await.ok();
            }
        });
        let id = rpc(started.await.map_err(|_cause| lost())?)?;
        Ok(RequestGuard::new(self, kind, id))
    }

    pub(crate) async fn open_read(
        self: &Arc<Self>,
        loc: &str,
        path: &[u8],
        lane: Lane,
    ) -> Result<OpenedRead> {
        let (proxy, loc, path) = (self.proxy().clone(), loc.to_owned(), path.to_vec());
        let (reply, opened) = oneshot::channel();
        let link = Arc::clone(self);
        tokio::spawn(async move {
            let opened = proxy.open_read(&loc, &path, lane.wire()).await;
            reply
                .send(opened.map(|(handle, size)| OpenedRead {
                    link,
                    rt: tokio::runtime::Handle::current(),
                    handle,
                    size,
                    kept: false,
                }))
                .ok();
        });
        rpc(opened.await.map_err(|_cause| lost())?)
    }

    pub(crate) async fn list(
        self: &Arc<Self>,
        loc: &str,
        dir: &[u8],
        lane: Lane,
        out: &mpsc::Sender<Vec<Entry>>,
    ) -> Result<()> {
        let (proxy, loc, dir) = (self.proxy().clone(), loc.to_owned(), dir.to_vec());
        let call = async move { proxy.list(&loc, &dir, lane.wire(), 0).await };
        let mut guard = self.start(Kind::List, call).await?;
        let mut rx = self.lists.subscribe(guard.id);
        while let Some(event) = rx.recv().await {
            match event {
                ListEvent::Batch(batch) => {
                    let entries = batch.iter().map(entry_from_wire).collect();
                    if out.send(entries).await.is_err() {
                        return Err(Error::new(ErrorKind::Canceled, "listing no longer wanted"));
                    }
                }
                ListEvent::Done(None) => {
                    guard.finish();
                    return Ok(());
                }
                ListEvent::Done(Some(e)) => {
                    guard.finish();
                    return Err(e);
                }
            }
        }
        guard.finish();
        Err(lost())
    }

    pub(crate) async fn run_job<F>(self: &Arc<Self>, start: F, progress: &ProgressSink) -> Result<JobOutcome>
    where
        F: Future<Output = ProxyResult<u32>> + Send + 'static,
    {
        let mut guard = self.start(Kind::Job, start).await?;
        guard.told = Some((self.jobs.subscribe(guard.id), Arc::clone(progress)));
        while let Some(event) = guard.next().await {
            match event {
                JobEvent::Progress { done, total } => {
                    progress(u64::try_from(done).unwrap_or(0), u64::try_from(total).ok());
                }
                JobEvent::Checked(_) | JobEvent::Found(_) => {}
                JobEvent::Finished(result) => {
                    guard.finish();
                    return result;
                }
            }
        }
        guard.finish();
        Err(lost())
    }

    pub(crate) async fn check(
        self: &Arc<Self>,
        loc: &str,
        items: &[WireCheckItem],
        lane: Lane,
    ) -> Result<Vec<WireCheckResult>> {
        let (proxy, loc, items) = (self.proxy().clone(), loc.to_owned(), items.to_vec());
        let call = async move { proxy.check(&loc, &items, lane.wire()).await };
        let mut guard = self.start(Kind::Job, call).await?;
        let mut rx = self.jobs.subscribe(guard.id);
        let mut results = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                JobEvent::Checked(batch) => results.extend(batch),
                JobEvent::Finished(result) => {
                    guard.finish();
                    return result.map(|_| results);
                }
                JobEvent::Progress { .. } | JobEvent::Found(_) => {}
            }
        }
        guard.finish();
        Err(lost())
    }

    pub(crate) async fn search(
        self: &Arc<Self>,
        loc: &str,
        root: &[u8],
        text: &str,
        limit: u32,
    ) -> Result<Vec<WireWalkItem>> {
        let opts = OptsBuilder::new().int("limit", i64::from(limit)).build();
        let (proxy, loc, root, text) = (
            self.proxy().clone(),
            loc.to_owned(),
            root.to_vec(),
            text.to_owned(),
        );
        let call = async move { proxy.search(&loc, &root, &text, &opts).await };
        let mut guard = self.start(Kind::Job, call).await?;
        let mut rx = self.jobs.subscribe(guard.id);
        let mut found = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                JobEvent::Found(batch) => found.extend(batch),
                JobEvent::Finished(result) => {
                    guard.finish();
                    return result.map(|_| found);
                }
                JobEvent::Progress { .. } | JobEvent::Checked(_) => {}
            }
        }
        guard.finish();
        Err(lost())
    }
}

pub(crate) struct OpenedRead {
    link: Arc<Link>,
    rt: tokio::runtime::Handle,
    handle: u32,
    size: i64,
    kept: bool,
}

impl OpenedRead {
    pub(crate) fn size(&self) -> i64 {
        self.size
    }

    pub(crate) fn keep(mut self) -> u32 {
        self.kept = true;
        self.handle
    }
}

impl Drop for OpenedRead {
    fn drop(&mut self) {
        if !self.kept {
            let (link, handle) = (Arc::clone(&self.link), self.handle);
            self.rt.spawn(async move {
                link.proxy().close(handle).await.ok();
            });
        }
    }
}

pub(crate) fn lost() -> Error {
    Error::new(ErrorKind::ConnectionLost, "the connection to the bridge was lost")
}

struct RequestGuard {
    link: Arc<Link>,
    kind: Kind,
    id: u32,
    done: bool,
    told: Option<(mpsc::UnboundedReceiver<JobEvent>, ProgressSink)>,
}

impl RequestGuard {
    fn new(link: &Arc<Link>, kind: Kind, id: u32) -> Self {
        Self {
            link: Arc::clone(link),
            kind,
            id,
            done: false,
            told: None,
        }
    }

    async fn next(&mut self) -> Option<JobEvent> {
        self.told.as_mut()?.0.recv().await
    }

    fn finish(&mut self) {
        self.done = true;
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        match self.told.take() {
            Some(told) if !self.done => self.link.cancel_and_see_it_end(self.id, told),
            _ => {
                self.link.forget(self.kind, self.id);
                if !self.done {
                    self.link.cancel_later(self.id);
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::provider::no_progress;
    use netvfs_bridge_proto::fake::FakeBridge;
    use netvfs_bridge_proto::OptsBuilder;

    async fn link() -> Arc<Link> {
        let conn = FakeBridge::new().connect().await.unwrap();
        Link::new(conn)
    }

    #[tokio::test]
    async fn a_start_dropped_before_its_reply_cancels_and_ignores_its_id() {
        let fake = FakeBridge::new();
        let link = Link::new(fake.connect().await.unwrap());
        let (reply, id) = oneshot::channel::<u32>();
        let mut start = Box::pin(link.start(Kind::Job, async move { ProxyResult::Ok(id.await.unwrap()) }));
        assert!(futures_util::FutureExt::now_or_never(&mut start).is_none());
        drop(start);
        reply.send(9).unwrap();
        crate::wait::eventually("the cancel", || !fake.calls_of("Cancel").is_empty()).await;
        assert_eq!(fake.calls_of("Cancel").len(), 1);
        link.route(Signal::JobProgress {
            job: 9,
            done: 1,
            total: 2,
        });
        assert_eq!(link.jobs.len(), 0, "signals of the dropped job are ignored");
    }

    #[tokio::test]
    async fn a_job_that_is_dropped_keeps_what_follows_it_until_it_has_ended() {
        let fake = FakeBridge::new();
        for told_the_end in [true, false] {
            let link = Link::new(fake.connect().await.unwrap());
            let progress: ProgressSink = Arc::new(|_, _| ());
            let still_there = Arc::downgrade(&progress);
            let mut job = Box::pin(link.run_job(async { ProxyResult::Ok(9) }, &progress));
            tokio::select! {
                biased;
                _ = &mut job => panic!("the job goes on"),
                () = crate::wait::eventually("the job to start", || link.jobs.len() == 1) => {}
            }
            let asked = fake.calls_of("Cancel").len();
            drop(job);
            drop(progress);
            crate::wait::eventually("the cancel", || fake.calls_of("Cancel").len() > asked).await;
            assert!(still_there.upgrade().is_some(), "the job may still write");
            if told_the_end {
                link.route(Signal::JobFinished {
                    job: 9,
                    error: "Canceled".into(),
                    message: String::new(),
                    extra: HashMap::new(),
                });
            } else {
                link.close();
            }
            let ended = crate::wait::eventually("the job to end", || still_there.upgrade().is_none());
            let soon = tokio::time::timeout(CANCEL_TAKES_AT_MOST / 2, ended).await;
            assert!(soon.is_ok(), "it was told that the job has ended");
            assert_eq!(link.jobs.len(), 0);
        }
    }

    #[tokio::test]
    async fn a_job_that_ended_by_itself_is_not_cancelled() {
        let fake = FakeBridge::new();
        let link = Link::new(fake.connect().await.unwrap());
        link.route(Signal::JobFinished {
            job: 9,
            error: String::new(),
            message: String::new(),
            extra: HashMap::new(),
        });
        let start = async { ProxyResult::Ok(9) };
        link.run_job(start, &no_progress()).await.unwrap();
        assert_eq!(link.jobs.len(), 0);
        link.proxy().cancel(10).await.ok();
        assert_eq!(fake.calls_of("Cancel").len(), 1, "only the one just sent");
    }

    #[test]
    fn outcomes_expose_unsigned_counts() {
        let outcome = JobOutcome {
            extra: HashMap::from([("files".to_owned(), 2), ("neg".to_owned(), -1)]),
        };
        assert_eq!(outcome.get("files"), Some(2));
        assert_eq!(outcome.get("neg"), None);
        assert_eq!(outcome.get("missing"), None);
    }

    #[tokio::test]
    async fn listing_signals_go_to_their_request_even_when_early() {
        let link = link().await;
        let batch = vec![WireEntry::unknown(b"a", 1)];
        assert!(link
            .route(Signal::ListBatch {
                req: 4,
                entries: batch
            })
            .is_none());
        let mut rx = link.lists.subscribe(4);
        assert!(link
            .route(Signal::ListDone {
                req: 4,
                error: "NotFound".into(),
                message: "gone".into(),
            })
            .is_none());
        assert!(matches!(rx.recv().await, Some(ListEvent::Batch(b)) if b.len() == 1));
        match rx.recv().await {
            Some(ListEvent::Done(Some(e))) => {
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::NotFound, "gone"));
            }
            other => panic!("unexpected event {}", other.is_some()),
        }
    }

    #[tokio::test]
    async fn job_signals_carry_progress_and_integer_extras() {
        let link = link().await;
        let mut rx = link.jobs.subscribe(9);
        link.route(Signal::JobProgress {
            job: 9,
            done: 5,
            total: -1,
        });
        let extra = OptsBuilder::new().int("bytes", 5).str("note", "x").build_owned();
        link.route(Signal::JobFinished {
            job: 9,
            error: String::new(),
            message: String::new(),
            extra,
        });
        assert!(matches!(
            rx.recv().await,
            Some(JobEvent::Progress { done: 5, total: -1 })
        ));
        match rx.recv().await {
            Some(JobEvent::Finished(Ok(outcome))) => {
                assert_eq!(outcome.get("bytes"), Some(5));
                assert!(!outcome.extra.contains_key("note"), "only integers are kept");
            }
            _ => panic!("expected a finished job"),
        }
    }

    #[tokio::test]
    async fn job_errors_keep_detail_and_retry_hint() {
        let link = link().await;
        let mut rx = link.jobs.subscribe(1);
        let extra = OptsBuilder::new()
            .str("detail", "d")
            .int("retryAfterMs", 700)
            .build_owned();
        link.route(Signal::JobFinished {
            job: 1,
            error: "RateLimited".into(),
            message: "m".into(),
            extra,
        });
        match rx.recv().await {
            Some(JobEvent::Finished(Err(e))) => {
                assert_eq!(e.kind, ErrorKind::RateLimited);
                assert_eq!((e.detail.as_deref(), e.retry_after_ms), (Some("d"), Some(700)));
            }
            _ => panic!("expected a failed job"),
        }
    }

    #[tokio::test]
    async fn other_signals_are_handed_back_and_batches_go_to_their_job() {
        let link = link().await;
        assert!(matches!(
            link.route(Signal::LocationsChanged),
            Some(Signal::LocationsChanged)
        ));
        assert!(matches!(
            link.route(Signal::NetworkChanged("wifi".into())),
            Some(Signal::NetworkChanged(_))
        ));
        let mut rx = link.jobs.subscribe(1);
        assert!(link
            .route(Signal::WalkBatch {
                job: 1,
                entries: Vec::new()
            })
            .is_none());
        assert!(link
            .route(Signal::CheckBatch {
                job: 1,
                results: Vec::new()
            })
            .is_none());
        assert!(matches!(rx.recv().await, Some(JobEvent::Found(_))));
        assert!(matches!(rx.recv().await, Some(JobEvent::Checked(_))));
    }

    #[tokio::test]
    async fn closing_ends_every_waiting_request_with_connection_lost() {
        let link = link().await;
        let mut lists = link.lists.subscribe(1);
        let mut jobs = link.jobs.subscribe(2);
        link.close();
        assert!(lists.recv().await.is_none());
        assert!(jobs.recv().await.is_none());
        let progress = no_progress();
        let e = link
            .run_job(async { ProxyResult::Ok(3u32) }, &progress)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        assert_eq!(lost().kind, ErrorKind::ConnectionLost);
    }
}
