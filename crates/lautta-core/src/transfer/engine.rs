// SPDX-License-Identifier: LGPL-2.1-or-later

use super::clock::{Clock, SystemClock};
use super::exec::{self, ItemEnv, ItemJob, Outcome, ServerCopies};
use super::model::{Check, ItemState, Transfer, TransferId, TransferItem, TransferState, TransferSummary};
use super::model::{TransferOptions, WaitReason};
use super::progress::RateEstimator;
use super::scheduler::{is_bridge_location, ItemRef, Scheduler};
use super::store::{ProgressThrottle, Store, Write, DEFAULT_RETENTION_DAYS};
use super::{ArchiveOpener, LeftoverKeeper, MoveListener, TransferEvent, Trasher};
use crate::db::Db;
use crate::entry::Kind;
use crate::error::{Error, ErrorKind, Result};
use crate::num::At as _;
use crate::ops::conflict::ConflictType;
use crate::ops::{Conflict, ConflictChoice, OperationKind, Plan, PlanItem};
use crate::provider::archive::is_archive_location;
use crate::provider::{ProgressSink, ProviderResolver};
use crate::room::{Room, Share};
use crate::uri::Uri;
use crate::vpath::VPath;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub backoff_base: Duration,
    pub max_retries: u32,
    pub scratch_dir: PathBuf,
    pub room: Room,
    pub retention_days: u32,
    pub progress_event_interval_ms: i64,
    pub wait_retry: Duration,
    pub wait_retry_max: Duration,
}

impl EngineConfig {
    #[must_use]
    pub fn wait_delay(&self, waits: u32) -> Duration {
        self.wait_retry
            .saturating_mul(2u32.saturating_pow(waits))
            .min(self.wait_retry_max)
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            backoff_base: Duration::from_secs(1),
            max_retries: 3,
            scratch_dir: std::env::temp_dir(),
            room: Room::default(),
            retention_days: DEFAULT_RETENTION_DAYS,
            progress_event_interval_ms: 250,
            wait_retry: Duration::from_secs(15),
            wait_retry_max: Duration::from_mins(5),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemChanges {
    pub rev: u64,
    pub all: bool,
    pub items: Vec<TransferItem>,
}

#[derive(Clone)]
pub struct EngineDeps {
    pub db: Db,
    pub resolver: Arc<dyn ProviderResolver>,
    pub trasher: Option<Arc<dyn Trasher>>,
    pub moves: Option<Arc<dyn MoveListener>>,
    pub leftovers: Option<Arc<dyn LeftoverKeeper>>,
    pub archives: Option<Arc<dyn ArchiveOpener>>,
    pub clock: Arc<dyn Clock>,
}

crate::opaque_debug!(EngineDeps);

impl EngineDeps {
    pub fn new(db: Db, resolver: Arc<dyn ProviderResolver>) -> Self {
        Self {
            db,
            resolver,
            trasher: None,
            moves: None,
            leftovers: None,
            archives: None,
            clock: Arc::new(SystemClock),
        }
    }
}

struct Live {
    t: Transfer,
    born: u64,
    revs: Vec<u64>,
    running: HashMap<u32, Running>,
    item_bytes: HashMap<u32, u64>,
    rate: RateEstimator,
    last_event_ms: i64,
    finalizer: Option<AbortHandle>,
    locations: HashSet<String>,
    waits: u32,
    opening: Arc<tokio::sync::Mutex<()>>,
    round: u32,
    was_cut_off: bool,
}

impl Live {
    fn new(t: Transfer, born: u64) -> Self {
        let mut locations: HashSet<String> = t
            .items
            .iter()
            .flat_map(|i| [i.plan.src.location.clone(), i.plan.dst.location.clone()])
            .collect();
        locations.insert(t.dest.location.clone());
        let packed = t.options.packing.iter().flat_map(|p| &p.sources);
        locations.extend(packed.map(|uri| uri.location.clone()));
        let archives = t.options.archive.iter().flat_map(|a| a.files());
        locations.extend(archives.map(|file| file.location.clone()));
        let revs = vec![born; t.items.len()];
        Self {
            t,
            born,
            revs,
            running: HashMap::new(),
            item_bytes: HashMap::new(),
            rate: RateEstimator::default(),
            last_event_ms: i64::MIN,
            finalizer: None,
            locations,
            waits: 0,
            opening: Arc::default(),
            round: 0,
            was_cut_off: false,
        }
    }

    fn shown(&self, item: &TransferItem) -> TransferItem {
        TransferItem {
            committed: self.item_bytes.get(&item.seq).copied().unwrap_or(item.committed),
            ..item.clone()
        }
    }

    fn shown_items(&self) -> Vec<TransferItem> {
        self.t.items.iter().map(|i| self.shown(i)).collect()
    }

    fn is_current(&self, seq: u32) -> bool {
        let me = tokio::task::try_id();
        me.is_some() && self.running.get(&seq).map(|r| r.task.id()) == me
    }

    fn live_bytes(&self) -> u64 {
        self.item_bytes.values().sum()
    }

    fn summary(&self) -> TransferSummary {
        let mut s = self.t.summary();
        s.bytes_done = s
            .bytes_done
            .saturating_add(self.live_bytes())
            .min(s.bytes_total.max(s.bytes_done));
        s
    }

    fn pending_items(&self, op: OperationKind) -> Vec<(u32, bool)> {
        self.t
            .items
            .iter()
            .filter(|i| i.state == ItemState::Pending)
            .map(|i| (i.seq, is_barrier(op, i.plan.kind, self.t.options.trash)))
            .collect()
    }
}

struct Running {
    task: JoinHandle<()>,
    committed: bool,
}

fn is_barrier(op: OperationKind, kind: Kind, trash: bool) -> bool {
    (op == OperationKind::Delete && !trash) || kind != Kind::File
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct State {
    live: BTreeMap<TransferId, Live>,
    sched: Scheduler,
    bridge_up: bool,
    network_up: bool,
    volumes_gone: HashSet<String>,
    reading: HashMap<u64, (OperationKind, Vec<Uri>)>,
    throttle: ProgressThrottle,
    busy: bool,
    halted: bool,
}

enum Cmd {
    Write(Box<Write>),
    Flush(oneshot::Sender<()>),
}

struct Inner {
    deps: EngineDeps,
    cfg: EngineConfig,
    store: Store,
    state: Mutex<State>,
    events: broadcast::Sender<TransferEvent>,
    writer: mpsc::UnboundedSender<Cmd>,
    rt: tokio::runtime::Handle,
    rev: AtomicU64,
    retention_days: AtomicU32,
    server_copies: ServerCopies,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

crate::opaque_debug!(Engine);

enum Next {
    Stop,
    Rerun,
    Retry(Duration),
    Fail(Error),
}

struct Prepared {
    env: ItemEnv,
    job: ItemJob,
}

fn temp_name(op: OperationKind, name: &[u8], pick: ItemRef) -> Vec<u8> {
    if op == OperationKind::Compress {
        exec::own_temp_name(name)
    } else {
        exec::temp_name_for(name, pick.transfer, pick.seq)
    }
}

fn wait_reason_for(kind: ErrorKind) -> Option<WaitReason> {
    match kind {
        ErrorKind::ConnectionLost | ErrorKind::BridgeUnavailable => Some(WaitReason::Bridge),
        ErrorKind::NetworkUnreachable => Some(WaitReason::Network),
        _ => None,
    }
}

#[derive(Default)]
struct Files<'a> {
    named: HashSet<(&'a str, &'a VPath)>,
    above: HashSet<(&'a str, VPath)>,
}

impl<'a> Files<'a> {
    fn of(uris: impl IntoIterator<Item = &'a Uri>) -> Self {
        let mut files = Files::default();
        for uri in uris {
            if files.named.insert((&uri.location, &uri.path)) {
                let above = uri.path.ancestors();
                files
                    .above
                    .extend(above.into_iter().map(|p| (uri.location.as_str(), p)));
            }
        }
        files
    }

    fn hold(&self, uri: &Uri) -> bool {
        let at = uri.location.as_str();
        self.named.contains(&(at, &uri.path))
            || uri.path.ancestors().iter().any(|p| self.named.contains(&(at, p)))
    }

    fn are_in(&self, uri: &Uri) -> bool {
        let at = uri.location.as_str();
        self.named.contains(&(at, &uri.path)) || self.above.contains(&(at, uri.path.clone()))
    }

    fn touch(&self, uri: &Uri) -> bool {
        self.hold(uri) || self.are_in(uri)
    }
}

fn uris_on<'a>(t: &'a Transfer, server: &'a str) -> impl Iterator<Item = &'a Uri> {
    t.items
        .iter()
        .flat_map(|i| [&i.plan.src, &i.plan.dst])
        .filter(move |uri| uri.location == server)
}

fn shares_files(a: &Transfer, b: &Transfer, server: &str) -> bool {
    let files = Files::of(uris_on(b, server));
    uris_on(a, server).any(|uri| files.touch(uri))
}

fn not_copied(t: &Transfer) -> Vec<&Uri> {
    if t.kind == OperationKind::Delete {
        return Vec::new();
    }
    let mut left: Vec<&Uri> = t
        .items
        .iter()
        .filter(|i| i.state != ItemState::Done)
        .map(|i| &i.plan.src)
        .collect();
    if !left.is_empty() {
        left.extend(t.options.packing.iter().flat_map(|p| &p.sources));
        left.extend(&t.options.archives);
    }
    left
}

fn is_on_the_phone(uri: &Uri) -> bool {
    !is_bridge_location(&uri.location)
}

fn runs_in(room: &Room, t: &Transfer, plan: &PlanItem) -> Option<Share> {
    let to_the_trash = t.kind == OperationKind::Delete && t.options.trash;
    if to_the_trash || t.options.restore.is_some() {
        return None;
    }
    let leaves = matches!(t.kind, OperationKind::Move | OperationKind::Delete) && is_on_the_phone(&plan.src);
    let careful = is_archive_location(&plan.src.location);
    let may_return = if leaves { plan.size.unwrap_or(0) } else { 0 };
    (careful || leaves || is_on_the_phone(&plan.dst)).then(|| room.running(may_return, careful))
}

fn cleared_from(room: &Room, dst: &Uri, bytes: u64) -> Option<Share> {
    is_on_the_phone(dst).then(|| room.clearing(bytes))
}

fn deletes_for_good(t: &Transfer) -> bool {
    t.kind == OperationKind::Delete && !t.options.trash
}

fn lets_copies_go_first(t: &Transfer) -> bool {
    deletes_for_good(t) || (t.kind == OperationKind::Move && t.options.restore.is_none())
}

fn waits_for_a_copy(st: &State, live: &Live) -> bool {
    if !lets_copies_go_first(&live.t) || live.t.state.is_finished() {
        return false;
    }
    let is_move = live.t.kind == OperationKind::Move;
    let transfers = st.live.values().filter(|l| !l.t.state.is_finished());
    let ahead = transfers.filter(|l| !is_move || l.t.kind != OperationKind::Move || l.t.id < live.t.id);
    let preparing = st.reading.values();
    let reading = ahead
        .flat_map(|l| not_copied(&l.t))
        .chain(
            preparing
                .filter(|(kind, _)| !is_move || *kind != OperationKind::Move)
                .flat_map(|(_, sources)| sources),
        )
        .filter(|uri| live.locations.contains(&uri.location));
    let files = Files::of(reading);
    live.t
        .items
        .iter()
        .any(|i| !i.state.is_settled() && files.touch(&i.plan.src))
}

fn on_their_way(st: &State) -> Files<'_> {
    let copies = st
        .live
        .values()
        .map(|l| &l.t)
        .filter(|t| matches!(t.kind, OperationKind::Copy | OperationKind::Compress))
        .filter(|t| !t.state.is_finished());
    Files::of(copies.flat_map(|t| {
        let files = t.items.iter().filter(|i| i.plan.kind != Kind::Dir);
        let packed = t.options.packing.iter().flat_map(|p| &p.sources);
        files
            .filter(|i| !i.state.is_settled())
            .map(|i| &i.plan.src)
            .chain(packed)
    }))
}

fn was_not_copied(item: &TransferItem) -> bool {
    let kind = item.error.as_deref().and_then(|e| e.split(':').next());
    item.state == ItemState::Failed && kind == Some(ErrorKind::NotCopied.name())
}

fn kept(st: &State, live: &Live, agreed: &[Uri]) -> HashSet<u32> {
    let mut asked_for = live.t.items.iter().filter(|i| was_not_copied(i)).peekable();
    if asked_for.peek().is_none() {
        return HashSet::new();
    }
    let agreed: HashSet<&Uri> = agreed.iter().collect();
    let on_their_way = on_their_way(st);
    let only_here = Files::of(
        asked_for
            .map(|i| &i.plan.src)
            .filter(|src| !agreed.contains(src) && !on_their_way.hold(src)),
    );
    let failed = live.t.items.iter().filter(|i| i.state == ItemState::Failed);
    failed
        .filter(|i| only_here.are_in(&i.plan.src))
        .map(|i| i.seq)
        .collect()
}

fn servers_read(live: &Live, queue: &str) -> Vec<String> {
    let dest = &live.t.dest.location;
    if queue != dest {
        return Vec::new();
    }
    let archives = live.t.options.archives.iter().map(|a| &a.location);
    let read: HashSet<&String> = live.locations.iter().chain(archives).collect();
    read.into_iter()
        .filter(|l| *l != dest && is_bridge_location(l))
        .cloned()
        .collect()
}

fn queue_among(st: &State, t: &Transfer) -> String {
    let server = &t.dest.location;
    let queue = queue_of(t);
    let waits = queue != *server
        && st
            .live
            .values()
            .any(|l| l.t.id != t.id && !l.t.state.is_finished() && shares_files(&l.t, t, server));
    if waits {
        server.clone()
    } else {
        queue
    }
}

fn queue_of(t: &Transfer) -> String {
    let server = &t.dest.location;
    let sends_no_bytes = match t.kind {
        OperationKind::Delete => true,
        OperationKind::Move => t.items.iter().all(|i| i.plan.src.location == *server),
        _ => false,
    };
    if sends_no_bytes && is_bridge_location(server) {
        format!("{server} in passing")
    } else {
        server.clone()
    }
}

struct MovedDir {
    src: Uri,
    dst: Uri,
    is_link: bool,
}

fn moved_dirs(t: &Transfer) -> Vec<MovedDir> {
    let whole_subtree_done = |at: usize| {
        t.items
            .get(at..t.subtree_end(at))
            .unwrap_or_default()
            .iter()
            .all(|i| i.state == ItemState::Done)
    };
    t.items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.plan.kind == Kind::Dir && i.state == ItemState::Done && !i.plan.keep_source)
        .filter(|(at, i)| i.plan.link_target.is_none() || whole_subtree_done(*at))
        .map(|(_, i)| MovedDir {
            src: i.plan.src.clone(),
            dst: i.plan.dst.clone(),
            is_link: i.plan.link_target.is_some(),
        })
        .collect()
}

fn not_found(id: TransferId) -> Error {
    Error::new(ErrorKind::NotFound, format!("no transfer {id}"))
}

fn bad_state(what: &str, state: TransferState) -> Error {
    Error::new(
        ErrorKind::InvalidArgument,
        format!("cannot {what} a transfer that is {state:?}"),
    )
}

fn spawn_writer(store: Store) -> mpsc::UnboundedSender<Cmd> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            let mut writes = Vec::new();
            let mut flushes = Vec::new();
            let mut take = |cmd: Cmd| match cmd {
                Cmd::Write(w) => writes.push(*w),
                Cmd::Flush(f) => flushes.push(f),
            };
            take(first);
            while let Ok(more) = rx.try_recv() {
                take(more);
            }
            let s = store.clone();
            let applied = tokio::task::spawn_blocking(move || s.apply(&writes)).await;
            match applied {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log::warn!("could not save the transfer queue: {e}"),
                Err(e) => log::warn!("queue writer failed: {e}"),
            }
            for f in flushes {
                f.send(()).ok();
            }
        }
    });
    tx
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
}

#[allow(clippy::significant_drop_tightening)]
impl Engine {
    #[must_use]
    pub fn new(deps: EngineDeps, cfg: EngineConfig) -> Self {
        let store = Store::new(deps.db.clone());
        let (events, _) = broadcast::channel(1024);
        let state = State {
            bridge_up: true,
            network_up: true,
            ..State::default()
        };
        Self {
            inner: Arc::new(Inner {
                writer: spawn_writer(store.clone()),
                rt: tokio::runtime::Handle::current(),
                deps,
                retention_days: AtomicU32::new(cfg.retention_days),
                cfg,
                store,
                state: Mutex::new(state),
                events,
                rev: AtomicU64::new(0),
                server_copies: ServerCopies::default(),
            }),
        }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<TransferEvent> {
        self.inner.events.subscribe()
    }

    pub async fn load(&self, auto_resume: bool) -> Result<usize> {
        let store = self.inner.store.clone();
        let (now, days) = (self.inner.deps.clock.now_ms(), self.inner.retention_days());
        let (all, cancel_pending) = blocking(move || {
            store.purge_history(now, days)?;
            Ok((store.load_all()?, store.pending_cancels()?))
        })
        .await?;
        let mut st = self.inner.lock();
        let mut resumable = Vec::new();
        let mut to_cancel = Vec::new();
        let mut waited = Vec::new();
        for t in all {
            let id = t.id;
            if st.live.contains_key(&id) {
                continue;
            }
            if t.state == TransferState::Waiting(WaitReason::Copying) && deletes_for_good(&t) {
                waited.push(id);
            }
            if !t.state.is_finished() {
                let unlockable = t.options.packing.as_ref().is_some_and(|p| p.lost_its_password());
                if cancel_pending.contains(&id) || unlockable {
                    to_cancel.push(id);
                } else {
                    resumable.push(id);
                }
            }
            self.inner.adopt(&mut st, t);
        }
        self.inner.keep_what_lost_its_copy(&mut st, waited);
        for id in to_cancel {
            if let Err(e) = self.inner.cancel_locked(&mut st, id) {
                log::warn!("cancel at start failed: {e}");
            }
        }
        if auto_resume {
            for id in &resumable {
                if let Err(e) = self.inner.resume_locked(&mut st, *id) {
                    log::debug!("not resumed: {e}");
                }
            }
        }
        self.inner.refresh_busy(&mut st);
        Ok(resumable.len())
    }

    pub async fn add(&self, plan: Plan, title: &str, options: TransferOptions) -> Result<TransferId> {
        let mut t = Transfer::from_plan(0, plan, title, options, self.inner.deps.clock.now_ms());
        let packed = t.options.packing.iter().flat_map(|p| &p.sources);
        let sources = t.items.iter().map(|i| &i.plan.src).chain(packed);
        t.options.archives = self.inner.archives_of(sources);
        let store = self.inner.store.clone();
        let t = blocking(move || {
            store.insert(&mut t)?;
            Ok(t)
        })
        .await?;
        let id = t.id;
        let mut st = self.inner.lock();
        self.inner.register(&mut st, t);
        self.inner.emit(TransferEvent::Added(id));
        self.inner.apply_gates(&mut st);
        self.inner.refresh_busy(&mut st);
        self.inner.pump(&mut st);
        self.inner.maybe_finish(&mut st, id);
        Ok(id)
    }

    #[must_use]
    pub fn reading(&self, kind: OperationKind, sources: &[Uri]) -> Reading {
        let key = self.inner.next_rev();
        let archives = self.inner.archives_of(sources);
        let mut st = self.inner.lock();
        st.reading.insert(key, (kind, [sources, &archives].concat()));
        self.inner.gate_those_behind_copies(&mut st);
        Reading {
            inner: Arc::clone(&self.inner),
            key,
        }
    }

    pub fn list(&self) -> Vec<TransferSummary> {
        let st = self.inner.lock();
        let mut all: Vec<TransferSummary> = st.live.values().map(Live::summary).collect();
        all.sort_by_key(|s| (s.position, s.id));
        all
    }

    pub fn get(&self, id: TransferId) -> Option<TransferSummary> {
        self.inner.lock().live.get(&id).map(Live::summary)
    }

    pub fn items(&self, id: TransferId) -> Result<Vec<TransferItem>> {
        let st = self.inner.lock();
        st.live
            .get(&id)
            .map(Live::shown_items)
            .ok_or_else(|| not_found(id))
    }

    pub fn items_since(&self, id: TransferId, since: u64) -> Result<ItemChanges> {
        let st = self.inner.lock();
        let live = st.live.get(&id).ok_or_else(|| not_found(id))?;
        let rev = self.inner.rev.load(Ordering::Acquire);
        if since < live.born {
            return Ok(ItemChanges {
                rev,
                all: true,
                items: live.shown_items(),
            });
        }
        let items = live
            .t
            .items
            .iter()
            .zip(&live.revs)
            .filter(|(i, r)| **r > since || live.item_bytes.contains_key(&i.seq))
            .map(|(i, _)| live.shown(i))
            .collect();
        Ok(ItemChanges {
            rev,
            all: false,
            items,
        })
    }

    #[must_use]
    pub fn landed(&self, id: TransferId) -> Vec<Uri> {
        self.inner
            .lock()
            .live
            .get(&id)
            .map(|l| l.t.landed())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn unfinished_archives(&self, dir: &Uri) -> Vec<Vec<u8>> {
        let st = self.inner.lock();
        st.live
            .values()
            .filter(|l| l.t.kind == OperationKind::Compress && !l.t.state.is_finished())
            .filter(|l| l.t.dest == *dir)
            .flat_map(|l| &l.t.items)
            .filter_map(|i| i.plan.dst.name().map(<[u8]>::to_vec))
            .collect()
    }

    #[must_use]
    pub fn may_still_run(&self, id: TransferId) -> bool {
        let st = self.inner.lock();
        st.live.get(&id).is_some_and(|l| match l.t.state {
            TransferState::Failed => {
                l.t.items
                    .iter()
                    .any(|i| i.state == ItemState::Failed && i.plan.failure.is_none())
            }
            state => !state.is_finished(),
        })
    }

    #[must_use]
    pub fn reads_from(&self, id: TransferId, location: &str) -> bool {
        let st = self.inner.lock();
        st.live.get(&id).is_some_and(|l| {
            let first = l.t.items.first().map(|i| &i.plan.src);
            let around = l.t.options.archive.iter().flat_map(|a| a.files());
            first
                .into_iter()
                .chain(around)
                .any(|uri| uri.location == location)
        })
    }

    #[must_use]
    pub fn first_item(&self, id: TransferId) -> Option<PlanItem> {
        let st = self.inner.lock();
        st.live.get(&id)?.t.items.first().map(|i| i.plan.clone())
    }

    #[must_use]
    pub fn first_refused(&self, id: TransferId) -> Option<PlanItem> {
        let st = self.inner.lock();
        let refused = ErrorKind::PermissionDenied.name();
        st.live.get(&id)?.t.items.iter().find_map(|i| {
            let kind = i.error.as_deref()?.split(':').next()?;
            (kind == refused).then(|| i.plan.clone())
        })
    }

    #[must_use]
    pub fn weakest_check(&self, id: TransferId) -> Option<Check> {
        let st = self.inner.lock();
        let items = &st.live.get(&id)?.t.items;
        let done = items.iter().filter(|i| i.state == ItemState::Done);
        done.filter_map(|i| i.check).min()
    }

    pub fn questions(&self, id: TransferId) -> Result<Vec<(u32, Conflict)>> {
        let st = self.inner.lock();
        let live = st.live.get(&id).ok_or_else(|| not_found(id))?;
        if live.t.state.is_finished() {
            return Ok(Vec::new());
        }
        Ok(live
            .t
            .questions()
            .filter_map(|i| i.plan.conflict.clone().map(|c| (i.seq, c)))
            .collect())
    }

    pub async fn wait_for(
        &self,
        id: TransferId,
        pred: impl Fn(&TransferSummary) -> bool,
    ) -> Result<TransferSummary> {
        let mut rx = self.subscribe();
        loop {
            let s = self.get(id).ok_or_else(|| not_found(id))?;
            if pred(&s) {
                return Ok(s);
            }
            if rx.recv().await == Err(broadcast::error::RecvError::Closed) {
                return Err(Error::new(ErrorKind::Internal, "engine stopped"));
            }
        }
    }

    pub fn pause(&self, id: TransferId) -> Result<()> {
        let mut st = self.inner.lock();
        let state = st.live.get(&id).ok_or_else(|| not_found(id))?.t.state;
        if state.is_finished() || state == TransferState::Paused {
            return Err(bad_state("pause", state));
        }
        self.inner.suspend(&mut st, id, TransferState::Paused)?;
        self.inner.pump(&mut st);
        Ok(())
    }

    pub fn resume(&self, id: TransferId) -> Result<()> {
        let mut st = self.inner.lock();
        self.inner.resume_locked(&mut st, id)
    }

    pub fn pause_all(&self) {
        let mut st = self.inner.lock();
        let ids: Vec<TransferId> = st
            .live
            .values()
            .filter(|l| !l.t.state.is_finished() && l.t.state != TransferState::Paused)
            .map(|l| l.t.id)
            .collect();
        for id in ids {
            if let Err(e) = self.inner.suspend(&mut st, id, TransferState::Paused) {
                log::debug!("not paused: {e}");
            }
        }
    }

    pub fn resume_all(&self) {
        let mut st = self.inner.lock();
        let ids: Vec<TransferId> = st
            .live
            .values()
            .filter(|l| l.t.state == TransferState::Paused)
            .map(|l| l.t.id)
            .collect();
        for id in ids {
            if let Err(e) = self.inner.resume_locked(&mut st, id) {
                log::debug!("not resumed: {e}");
            }
        }
    }

    pub fn cancel(&self, id: TransferId) -> Result<()> {
        let mut st = self.inner.lock();
        self.inner.cancel_locked(&mut st, id)
    }

    pub fn set_cancel_pending(&self, id: TransferId, pending: bool) -> Result<()> {
        {
            let st = self.inner.lock();
            let live = st.live.get(&id).ok_or_else(|| not_found(id))?;
            if pending && live.t.state.is_finished() {
                return Err(bad_state("cancel", live.t.state));
            }
        }
        self.inner.store.set_cancel_pending(id, pending)
    }

    pub fn cancel_pending(&self, id: TransferId) -> Result<bool> {
        Ok(self.inner.store.pending_cancels()?.contains(&id))
    }

    pub fn retry_failed(&self, id: TransferId) -> Result<()> {
        let mut st = self.inner.lock();
        self.inner.retry_locked(&mut st, id, &[])
    }

    pub fn retry_and_delete(&self, id: TransferId, agreed: &[Uri]) -> Result<()> {
        let mut st = self.inner.lock();
        self.inner.retry_locked(&mut st, id, agreed)
    }

    #[must_use]
    pub fn kept_files(&self, id: TransferId) -> Vec<Uri> {
        let st = self.inner.lock();
        let Some(live) = st.live.get(&id) else {
            return Vec::new();
        };
        let kept = kept(&st, live, &[]);
        let items = live.t.items.iter().filter(|i| kept.contains(&i.seq));
        items.map(|i| i.plan.src.clone()).collect()
    }

    #[must_use]
    pub fn move_up(&self, id: TransferId) -> bool {
        self.reorder(|s| s.move_up(id))
    }

    #[must_use]
    pub fn move_down(&self, id: TransferId) -> bool {
        self.reorder(|s| s.move_down(id))
    }

    #[must_use]
    pub fn move_to_top(&self, id: TransferId) -> bool {
        self.reorder(|s| s.move_to_top(id))
    }

    fn reorder(&self, f: impl FnOnce(&mut Scheduler) -> bool) -> bool {
        let mut st = self.inner.lock();
        if !f(&mut st.sched) {
            return false;
        }
        self.inner.renumber(&mut st);
        self.inner.pump(&mut st);
        true
    }

    pub fn answer(
        &self,
        id: TransferId,
        item: u32,
        choice: ConflictChoice,
        apply_to_all: bool,
    ) -> Result<()> {
        let mut st = self.inner.lock();
        self.inner.answer_locked(&mut st, id, item, choice, apply_to_all)
    }

    pub fn bridge_available(&self, up: bool) {
        let mut st = self.inner.lock();
        st.bridge_up = up;
        self.inner.apply_gates(&mut st);
        self.inner.pump(&mut st);
    }

    pub fn network_available(&self, up: bool) {
        let mut st = self.inner.lock();
        st.network_up = up;
        for live in st.live.values_mut() {
            live.waits = 0;
        }
        self.inner.apply_gates(&mut st);
        self.inner.pump(&mut st);
    }

    pub fn server_connected(&self, location: &str) {
        let mut st = self.inner.lock();
        let waiting: Vec<TransferId> = st
            .live
            .values()
            .filter(|l| {
                matches!(
                    l.t.state,
                    TransferState::Waiting(WaitReason::Bridge | WaitReason::Network)
                )
            })
            .filter(|l| l.locations.contains(location) && Inner::blocked_reason(&st, l).is_none())
            .map(|l| l.t.id)
            .collect();
        for id in waiting {
            if let Err(e) = self.inner.leave_wait(&mut st, id) {
                log::debug!("go on with {id}: {e}");
            }
        }
        self.inner.pump(&mut st);
    }

    pub fn volume_present(&self, location: &str, present: bool) {
        let mut st = self.inner.lock();
        if present {
            st.volumes_gone.remove(location);
        } else {
            st.volumes_gone.insert(location.to_owned());
        }
        self.inner.apply_gates(&mut st);
        self.inner.pump(&mut st);
    }

    pub fn set_limits(&self, local: usize, remote: usize) {
        let mut st = self.inner.lock();
        st.sched.set_limits(local, remote);
        self.inner.pump(&mut st);
    }

    #[must_use]
    pub fn limit_for(&self, location: &str) -> usize {
        self.inner.lock().sched.limit_for(location)
    }

    pub fn keep_history_for(&self, days: u32) {
        self.inner.retention_days.store(days, Ordering::Relaxed);
    }

    pub fn set_remote_limit(&self, location: &str, limit: usize) {
        let mut st = self.inner.lock();
        st.sched.set_remote_limit(location, limit);
        self.inner.pump(&mut st);
    }

    pub fn tell_changed(&self, id: TransferId) {
        self.inner.emit(TransferEvent::Changed(id));
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.inner.lock().busy
    }

    #[must_use]
    pub fn pending_summary(&self) -> usize {
        self.inner
            .lock()
            .live
            .values()
            .filter(|l| !l.t.state.is_finished())
            .count()
    }

    pub fn forget(&self, id: TransferId) -> Result<()> {
        let mut st = self.inner.lock();
        let state = st.live.get(&id).ok_or_else(|| not_found(id))?.t.state;
        if !state.is_finished() {
            return Err(bad_state("forget", state));
        }
        st.live.remove(&id);
        self.inner.send(Write::Delete(id));
        self.inner.emit(TransferEvent::Changed(id));
        Ok(())
    }

    pub async fn purge_history(&self) -> Result<usize> {
        let store = self.inner.store.clone();
        let (now, days) = (self.inner.deps.clock.now_ms(), self.inner.retention_days());
        self.flush().await;
        let n = blocking(move || store.purge_history(now, days)).await?;
        let cutoff = now.saturating_sub(i64::from(days).saturating_mul(86_400_000));
        let mut st = self.inner.lock();
        st.live
            .retain(|_, l| !(l.t.state.is_finished() && l.t.finished_ms.unwrap_or(l.t.created_ms) < cutoff));
        Ok(n)
    }

    pub fn halt(&self) {
        let mut st = self.inner.lock();
        st.halted = true;
        for live in st.live.values() {
            for running in live.running.values().filter(|r| !r.committed) {
                running.task.abort();
            }
        }
    }

    pub async fn flush(&self) {
        self.inner.flush().await;
    }
}

pub struct Reading {
    inner: Arc<Inner>,
    key: u64,
}

crate::opaque_debug!(Reading);

impl Reading {
    #[allow(clippy::significant_drop_tightening)]
    pub fn hand_over(&self) {
        let mut st = self.inner.lock();
        st.reading.remove(&self.key);
        self.inner.gate_those_behind_copies(&mut st);
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        if let Some((_, sources)) = st.reading.remove(&self.key) {
            self.inner.keep(&mut st, &Files::of(&sources));
        }
    }
}

#[allow(clippy::significant_drop_tightening)]
impl Inner {
    fn archives_of<'a>(&self, sources: impl IntoIterator<Item = &'a Uri>) -> Vec<Uri> {
        let locations: HashSet<&str> = sources.into_iter().map(|uri| uri.location.as_str()).collect();
        let opener = self.deps.archives.iter();
        let sources = opener.flat_map(|opener| locations.iter().filter_map(|l| opener.source(l)));
        sources
            .flat_map(|source| source.files().cloned().collect::<Vec<_>>())
            .collect()
    }

    fn keep(self: &Arc<Self>, st: &mut State, files: &Files<'_>) {
        for live in st.live.values_mut() {
            if !deletes_for_good(&live.t) || live.t.state.is_finished() {
                continue;
            }
            let kept: HashSet<u32> = live
                .t
                .items
                .iter()
                .filter(|i| i.state == ItemState::Pending && files.touch(&i.plan.src))
                .map(|i| i.seq)
                .collect();
            for seq in &kept {
                live.t.set_item_state(*seq, ItemState::Failed);
                if let Some(item) = live.t.items.get_mut(*seq as usize) {
                    item.error = Some(Error::kind(ErrorKind::NotCopied).to_string());
                }
                self.write_item(live, *seq);
            }
            if !kept.is_empty() {
                st.sched.drop_pending(live.t.id, |seq| !kept.contains(&seq));
                self.emit(TransferEvent::Changed(live.t.id));
            }
        }
        self.gate_those_behind_copies(st);
    }

    fn keep_what_lost_its_copy(self: &Arc<Self>, st: &mut State, waited: Vec<TransferId>) {
        for id in waited {
            let lost = st.live.get(&id).filter(|l| !waits_for_a_copy(st, l));
            let left: Vec<Uri> = lost
                .iter()
                .flat_map(|l| l.t.items.iter().map(|i| i.plan.src.clone()))
                .collect();
            self.keep(st, &Files::of(&left));
        }
    }

    fn let_deletes_go(self: &Arc<Self>, st: &mut State, id: TransferId) {
        let Some(live) = st.live.get(&id) else {
            return;
        };
        let left: Vec<Uri> = not_copied(&live.t).into_iter().cloned().collect();
        self.keep(st, &Files::of(&left));
    }

    async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        if self.writer.send(Cmd::Flush(tx)).is_ok() {
            rx.await.ok();
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn emit(&self, e: TransferEvent) {
        self.events.send(e).ok();
    }

    fn send(&self, w: Write) {
        self.writer.send(Cmd::Write(Box::new(w))).ok();
    }

    fn write_summary(&self, live: &Live) {
        self.send(Write::Summary(Box::new(live.summary())));
    }

    fn retention_days(&self) -> u32 {
        self.retention_days.load(Ordering::Relaxed)
    }

    fn next_rev(&self) -> u64 {
        self.rev.fetch_add(1, Ordering::AcqRel).saturating_add(1)
    }

    fn write_item(&self, live: &mut Live, seq: u32) {
        if let Some(item) = live.t.items.get(seq as usize) {
            self.send(Write::Item(live.t.id, Box::new(item.clone())));
        }
        if let Some(rev) = live.revs.get_mut(seq as usize) {
            *rev = self.next_rev();
        }
    }

    fn refresh_busy(&self, st: &mut State) {
        let busy = st
            .live
            .values()
            .any(|l| matches!(l.t.state, TransferState::Queued | TransferState::Running));
        if busy != st.busy {
            st.busy = busy;
            self.emit(TransferEvent::Busy(busy));
        }
    }

    fn live_mut(st: &mut State, id: TransferId) -> Result<&mut Live> {
        st.live.get_mut(&id).ok_or_else(|| not_found(id))
    }

    fn register(&self, st: &mut State, t: Transfer) {
        let live = Live::new(t, self.next_rev());
        let op = live.t.kind;
        let queue = queue_among(st, &live.t);
        st.sched.add(live.t.id, &queue, live.pending_items(op));
        st.sched.reads_from(live.t.id, servers_read(&live, &queue));
        st.live.insert(live.t.id, live);
    }

    fn adopt(&self, st: &mut State, mut t: Transfer) {
        let id = t.id;
        if t.state.is_finished() {
            st.live.insert(id, Live::new(t, self.next_rev()));
            return;
        }
        let stale: Vec<u32> = t
            .items
            .iter()
            .filter(|i| i.state == ItemState::Running)
            .map(|i| i.seq)
            .collect();
        for seq in stale {
            t.set_item_state(seq, ItemState::Pending);
        }
        t.recount();
        t.state = TransferState::Paused;
        self.register(st, t);
        if let Some(live) = st.live.get_mut(&id) {
            let pending: Vec<u32> = live
                .t
                .items
                .iter()
                .filter(|i| i.state == ItemState::Pending)
                .map(|i| i.seq)
                .collect();
            for seq in pending {
                self.write_item(live, seq);
            }
            self.write_summary(live);
        }
        st.sched.set_runnable(id, false);
        self.emit(TransferEvent::Added(id));
    }

    fn set_state(&self, st: &mut State, id: TransferId, to: TransferState) -> Result<()> {
        let now = self.deps.clock.now_ms();
        let live = Self::live_mut(st, id)?;
        live.t.transition(to)?;
        if to.is_finished() {
            live.t.finished_ms = Some(now);
            live.rate.reset();
        }
        if let (TransferState::Completed | TransferState::Canceled, Some(packing)) =
            (to, &mut live.t.options.packing)
        {
            packing.password = None;
        }
        self.write_summary(live);
        st.sched.set_runnable(id, to.is_runnable());
        if to.is_finished() {
            st.throttle.forget(id);
            st.sched.remove(id);
        }
        self.emit(TransferEvent::Changed(id));
        self.refresh_busy(st);
        Ok(())
    }

    fn suspend(&self, st: &mut State, id: TransferId, to: TransferState) -> Result<()> {
        let live = st.live.get_mut(&id).ok_or_else(|| not_found(id))?;
        let op = live.t.kind;
        if let Some(h) = live.finalizer.take() {
            h.abort();
        }
        let mut running: Vec<(u32, AbortHandle)> = Vec::new();
        live.running.retain(|seq, r| {
            r.committed || {
                running.push((*seq, r.task.abort_handle()));
                false
            }
        });
        let mut requeue = Vec::new();
        for (seq, handle) in running {
            handle.abort();
            live.t.set_item_state(seq, ItemState::Pending);
            self.write_item(live, seq);
            let kind = live.t.kind_of(seq);
            requeue.push((seq, is_barrier(op, kind, live.t.options.trash)));
            st.sched.item_finished(ItemRef { transfer: id, seq });
        }
        live.rate.reset();
        if let TransferState::Waiting(WaitReason::Bridge | WaitReason::Network) = to {
            live.was_cut_off = true;
        }
        st.sched.requeue(id, requeue);
        self.set_state(st, id, to)
    }

    fn resume_locked(self: &Arc<Self>, st: &mut State, id: TransferId) -> Result<()> {
        let live = st.live.get_mut(&id).ok_or_else(|| not_found(id))?;
        let state = live.t.state;
        if !matches!(state, TransferState::Paused | TransferState::Waiting(_)) {
            return Err(bad_state("resume", state));
        }
        let op = live.t.kind;
        let reopened: Vec<u32> = live
            .t
            .items
            .iter()
            .filter(|i| i.state == ItemState::NeedsAnswer)
            .map(|i| i.seq)
            .collect();
        for seq in &reopened {
            live.t.set_item_state(*seq, ItemState::Pending);
            self.write_item(live, *seq);
        }
        let again: Vec<(u32, bool)> = reopened
            .iter()
            .map(|s| {
                let kind = live.t.kind_of(*s);
                (*s, is_barrier(op, kind, live.t.options.trash))
            })
            .collect();
        st.sched.requeue(id, again);
        self.set_state(st, id, TransferState::Queued)?;
        self.apply_gates(st);
        self.pump(st);
        self.maybe_finish(st, id);
        Ok(())
    }

    fn cancel_locked(self: &Arc<Self>, st: &mut State, id: TransferId) -> Result<()> {
        let live = st.live.get_mut(&id).ok_or_else(|| not_found(id))?;
        if live.t.state.is_finished() {
            return Err(bad_state("cancel", live.t.state));
        }
        if let Some(h) = live.finalizer.take() {
            h.abort();
        }
        let left_over = |i: &&TransferItem| i.temp_name.is_some() && i.state != ItemState::Done;
        let sizes = live.t.items.iter().filter(left_over).filter_map(|i| i.plan.size);
        let clearing = cleared_from(&self.cfg.room, &live.t.dest, sizes.sum());
        let running: Vec<(u32, Running)> = live.running.drain().collect();
        let mut stopped = Vec::with_capacity(running.len());
        live.item_bytes.clear();
        for (seq, r) in running {
            r.task.abort();
            stopped.push(r.task);
            live.t.set_item_state(seq, ItemState::Pending);
            self.write_item(live, seq);
            st.sched.item_finished(ItemRef { transfer: id, seq });
        }
        let leftovers: Vec<TransferItem> = live.t.items.iter().filter(left_over).cloned().collect();
        let op = live.t.kind;
        self.set_state(st, id, TransferState::Canceled)?;
        self.emit(TransferEvent::Finished(id));
        self.let_deletes_go(st, id);
        let inner = Arc::clone(self);
        self.rt.spawn(async move {
            inner.remove_leftovers(op, stopped, leftovers).await;
            drop(clearing);
        });
        Ok(())
    }

    async fn remove_leftovers(
        &self,
        op: OperationKind,
        stopped: Vec<JoinHandle<()>>,
        items: Vec<TransferItem>,
    ) {
        for task in stopped {
            task.await.ok();
        }
        if op == OperationKind::Delete {
            return;
        }
        for item in items {
            let part = item
                .temp_name
                .and_then(|name| exec::part_of(&item.plan.dst, &name));
            if let Some(part) = part {
                self.clean_up(part).await;
            }
        }
    }

    async fn clean_up(&self, part: Uri) {
        self.server_copies.ended(&part).await;
        let removed = match self.deps.resolver.provider(&part.location) {
            Ok(dst) => exec::remove_part(&*dst, &part).await,
            Err(_) => false,
        };
        if let (false, Some(leftovers)) = (removed, &self.deps.leftovers) {
            leftovers.keep(part).await;
        }
    }

    fn renew_temp_name(&self, pick: ItemRef) {
        let mut st = self.lock();
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return;
        };
        if let Some(item) = live.t.items.get_mut(pick.seq as usize).filter(|i| !i.placed) {
            let name = item.plan.dst.name().unwrap_or(b"item");
            item.temp_name = Some(exec::own_temp_name(name));
        }
    }

    fn retry_locked(self: &Arc<Self>, st: &mut State, id: TransferId, agreed: &[Uri]) -> Result<()> {
        let kept = st.live.get(&id).map(|l| kept(st, l, agreed)).unwrap_or_default();
        let live = Self::live_mut(st, id)?;
        if live.t.state != TransferState::Failed {
            return Err(bad_state("retry", live.t.state));
        }
        let failed: Vec<u32> = live
            .t
            .items
            .iter()
            .filter(|i| i.state == ItemState::Failed && i.plan.failure.is_none() && !kept.contains(&i.seq))
            .map(|i| i.seq)
            .collect();
        for seq in failed {
            live.t.set_item_state(seq, ItemState::Pending);
            if let Some(item) = live.t.items.get_mut(seq as usize) {
                item.attempts = 0;
                item.error = None;
                item.unreadable = None;
            }
            self.write_item(live, seq);
        }
        live.t.error = None;
        live.t.finished_ms = None;
        let pending = live.pending_items(live.t.kind);
        let (queue, reads) = st
            .live
            .get(&id)
            .map(|l| {
                let queue = queue_among(st, &l.t);
                let reads = servers_read(l, &queue);
                (queue, reads)
            })
            .unwrap_or_default();
        self.set_state(st, id, TransferState::Queued)?;
        st.sched.add(id, &queue, pending);
        st.sched.reads_from(id, reads);
        self.apply_gates(st);
        self.pump(st);
        self.maybe_finish(st, id);
        Ok(())
    }

    fn blocked_reason(st: &State, live: &Live) -> Option<WaitReason> {
        let remote = live.locations.iter().any(|l| is_bridge_location(l));
        if remote && !st.bridge_up {
            return Some(WaitReason::Bridge);
        }
        if remote && !st.network_up {
            return Some(WaitReason::Network);
        }
        if live.locations.iter().any(|l| st.volumes_gone.contains(l)) {
            return Some(WaitReason::Volume);
        }
        waits_for_a_copy(st, live).then_some(WaitReason::Copying)
    }

    fn apply_gates(self: &Arc<Self>, st: &mut State) {
        self.gate(st, |_| true);
    }

    fn gate_those_behind_copies(self: &Arc<Self>, st: &mut State) {
        self.gate(st, lets_copies_go_first);
    }

    fn gate(self: &Arc<Self>, st: &mut State, which: impl Fn(&Transfer) -> bool) {
        let decisions: Vec<(TransferId, TransferState, Option<WaitReason>)> = st
            .live
            .values()
            .filter(|l| which(&l.t))
            .map(|l| (l.t.id, l.t.state, Self::blocked_reason(st, l)))
            .collect();
        for (id, state, blocked) in decisions {
            if st.live.get(&id).map(|l| l.t.state) != Some(state) {
                continue;
            }
            let outcome = match (state, blocked) {
                (s, Some(r)) if s.is_runnable() => self.suspend(st, id, TransferState::Waiting(r)),
                (TransferState::Waiting(cur), Some(r)) if cur != r && cur != WaitReason::Question => {
                    self.set_state(st, id, TransferState::Waiting(r))
                }
                (TransferState::Waiting(_), None) => self.leave_wait(st, id),
                _ => Ok(()),
            };
            if let Err(e) = outcome {
                log::debug!("gate for transfer {id}: {e}");
            }
        }
        self.pump(st);
    }

    fn leave_wait(self: &Arc<Self>, st: &mut State, id: TransferId) -> Result<()> {
        let asking = st.live.get(&id).is_some_and(|l| l.t.questions().next().is_some());
        let to = if asking {
            TransferState::Waiting(WaitReason::Question)
        } else {
            TransferState::Queued
        };
        if st.live.get(&id).is_some_and(|l| l.t.state != to) {
            self.set_state(st, id, to)?;
        }
        self.maybe_finish(st, id);
        Ok(())
    }

    fn renumber(&self, st: &mut State) {
        let order = st.sched.order();
        let mut slots: Vec<i64> = order
            .iter()
            .filter_map(|id| st.live.get(id).map(|l| l.t.position))
            .collect();
        slots.sort_unstable();
        for (id, pos) in order.iter().zip(slots) {
            if let Some(live) = st.live.get_mut(id) {
                live.t.position = pos;
                self.write_summary(live);
                self.emit(TransferEvent::Changed(*id));
            }
        }
    }

    fn pump(self: &Arc<Self>, st: &mut State) {
        if st.halted {
            return;
        }
        for pick in st.sched.start_runnable() {
            if st.live.get(&pick.transfer).map(|l| l.t.state) == Some(TransferState::Queued) {
                if let Err(e) = self.set_state(st, pick.transfer, TransferState::Running) {
                    log::debug!("cannot start: {e}");
                }
            }
            let Some(live) = st.live.get_mut(&pick.transfer) else {
                st.sched.item_finished(pick);
                continue;
            };
            live.t.set_item_state(pick.seq, ItemState::Running);
            self.write_item(live, pick.seq);
            let running = live
                .t
                .items
                .get(pick.seq as usize)
                .and_then(|item| runs_in(&self.cfg.room, &live.t, &item.plan));
            let inner = Arc::clone(self);
            let handle = self.rt.spawn(async move {
                run_item_task(inner, pick).await;
                drop(running);
            });
            live.running.insert(
                pick.seq,
                Running {
                    task: handle,
                    committed: false,
                },
            );
        }
    }

    fn maybe_finish(self: &Arc<Self>, st: &mut State, id: TransferId) {
        let Some(live) = st.live.get_mut(&id) else {
            return;
        };
        let open = matches!(
            live.t.state,
            TransferState::Queued | TransferState::Running | TransferState::Waiting(WaitReason::Question)
        );
        let settled = live.t.items_done.saturating_add(live.t.items_failed) == live.t.items_total;
        if !open || !settled || !live.running.is_empty() || live.finalizer.is_some() {
            return;
        }
        if live.t.kind == OperationKind::Move {
            let dirs = moved_dirs(&live.t);
            if !dirs.is_empty() {
                let inner = Arc::clone(self);
                let handle = self.rt.spawn(async move {
                    inner.remove_moved_dirs(dirs).await;
                    let mut st = inner.lock();
                    inner.complete(&mut st, id);
                });
                live.finalizer = Some(handle.abort_handle());
                return;
            }
        }
        self.complete(st, id);
    }

    async fn remove_moved_dirs(&self, mut dirs: Vec<MovedDir>) {
        dirs.sort_by_key(|d| std::cmp::Reverse(d.src.path.depth()));
        for dir in dirs {
            let Ok(p) = self.deps.resolver.provider(&dir.src.location) else {
                continue;
            };
            let removed = if dir.is_link {
                p.remove_file(&dir.src.path).await
            } else {
                p.remove_dir(&dir.src.path).await
            };
            match removed {
                Ok(()) => {
                    if let Some(moves) = &self.deps.moves {
                        moves.moved(&dir.src, &dir.dst);
                    }
                }
                Err(e) => log::debug!("source folder stays: {e}"),
            }
        }
    }

    fn complete(self: &Arc<Self>, st: &mut State, id: TransferId) {
        let Some(live) = st.live.get_mut(&id) else {
            return;
        };
        live.finalizer = None;
        if matches!(live.t.kind, OperationKind::Copy | OperationKind::Move) {
            for seq in live.t.folders_with_every_file_skipped() {
                live.t.set_item_state(seq, ItemState::Skipped);
                self.write_item(live, seq);
            }
        }
        let failed = live.t.items_failed;
        live.t.error = (failed > 0).then(|| format!("{failed} items failed"));
        let to = if failed > 0 {
            TransferState::Failed
        } else {
            TransferState::Completed
        };
        if live.t.state != TransferState::Running {
            if let Err(e) = self.set_state(st, id, TransferState::Running) {
                log::debug!("complete: {e}");
                return;
            }
        }
        if let Err(e) = self.set_state(st, id, to) {
            log::debug!("complete: {e}");
            return;
        }
        self.emit(TransferEvent::Finished(id));
        self.let_deletes_go(st, id);
    }

    fn on_progress(&self, id: TransferId, seq: u32, done: u64) {
        let now = self.deps.clock.monotonic_ms();
        let mut st = self.lock();
        let due = st.throttle.due(id, now);
        let Some(live) = st.live.get_mut(&id).filter(|l| l.running.contains_key(&seq)) else {
            return;
        };
        live.item_bytes.insert(seq, done);
        let summary = live.summary();
        live.rate.sample(now, summary.bytes_done);
        if now.saturating_sub(live.last_event_ms) >= self.cfg.progress_event_interval_ms {
            live.last_event_ms = now;
            self.emit(TransferEvent::Progress {
                id,
                bytes_done: summary.bytes_done,
                rate: live.rate.rate(),
                eta_secs: live
                    .rate
                    .eta_secs(summary.bytes_total.saturating_sub(summary.bytes_done)),
            });
        }
        if due {
            self.send(Write::Summary(Box::new(summary)));
        }
    }

    fn release(st: &mut State, pick: ItemRef) -> bool {
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return false;
        };
        if !live.is_current(pick.seq) {
            return false;
        }
        live.running.remove(&pick.seq);
        live.item_bytes.remove(&pick.seq);
        st.sched.item_finished(pick);
        true
    }

    fn commit(&self, pick: ItemRef, on: bool) -> bool {
        let mut st = self.lock();
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return false;
        };
        if !live.is_current(pick.seq) {
            return false;
        }
        if let Some(r) = live.running.get_mut(&pick.seq) {
            r.committed = on;
        }
        true
    }

    fn step_aside(self: &Arc<Self>, pick: ItemRef, on: bool) {
        let mut st = self.lock();
        let live = st.live.get(&pick.transfer);
        if live.is_some_and(|l| l.is_current(pick.seq)) {
            st.sched.step_aside(pick, on);
            self.pump(&mut st);
        }
    }

    fn settle(self: &Arc<Self>, pick: ItemRef, state: ItemState, error: Option<String>) {
        let mut st = self.lock();
        if !Self::release(&mut st, pick) {
            return;
        }
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return;
        };
        live.t.set_item_state(pick.seq, state);
        if let Some(item) = live.t.items.get_mut(pick.seq as usize) {
            item.error = error;
            item.attempts = 0;
            if state == ItemState::Done {
                item.committed = item.size();
            }
        }
        if state == ItemState::Done {
            live.waits = 0;
        }
        self.write_item(live, pick.seq);
        let not_moved_yet = live.t.kind == OperationKind::Move
            && live
                .t
                .items
                .get(pick.seq as usize)
                .is_some_and(|item| item.plan.kind == Kind::Dir || item.plan.keep_source);
        if state == ItemState::Done && !not_moved_yet {
            self.report_move(live, pick.seq);
        }
        if state == ItemState::Skipped && live.t.kind_of(pick.seq) == Kind::Dir {
            self.settle_subtree(&mut st, pick, ItemState::Skipped);
        }
        self.after_settle(&mut st, pick.transfer);
    }

    fn report_move(&self, live: &Live, seq: u32) {
        let (Some(moves), Some(item)) = (&self.deps.moves, live.t.items.get(seq as usize)) else {
            return;
        };
        match live.t.kind {
            OperationKind::Move => moves.moved(&item.plan.src, &item.plan.dst),
            OperationKind::Delete => moves.deleted(&item.plan.src),
            _ => {}
        }
    }

    fn after_settle(self: &Arc<Self>, st: &mut State, id: TransferId) {
        if let Some(live) = st.live.get(&id) {
            self.emit(TransferEvent::Changed(id));
            let summary = live.summary();
            if st.throttle.due(id, self.deps.clock.monotonic_ms()) {
                self.send(Write::Summary(Box::new(summary)));
            }
        }
        self.maybe_finish(st, id);
        self.pump(st);
    }

    fn settle_subtree(&self, st: &mut State, pick: ItemRef, to: ItemState) {
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return;
        };
        let Some(root_item) = live.t.items.get(pick.seq as usize) else {
            return;
        };
        if root_item.plan.kind == Kind::File {
            return;
        }
        let root = root_item.plan.src.clone();
        let by_place = matches!(live.t.kind, OperationKind::Copy | OperationKind::Move);
        let place = pick.seq as usize..live.t.subtree_end(pick.seq as usize);
        let inside: Vec<u32> = live
            .t
            .items
            .iter()
            .filter(|i| {
                if by_place {
                    place.contains(&(i.seq as usize))
                } else {
                    i.seq != pick.seq && i.plan.src.is_inside(&root)
                }
            })
            .filter(|i| matches!(i.state, ItemState::Pending | ItemState::NeedsAnswer))
            .map(|i| i.seq)
            .collect();
        for seq in &inside {
            live.t.set_item_state(*seq, to);
            self.write_item(live, *seq);
        }
        if inside.is_empty() {
            return;
        }
        let gone: HashSet<u32> = inside.into_iter().collect();
        st.sched.drop_pending(pick.transfer, |s| !gone.contains(&s));
    }

    fn subtree_done(self: &Arc<Self>, pick: ItemRef) {
        let mut st = self.lock();
        if !Self::release(&mut st, pick) {
            return;
        }
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return;
        };
        live.t.set_item_state(pick.seq, ItemState::Done);
        self.write_item(live, pick.seq);
        self.report_move(live, pick.seq);
        self.settle_subtree(&mut st, pick, ItemState::Done);
        self.after_settle(&mut st, pick.transfer);
    }

    fn unpacked(self: &Arc<Self>, pick: ItemRef, contents: Vec<PlanItem>) {
        let mut st = self.lock();
        if !Self::release(&mut st, pick) {
            return;
        }
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return;
        };
        live.waits = 0;
        live.t.set_item_state(pick.seq, ItemState::Done);
        let added = live.t.append(contents).to_vec();
        live.revs.resize(live.t.items.len(), 0);
        for seq in added.iter().map(|i| i.seq).chain([pick.seq]) {
            live.revs.put(seq as usize, self.next_rev());
        }
        let pending = live.pending_items(live.t.kind);
        if let Some(folder) = live.t.items.get(pick.seq as usize) {
            self.send(Write::Unpacked(pick.transfer, Box::new(folder.clone()), added));
        }
        st.sched.requeue(pick.transfer, pending);
        self.after_settle(&mut st, pick.transfer);
    }

    fn ask(self: &Arc<Self>, pick: ItemRef, conflict: Conflict) {
        let mut st = self.lock();
        if !Self::release(&mut st, pick) {
            return;
        }
        let id = pick.transfer;
        let Some(live) = st.live.get_mut(&id) else {
            return;
        };
        live.t.set_item_state(pick.seq, ItemState::NeedsAnswer);
        if let Some(item) = live.t.items.get_mut(pick.seq as usize) {
            item.plan.conflict = Some(conflict);
        }
        self.write_item(live, pick.seq);
        if live.t.state != TransferState::Waiting(WaitReason::Question) {
            let to = TransferState::Waiting(WaitReason::Question);
            if let Err(e) = self.set_state(&mut st, id, to) {
                log::debug!("question: {e}");
            }
        }
        self.emit(TransferEvent::NeedsAnswer { id, item: pick.seq });
        self.pump(&mut st);
    }

    fn rebase(&self, pick: ItemRef, job: &mut ItemJob, new_dst: &Uri) -> bool {
        let mut st = self.lock();
        let Some(live) = st.live.get_mut(&pick.transfer).filter(|l| l.is_current(pick.seq)) else {
            return false;
        };
        let op = live.t.kind;
        let Some(old) = live
            .t
            .items
            .get(pick.seq as usize)
            .map(|item| item.plan.dst.clone())
        else {
            return false;
        };
        let below = pick.seq as usize..live.t.subtree_end(pick.seq as usize);
        let mut touched = vec![pick.seq];
        for item in &mut live.t.items {
            if item.seq == pick.seq {
                item.plan.dst = new_dst.clone();
                item.plan.resolution = None;
                item.plan.conflict = None;
                item.temp_name = Some(temp_name(op, new_dst.name().unwrap_or(b"item"), pick));
                job.plan = item.plan.clone();
                job.temp_name = item.temp_name.clone().unwrap_or_default();
                job.fresh = true;
            } else if item.state == ItemState::Pending && below.contains(&(item.seq as usize)) {
                let rel = item.plan.dst.path.strip_prefix(&old.path).unwrap_or_default();
                item.plan.dst = Uri::new(new_dst.location.clone(), new_dst.path.join_path(&rel));
                touched.push(item.seq);
            }
        }
        for seq in touched {
            self.write_item(live, seq);
        }
        true
    }

    fn on_result(
        self: &Arc<Self>,
        pick: ItemRef,
        job: &mut ItemJob,
        res: Result<Outcome>,
        attempt: u32,
    ) -> Next {
        match res {
            Ok(Outcome::Done) => self.settle(pick, ItemState::Done, None),
            Ok(Outcome::Skipped) => self.settle(pick, ItemState::Skipped, None),
            Ok(Outcome::Subtree) => self.subtree_done(pick),
            Ok(Outcome::Unpacked(contents)) => self.unpacked(pick, contents),
            Ok(Outcome::Ask(c)) => self.ask(pick, c),
            Ok(Outcome::KeepBoth(uri)) => {
                if self.rebase(pick, job, &uri) {
                    return Next::Rerun;
                }
            }
            Err(e) if self.commit(pick, false) => return self.on_error(pick, e, attempt),
            Err(_) => {}
        }
        Next::Stop
    }

    fn on_error(self: &Arc<Self>, pick: ItemRef, e: Error, attempt: u32) -> Next {
        if !e.kind.is_transient() {
            return Next::Fail(e);
        }
        if attempt < self.cfg.max_retries {
            let backoff = self.cfg.backoff_base.saturating_mul(2u32.pow(attempt));
            let hint = Duration::from_millis(e.retry_after_ms.unwrap_or(0));
            self.note_attempt(pick, attempt.saturating_add(1));
            return Next::Retry(backoff.max(hint));
        }
        match wait_reason_for(e.kind) {
            Some(reason) => {
                let mut st = self.lock();
                if !st
                    .live
                    .get(&pick.transfer)
                    .is_some_and(|l| l.is_current(pick.seq))
                {
                    return Next::Stop;
                }
                match self.suspend(&mut st, pick.transfer, TransferState::Waiting(reason)) {
                    Ok(()) => self.try_again_later(&mut st, pick.transfer, reason),
                    Err(err) => log::debug!("cannot wait: {err}"),
                }
                self.pump(&mut st);
                Next::Stop
            }
            None => Next::Fail(e),
        }
    }

    fn try_again_later(self: &Arc<Self>, st: &mut State, id: TransferId, reason: WaitReason) {
        let Some(live) = st.live.get_mut(&id) else {
            return;
        };
        let delay = self.cfg.wait_delay(live.waits);
        live.waits = live.waits.saturating_add(1);
        live.round = live.round.wrapping_add(1);
        let round = live.round;
        let me = Arc::downgrade(self);
        self.rt.spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(me) = me.upgrade() {
                me.wait_over(id, reason, round);
            }
        });
    }

    fn wait_over(self: &Arc<Self>, id: TransferId, reason: WaitReason, round: u32) {
        let mut st = self.lock();
        let due = st.live.get(&id).is_some_and(|live| {
            live.round == round
                && live.t.state == TransferState::Waiting(reason)
                && Self::blocked_reason(&st, live).is_none()
        });
        if !due {
            return;
        }
        if let Err(e) = self.leave_wait(&mut st, id) {
            log::debug!("try again {id}: {e}");
        }
        self.pump(&mut st);
    }

    fn asks_whether_the_server_answers(&self, pick: ItemRef, e: &Error, attempt: u32) -> bool {
        let waited = || self.lock().live.get(&pick.transfer).is_some_and(|l| l.waits > 0);
        e.kind == ErrorKind::TimedOut && (attempt >= self.cfg.max_retries || waited())
    }

    fn note_attempt(&self, pick: ItemRef, attempts: u32) {
        let mut st = self.lock();
        if let Some(live) = st.live.get_mut(&pick.transfer) {
            if let Some(item) = live.t.items.get_mut(pick.seq as usize) {
                item.attempts = attempts;
            }
            self.write_item(live, pick.seq);
        }
    }

    fn answer_locked(
        self: &Arc<Self>,
        st: &mut State,
        id: TransferId,
        seq: u32,
        choice: ConflictChoice,
        apply_to_all: bool,
    ) -> Result<()> {
        let live = Self::live_mut(st, id)?;
        if live.t.state.is_finished() {
            return Err(bad_state("answer", live.t.state));
        }
        let item = live
            .t
            .items
            .get(seq as usize)
            .filter(|i| i.state == ItemState::NeedsAnswer)
            .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "no open question"))?;
        let about_folders = item
            .plan
            .conflict
            .as_ref()
            .is_some_and(|c| ConflictType::of(c) == ConflictType::FolderOnFolder);
        let allowed = |i: &TransferItem| {
            i.plan
                .conflict
                .as_ref()
                .is_some_and(|c| c.choices.contains(&choice))
        };
        if !allowed(item) {
            return Err(Error::new(
                ErrorKind::InvalidArgument,
                "that answer does not apply to this conflict",
            ));
        }
        let targets = if apply_to_all {
            live.t.options.resolve_all = Some(choice);
            live.t.options.merge_folders = !about_folders;
            live.t
                .items
                .iter()
                .filter(|i| i.state == ItemState::NeedsAnswer && allowed(i))
                .map(|i| i.seq)
                .collect()
        } else {
            vec![seq]
        };
        for s in targets {
            self.apply_answer(st, id, s, choice);
        }
        let live = Self::live_mut(st, id)?;
        let waiting = live.t.state == TransferState::Waiting(WaitReason::Question);
        if waiting && live.t.questions().next().is_none() {
            self.set_state(st, id, TransferState::Queued)?;
        }
        if let Some(live) = st.live.get(&id) {
            self.write_summary(live);
        }
        self.apply_gates(st);
        self.maybe_finish(st, id);
        self.pump(st);
        Ok(())
    }

    fn apply_answer(&self, st: &mut State, id: TransferId, seq: u32, choice: ConflictChoice) {
        let Some(live) = st.live.get_mut(&id) else {
            return;
        };
        let op = live.t.kind;
        if let Some(item) = live.t.items.get_mut(seq as usize) {
            item.plan.resolution = Some(choice);
        }
        if choice == ConflictChoice::Skip {
            live.t.set_item_state(seq, ItemState::Skipped);
            self.write_item(live, seq);
            if live.t.kind_of(seq) == Kind::Dir {
                self.settle_subtree(st, ItemRef { transfer: id, seq }, ItemState::Skipped);
            }
            return;
        }
        live.t.set_item_state(seq, ItemState::Pending);
        self.write_item(live, seq);
        let barrier = is_barrier(op, live.t.kind_of(seq), live.t.options.trash);
        st.sched.requeue(id, [(seq, barrier)]);
    }

    fn mark_placed(&self, pick: ItemRef, source_mtime_ms: Option<i64>) {
        let mut st = self.lock();
        let Some(live) = st.live.get_mut(&pick.transfer).filter(|l| l.is_current(pick.seq)) else {
            return;
        };
        if let Some(item) = live.t.items.get_mut(pick.seq as usize) {
            item.placed = true;
            item.plan.mtime_ms = source_mtime_ms;
        }
        self.write_item(live, pick.seq);
    }

    fn mark_checked(&self, pick: ItemRef, check: Option<Check>) {
        let mut st = self.lock();
        let live = st.live.get_mut(&pick.transfer).filter(|l| l.is_current(pick.seq));
        if let Some(item) = live.and_then(|l| l.t.items.get_mut(pick.seq as usize)) {
            item.check = check;
        }
    }

    fn note_unreadable(&self, pick: ItemRef, e: &Error) {
        let mut st = self.lock();
        let Some(live) = st.live.get_mut(&pick.transfer) else {
            return;
        };
        let options = &live.t.options;
        let chosen = options.packing.iter().flat_map(|p| &p.sources);
        let chosen = chosen.chain(options.archive.iter().flat_map(|a| a.files()));
        let from_chosen = |uri: &&Uri| chosen.clone().any(|source| uri.is_inside(source));
        let unreadable = e.subject.as_ref().filter(from_chosen).cloned();
        if let Some(item) = live.t.items.get_mut(pick.seq as usize) {
            item.unreadable = unreadable;
        }
    }

    fn note_placed(&self, pick: ItemRef, job: &mut ItemJob) {
        let st = self.lock();
        let live = st.live.get(&pick.transfer);
        if let Some(item) = live.and_then(|l| l.t.items.get(pick.seq as usize)) {
            job.placed = item.placed;
            job.plan.mtime_ms = item.plan.mtime_ms;
        }
    }

    fn job_of(&self, pick: ItemRef) -> Option<(ItemJob, OperationKind, TransferOptions)> {
        let mut st = self.lock();
        let live = st.live.get_mut(&pick.transfer)?;
        let op = live.t.kind;
        let item = live.t.items.get_mut(pick.seq as usize)?;
        let fresh = item.temp_name.is_none();
        if fresh {
            let name = item.plan.dst.name().unwrap_or(b"item").to_vec();
            item.temp_name = Some(temp_name(op, &name, pick));
            self.write_item(live, pick.seq);
        }
        let item = live.t.items.get(pick.seq as usize)?;
        let next = live.t.items.get((pick.seq as usize).saturating_add(1));
        let job = ItemJob {
            plan: item.plan.clone(),
            temp_name: item.temp_name.clone().unwrap_or_default(),
            fresh,
            children_planned: next.is_some_and(|next| next.plan.src.is_inside(&item.plan.src)),
            placed: item.placed,
        };
        Some((job, op, live.t.options.clone()))
    }

    async fn wait_if_silent(
        &self,
        pick: ItemRef,
        job: &ItemJob,
        options: &TransferOptions,
        e: &mut Error,
        attempt: &mut u32,
    ) {
        if self.asks_whether_the_server_answers(pick, e, *attempt)
            && exec::a_server_is_silent(&*self.deps.resolver, options, job).await
        {
            e.kind = ErrorKind::NetworkUnreachable;
            *attempt = self.cfg.max_retries;
        }
    }

    async fn fail(self: &Arc<Self>, pick: ItemRef, op: OperationKind, job: &ItemJob, e: Error) {
        let size = job.plan.size.unwrap_or(0);
        let _clearing = cleared_from(&self.cfg.room, &job.plan.dst, size);
        if e.kind != ErrorKind::AlreadyExists && op != OperationKind::Delete {
            if let Some(part) = exec::part_of(&job.plan.dst, &job.temp_name) {
                self.clean_up(part).await;
            }
            self.renew_temp_name(pick);
        }
        self.note_unreadable(pick, &e);
        self.settle(pick, ItemState::Failed, Some(e.to_string()));
    }

    fn was_cut_off(&self, pick: ItemRef) -> bool {
        let st = self.lock();
        st.live.get(&pick.transfer).is_some_and(|l| l.was_cut_off)
    }

    async fn open_source(
        self: &Arc<Self>,
        pick: ItemRef,
        op: OperationKind,
        job: &ItemJob,
        options: &TransferOptions,
    ) -> bool {
        let (Some(archive), Some(opener)) = (&options.archive, &self.deps.archives) else {
            return true;
        };
        let location = &job.plan.src.location;
        if *location != archive.location {
            return true;
        }
        let Some(opening) = self
            .lock()
            .live
            .get(&pick.transfer)
            .map(|l| Arc::clone(&l.opening))
        else {
            return false;
        };
        let _turn = opening.lock().await;
        let engine = Engine {
            inner: Arc::clone(self),
        };
        let mut attempt = 0;
        while self.was_cut_off(pick) || !opener.is_open(archive) {
            let Err(mut e) = opener.reopen(&engine, archive).await else {
                if let Some(live) = self.lock().live.get_mut(&pick.transfer) {
                    live.was_cut_off = false;
                }
                return true;
            };
            self.wait_if_silent(pick, job, options, &mut e, &mut attempt)
                .await;
            match self.on_error(pick, e, attempt) {
                Next::Retry(delay) => tokio::time::sleep(delay).await,
                Next::Fail(e) => {
                    self.fail(pick, op, job, e).await;
                    return false;
                }
                Next::Rerun | Next::Stop => return false,
            }
            attempt = attempt.saturating_add(1);
        }
        true
    }

    async fn prepare(self: &Arc<Self>, pick: ItemRef) -> Option<Prepared> {
        let (job, op, options) = self.job_of(pick)?;
        if !self.open_source(pick, op, &job, &options).await {
            return None;
        }
        let plan = &job.plan;
        let providers = (
            self.deps.resolver.provider(&plan.src.location),
            self.deps.resolver.provider(&plan.dst.location),
        );
        let (src, dst) = match providers {
            (Ok(s), Ok(d)) => (s, d),
            (Err(e), _) | (_, Err(e)) => {
                self.settle(pick, ItemState::Failed, Some(e.to_string()));
                return None;
            }
        };
        let inner = Arc::clone(self);
        let progress: ProgressSink =
            Arc::new(move |done, _| inner.on_progress(pick.transfer, pick.seq, done));
        let inner = Arc::clone(self);
        let commit = Arc::new(move |on| inner.commit(pick, on));
        let inner = Arc::clone(self);
        let waiting = Arc::new(move |on| inner.step_aside(pick, on));
        let inner = Arc::clone(self);
        let mark_placed = Arc::new(move |mtime_ms| inner.mark_placed(pick, mtime_ms));
        let inner = Arc::clone(self);
        let checked = Arc::new(move |check| inner.mark_checked(pick, check));
        let env = ItemEnv {
            same_location: plan.src.location == plan.dst.location,
            src,
            dst,
            resolver: Arc::clone(&self.deps.resolver),
            op,
            options,
            scratch_dir: self.cfg.scratch_dir.clone(),
            room: self.cfg.room.clone(),
            trasher: self.deps.trasher.clone(),
            progress,
            commit,
            waiting,
            placed: mark_placed,
            checked,
            server_copies: self.server_copies.clone(),
        };
        Some(Prepared { env, job })
    }
}

async fn run_item_task(inner: Arc<Inner>, pick: ItemRef) {
    let Some(Prepared { env, mut job }) = inner.prepare(pick).await else {
        return;
    };
    env.src.known_capabilities().await;
    env.dst.known_capabilities().await;
    let mut attempt = 0;
    loop {
        if exec::saves_start_first(&job, env.op) {
            inner.flush().await;
        }
        let mut res = exec::run_item(&env, &job).await;
        if let Err(e) = &mut res {
            inner
                .wait_if_silent(pick, &job, &env.options, e, &mut attempt)
                .await;
        }
        job.fresh = false;
        inner.note_placed(pick, &mut job);
        match inner.on_result(pick, &mut job, res, attempt) {
            Next::Stop => return,
            Next::Rerun => {}
            Next::Retry(delay) => {
                tokio::time::sleep(delay).await;
                attempt = attempt.saturating_add(1);
            }
            Next::Fail(e) => {
                inner.fail(pick, env.op, &job, e).await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::PlanTotals;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::StaticResolver;
    use crate::vpath::VPath;

    #[test]
    fn files_going_to_the_trash_may_run_side_by_side_but_deletes_and_folders_wait_their_turn() {
        assert!(!is_barrier(OperationKind::Delete, Kind::File, true));
        assert!(is_barrier(OperationKind::Delete, Kind::Dir, true));
        assert!(is_barrier(OperationKind::Delete, Kind::File, false));
        assert!(!is_barrier(OperationKind::Copy, Kind::File, false));
        assert!(is_barrier(OperationKind::Copy, Kind::Dir, false));
        assert!(is_barrier(OperationKind::Move, Kind::Dir, true));
    }

    fn file_item(src: &str, dst: &str) -> PlanItem {
        PlanItem {
            src: Uri::new("a", VPath::parse(src.as_bytes()).unwrap()),
            dst: Uri::new("b", VPath::parse(dst.as_bytes()).unwrap()),
            kind: Kind::File,
            size: Some(1),
            mtime_ms: None,
            mode: None,
            link_target: None,
            conflict: None,
            proposed_name: None,
            resolution: None,
            keep_source: false,
            failure: None,
        }
    }

    #[test]
    fn what_changes_the_space_of_the_phone_counts_while_it_runs() {
        use OperationKind::{Compress, Copy, Delete, Extract, Move};
        let room = Room::default();
        let counts = |kind, src: &str, dst: &str, trash| {
            let mut item = file_item("f", "f");
            (item.src.location, item.dst.location) = (src.into(), dst.into());
            let plan = Plan {
                kind,
                destination: item.dst.clone(),
                items: vec![item.clone()],
                totals: PlanTotals::default(),
                needs_summary: false,
                hold: crate::ops::PlanHold::default(),
            };
            let options = TransferOptions {
                trash,
                ..TransferOptions::default()
            };
            let t = Transfer::from_plan(1, plan, "", options, 0);
            runs_in(&room, &t, &item).is_some()
        };
        assert!(counts(Copy, "nv-a", "docs", true));
        assert!(!counts(Copy, "docs", "nv-a", true));
        assert!(counts(Move, "docs", "nv-a", true));
        assert!(!counts(Move, "nv-a", "nv-b", true));
        assert!(counts(Delete, "docs", "docs", false));
        assert!(!counts(Delete, "docs", "docs", true));
        assert!(!counts(Delete, "nv-a", "nv-a", false));
        assert!(counts(Extract, "arc-1", "nv-a", true));
        assert!(!counts(Compress, "nv-a", "nv-a", true), "packing counts itself");
    }

    #[tokio::test]
    async fn landed_reads_the_live_transfer() {
        let resolver = StaticResolver::default()
            .with("a", Arc::new(MemoryProvider::default()))
            .with("b", Arc::new(MemoryProvider::default()));
        let engine = Engine::new(
            EngineDeps::new(Db::open_in_memory().unwrap(), Arc::new(resolver)),
            EngineConfig::default(),
        );
        engine.volume_present("a", false);
        let dest = Uri::new("b", VPath::parse(b"/Out").unwrap());
        let plan = Plan {
            kind: OperationKind::Extract,
            destination: dest.clone(),
            items: vec![file_item("f", "/Out/f")],
            totals: PlanTotals::default(),
            needs_summary: false,
            hold: crate::ops::PlanHold::default(),
        };
        let id = engine.add(plan, "", TransferOptions::default()).await.unwrap();
        assert_eq!(engine.landed(id), [dest]);
        assert!(engine.landed(id + 1).is_empty());
    }

    #[tokio::test]
    #[allow(clippy::significant_drop_tightening)]
    async fn results_from_a_task_no_longer_running_the_item_are_dropped() {
        let resolver = StaticResolver::default()
            .with("a", Arc::new(MemoryProvider::default()))
            .with("b", Arc::new(MemoryProvider::default()));
        let engine = Engine::new(
            EngineDeps::new(Db::open_in_memory().unwrap(), Arc::new(resolver)),
            EngineConfig::default(),
        );
        engine.volume_present("a", false);
        let plan = Plan {
            kind: OperationKind::Copy,
            destination: Uri::root("b"),
            items: vec![file_item("f", "f")],
            totals: PlanTotals::default(),
            needs_summary: false,
            hold: crate::ops::PlanHold::default(),
        };
        let id = engine.add(plan, "", TransferOptions::default()).await.unwrap();
        let before = engine.get(id).unwrap().state;
        assert_eq!(before, TransferState::Waiting(WaitReason::Volume));
        let mut other = None;
        let pick = ItemRef { transfer: id, seq: 0 };
        for registered in [false, true] {
            if registered {
                let mut st = engine.inner.lock();
                let live = st.live.get_mut(&id).unwrap();
                let task = tokio::spawn(std::future::pending::<()>());
                other = Some(task.abort_handle());
                live.running.insert(
                    0,
                    Running {
                        task,
                        committed: true,
                    },
                );
            }
            let inner = Arc::clone(&engine.inner);
            let mut job = ItemJob {
                plan: file_item("f", "f"),
                temp_name: Vec::new(),
                fresh: false,
                children_planned: false,
                placed: false,
            };
            tokio::spawn(async move {
                assert!(!inner.commit(pick, true), "commit");
                assert!(!inner.rebase(pick, &mut job, &Uri::root("b")), "rebase");
                let err = Error::kind(ErrorKind::ConnectionLost);
                assert!(matches!(inner.on_error(pick, err, u32::MAX), Next::Stop), "waits");
                inner.settle(pick, ItemState::Done, None);
                inner.subtree_done(pick);
                let conflict = crate::transfer::conflict::build_conflict(
                    &job.plan,
                    &crate::entry::Entry::new(b"f", Kind::File),
                    false,
                    false,
                    false,
                );
                inner.ask(pick, conflict);
            })
            .await
            .unwrap();
            let items = engine.items(id).unwrap();
            assert_eq!(items[0].state, ItemState::Pending);
            assert!(items[0].plan.conflict.is_none());
            assert_eq!(engine.get(id).unwrap().state, before);
            let st = engine.inner.lock();
            assert_eq!(st.live[&id].running.len(), usize::from(registered));
            assert!(st.live[&id].running.values().all(|r| r.committed));
            drop(st);
        }
        other.unwrap().abort();
    }
}
