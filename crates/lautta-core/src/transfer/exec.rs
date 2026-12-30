// SPDX-License-Identifier: LGPL-2.1-or-later

use super::conflict::{build_conflict, decide, Decision, WriteMode};
use super::model::{Check, TransferOptions};
use super::scheduler::is_bridge_location;
use super::{TrashWatch, Trasher};
use crate::entry::{cap, ms_to_system_time, Capabilities, Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::ops::names::numbered;
use crate::ops::plan::plan_contents;
use crate::ops::{Conflict, ConflictChoice, OperationKind, PlanItem};
use crate::provider::{
    list_all, AttributeChanges, CopyOptions, Disposition, Lane, ProgressSink, Provider, ProviderResolver,
    ReadOptions, RenameMode, WriteOptions,
};
use crate::room::{Claim, Need, Room, PHONE};
use crate::uri::Uri;
use crate::vpath::VPath;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::future::Future;
use std::hash::BuildHasher;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use tokio::sync::watch;

const MAX_TEMP_STEM: usize = 200;

#[derive(Clone)]
pub struct ItemEnv {
    pub src: Arc<dyn Provider>,
    pub dst: Arc<dyn Provider>,
    pub resolver: Arc<dyn ProviderResolver>,
    pub same_location: bool,
    pub op: OperationKind,
    pub options: TransferOptions,
    pub scratch_dir: PathBuf,
    pub room: Room,
    pub trasher: Option<Arc<dyn Trasher>>,
    pub progress: ProgressSink,
    pub commit: Arc<dyn Fn(bool) -> bool + Send + Sync>,
    pub waiting: Arc<dyn Fn(bool) + Send + Sync>,
    pub placed: Arc<dyn Fn(Option<i64>) + Send + Sync>,
    pub checked: Arc<dyn Fn(Option<Check>) + Send + Sync>,
    pub server_copies: ServerCopies,
}

crate::opaque_debug!(ItemEnv);

#[derive(Clone, Default)]
pub struct ServerCopies {
    running: Arc<Mutex<HashMap<Uri, watch::Receiver<()>>>>,
}

crate::opaque_debug!(ServerCopies);

impl ServerCopies {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uri, watch::Receiver<()>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run(&self, to: Uri, copy: impl Future<Output = Result<()>> + Send + 'static) -> Result<()> {
        let (running, ended) = watch::channel(());
        self.lock().insert(to.clone(), ended);
        let copies = self.clone();
        tokio::spawn(async move {
            let done = copy.await;
            copies.lock().remove(&to);
            drop(running);
            done
        })
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
    }

    pub async fn ended(&self, to: &Uri) {
        let running = self.lock().get(to).cloned();
        if let Some(mut running) = running {
            running.changed().await.ok();
        }
    }
}

#[derive(Debug, Clone)]
pub struct ItemJob {
    pub plan: PlanItem,
    pub temp_name: Vec<u8>,
    pub fresh: bool,
    pub children_planned: bool,
    pub placed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Skipped,
    Subtree,
    Unpacked(Vec<PlanItem>),
    Ask(Conflict),
    KeepBoth(Uri),
}

#[must_use]
pub fn temp_name_for(name: &[u8], transfer: i64, seq: u32) -> Vec<u8> {
    let t = u32::try_from(transfer & 0xffff_ffff).unwrap_or(0);
    let short = t.wrapping_mul(0x9E37_79B1) ^ seq;
    let stem = name.get(..temp_stem_len(name)).unwrap_or_default();
    let mut out = vec![b'.'];
    out.extend_from_slice(stem);
    out.extend_from_slice(format!(".lautta-{short:08x}.partial").as_bytes());
    out
}

pub fn own_temp_name(name: &[u8]) -> Vec<u8> {
    static STATE: OnceLock<RandomState> = OnceLock::new();
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let token = STATE.get_or_init(RandomState::new).hash_one(n);
    temp_name_for(name, i64::from_ne_bytes(token.to_ne_bytes()), 0)
}

fn temp_stem_len(name: &[u8]) -> usize {
    let cut = name.len().min(MAX_TEMP_STEM);
    match std::str::from_utf8(name) {
        Ok(text) => (0..=cut).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0),
        Err(_) => cut,
    }
}

#[must_use]
pub fn common_algorithm(a: &Capabilities, b: &Capabilities) -> Option<String> {
    const PREFERRED: [&str; 3] = ["sha256", "sha1", "md5"];
    if !a.has(cap::CHECKSUMS) || !b.has(cap::CHECKSUMS) {
        return None;
    }
    let (la, lb) = (&a.checksum_algorithms, &b.checksum_algorithms);
    if la.is_empty() || lb.is_empty() {
        return Some("sha256".to_owned());
    }
    PREFERRED
        .iter()
        .map(|p| (*p).to_owned())
        .find(|p| la.contains(p) && lb.contains(p))
        .or_else(|| la.iter().find(|x| lb.contains(x)).cloned())
}

pub async fn run_item(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    if let Some(id) = env.options.restore {
        return run_restore(env, id).await;
    }
    match env.op {
        OperationKind::Delete => return run_delete(env, job).await,
        OperationKind::Compress => return super::pack::run(env, job).await,
        _ => {}
    }
    match job.plan.kind {
        Kind::Dir => run_dir(env, job).await,
        Kind::Symlink => run_symlink(env, job).await,
        Kind::File => run_file(env, job).await,
        _ => Err(Error::new(
            ErrorKind::Unsupported,
            "special files cannot be copied",
        )),
    }
}

pub(super) async fn stat_opt(p: &dyn Provider, path: &VPath) -> Result<Option<Entry>> {
    match p.stat(path, false, Lane::Interactive).await {
        Ok(e) => Ok(Some(e)),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) async fn remove_if_exists(p: &dyn Provider, path: &VPath) -> Result<()> {
    match p.remove_file(path).await {
        Err(e) if e.kind != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn add_only(env: &ItemEnv) -> bool {
    env.dst.capabilities().has(cap::NO_CHANGE)
}

fn hidden(env: &ItemEnv, e: &Error) -> bool {
    e.kind == ErrorKind::PermissionDenied && !env.dst.capabilities().readable()
}

pub(super) async fn stat_dst(
    env: &ItemEnv,
    path: &VPath,
) -> std::result::Result<Option<Entry>, Option<Error>> {
    match stat_opt(&*env.dst, path).await {
        Err(e) if hidden(env, &e) => Err(None),
        other => other.map_err(Some),
    }
}

fn is_move(env: &ItemEnv) -> bool {
    env.op == OperationKind::Move
}

fn moves_source(env: &ItemEnv, plan: &PlanItem) -> bool {
    is_move(env) && !plan.keep_source
}

fn rename_mode(mode: WriteMode) -> RenameMode {
    if mode.replace {
        RenameMode::Replace
    } else {
        RenameMode::NoReplace
    }
}

async fn rename_unavailable(env: &ItemEnv, plan: &PlanItem, mode: RenameMode, e: &Error) -> bool {
    match e.kind {
        ErrorKind::CrossesDevice | ErrorKind::Unsupported => true,
        ErrorKind::ProtocolError => {
            let still_there = matches!(stat_opt(&*env.src, &plan.src.path).await, Ok(Some(_)));
            still_there
                && (mode == RenameMode::Replace
                    || matches!(stat_opt(&*env.dst, &plan.dst.path).await, Ok(None)))
        }
        _ => false,
    }
}

pub(super) fn commit(env: &ItemEnv, on: bool) -> Result<()> {
    if (env.commit)(on) {
        Ok(())
    } else {
        Err(Error::kind(ErrorKind::Canceled))
    }
}

pub(super) fn temp_path(dst: &Uri, temp_name: &[u8]) -> Result<VPath> {
    dst.path
        .parent()
        .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "destination has no parent"))?
        .join(temp_name)
}

#[must_use]
pub fn part_of(dst: &Uri, temp_name: &[u8]) -> Option<Uri> {
    let path = temp_path(dst, temp_name).ok()?;
    Some(Uri::new(dst.location.clone(), path))
}

pub async fn cleanup_temp(dst: &dyn Provider, job: &ItemJob) -> bool {
    match part_of(&job.plan.dst, &job.temp_name) {
        Some(part) => remove_part(dst, &part).await,
        None => true,
    }
}

pub async fn remove_part(dst: &dyn Provider, part: &Uri) -> bool {
    match remove_if_exists(dst, &part.path).await {
        Ok(()) => true,
        Err(e) => {
            log::debug!("could not remove temporary: {e}");
            false
        }
    }
}

async fn same_file(env: &ItemEnv, plan: &PlanItem) -> bool {
    let src = env.src.file_id(&plan.src.path).await;
    src.is_some() && src == env.dst.file_id(&plan.dst.path).await
}

async fn remove_moved_source(env: &ItemEnv, job: &ItemJob) -> Result<()> {
    let plan = &job.plan;
    env.dst.sync(&plan.dst.path).await?;
    if !may_be_one_file_seen_twice(env, plan).await {
        return remove_if_exists(&*env.src, &plan.src.path).await;
    }
    let aside = temp_path(&plan.src, &set_aside_name(&job.temp_name))?;
    let (src, dst) = (Arc::clone(&env.src), Arc::clone(&env.dst));
    let (from, to) = (plan.src.path.clone(), plan.dst.path.clone());
    tokio::spawn(async move { remove_unless_it_is_the_target(&*src, &from, &aside, &*dst, &to).await })
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
}

async fn may_be_one_file_seen_twice(env: &ItemEnv, plan: &PlanItem) -> bool {
    let replaces = matches!(
        plan.resolution.or(env.options.resolve_all),
        Some(ConflictChoice::Replace | ConflictChoice::ReplaceIfNewer)
    );
    replaces
        && env.src.file_id(&plan.src.path).await.is_none()
        && env.dst.file_id(&plan.dst.path).await.is_none()
}

fn set_aside_name(temp_name: &[u8]) -> Vec<u8> {
    let stem = temp_name.strip_suffix(b".partial").unwrap_or(temp_name);
    [stem, b".moved"].concat()
}

async fn remove_unless_it_is_the_target(
    src: &dyn Provider,
    from: &VPath,
    aside: &VPath,
    dst: &dyn Provider,
    to: &VPath,
) -> Result<()> {
    match src.rename(from, aside, RenameMode::NoReplace).await {
        Err(e) if e.kind != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    match stat_opt(dst, to).await {
        Ok(Some(_)) => remove_if_exists(src, aside).await,
        Ok(None) => src.rename(aside, from, RenameMode::NoReplace).await,
        Err(e) => {
            src.rename(aside, from, RenameMode::NoReplace).await.ok();
            Err(e)
        }
    }
}

async fn still_the_file_that_was_placed(env: &ItemEnv, plan: &PlanItem) -> Result<()> {
    let src = match env.src.stat(&plan.src.path, true, Lane::Interactive).await {
        Err(e) if e.kind == ErrorKind::NotFound => return Ok(()),
        found => found?,
    };
    let dst = env.dst.stat(&plan.dst.path, false, Lane::Interactive).await?;
    if src.size != dst.size || src.modified_ms() != plan.mtime_ms {
        return Err(source_changed(plan));
    }
    Ok(())
}

async fn run_file(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    let plan = &job.plan;
    if job.placed && moves_source(env, plan) {
        still_the_file_that_was_placed(env, plan).await?;
        remove_moved_source(env, job).await?;
        return Ok(Outcome::Done);
    }
    let can_resume = env.dst.capabilities().has(cap::RESUME_UPLOAD);
    let add_only = add_only(env);
    let existing = match stat_dst(env, &plan.dst.path).await {
        Ok(existing) => existing,
        Err(None) => return keep_both(env, plan).await,
        Err(Some(e)) => return Err(e),
    };
    if let Some(found) = &existing {
        if placed_before(env, job, found).await {
            return Ok(Outcome::Done);
        }
    }
    let same = existing.is_some() && same_file(env, plan).await;
    let mode = match decide(
        plan,
        existing.as_ref(),
        same,
        env.options.resolve_all,
        can_resume,
        add_only,
    ) {
        Decision::Proceed(m) => m,
        Decision::Skip => return Ok(Outcome::Skipped),
        Decision::KeepBoth => return keep_both(env, plan).await,
        Decision::Ask(c) => return Ok(Outcome::Ask(c)),
    };
    match place_file(env, job, mode).await {
        Err(e) if e.kind == ErrorKind::AlreadyExists && !mode.replace => {
            cleanup_temp(&*env.dst, job).await;
            match stat_dst(env, &plan.dst.path).await {
                Ok(Some(d)) => Ok(Outcome::Ask(build_conflict(
                    plan, &d, false, can_resume, add_only,
                ))),
                Ok(None) => Ok(Outcome::Ask(build_conflict(
                    plan,
                    &unseen_twin(plan),
                    false,
                    false,
                    add_only,
                ))),
                Err(None) => keep_both(env, plan).await,
                Err(Some(s)) => Err(s),
            }
        }
        other => other.map(|()| Outcome::Done),
    }
}

fn unseen_twin(plan: &PlanItem) -> Entry {
    Entry::new(plan.dst.name().unwrap_or_default(), Kind::File)
}

async fn placed_before(env: &ItemEnv, job: &ItemJob, found: &Entry) -> bool {
    let plan = &job.plan;
    if job.fresh || env.options.resolve_all.is_some() || !unanswered(plan) || found.kind != Kind::File {
        return false;
    }
    if found.size.is_none() || found.size != plan.size {
        return false;
    }
    let Ok(temp) = temp_path(&plan.dst, &job.temp_name) else {
        return false;
    };
    matches!(stat_opt(&*env.dst, &temp).await, Ok(None))
}

async fn place_file(env: &ItemEnv, job: &ItemJob, mode: WriteMode) -> Result<()> {
    let plan = &job.plan;
    let src_entry = env.src.stat(&plan.src.path, true, Lane::Interactive).await?;
    if src_entry.is_dir() {
        return Err(Error::kind(ErrorKind::IsADirectory));
    }
    if env.same_location && moves_source(env, plan) && !mode.resume {
        commit(env, true)?;
        match env
            .dst
            .rename(&plan.src.path, &plan.dst.path, rename_mode(mode))
            .await
        {
            Ok(()) => {
                keep_replaced_mode(env, plan, &src_entry, mode).await;
                return Ok(());
            }
            Err(e) if rename_unavailable(env, plan, rename_mode(mode), &e).await => commit(env, false)?,
            Err(e) => return Err(e),
        }
    }
    let caps = env.dst.capabilities();
    fits_the_drive(&caps, src_entry.size)?;
    let server_copies = env.same_location && caps.has(cap::SERVER_COPY) && !mode.resume;
    let replaced_in_place = mode.replace && caps.has(cap::ATOMIC_PUT) && !server_copies;
    let temp_used = !(replaced_in_place || mode.resume);
    let write_path = if temp_used {
        temp_path(&plan.dst, &job.temp_name)?
    } else {
        plan.dst.path.clone()
    };
    let total = src_entry.size;
    if server_copies {
        let part = Uri::new(plan.dst.location.clone(), write_path.clone());
        env.server_copies.ended(&part).await;
        remove_if_exists(&*env.dst, &write_path).await?;
        server_copy_to(env, plan, part, total.unwrap_or(0)).await?;
    } else {
        let partial_is_ours =
            !job.fresh && plan.size == src_entry.size && plan.mtime_ms == src_entry.modified_ms();
        let offset = committed_offset(env, &write_path, total, mode, temp_used, partial_is_ours).await?;
        stream_to(env, job, &write_path, offset, total, mode, &src_entry).await?;
    }
    finish_placement(env, job, &write_path, total, mode, temp_used, &src_entry).await?;
    if moves_source(env, plan) {
        (env.placed)(src_entry.modified_ms());
        remove_moved_source(env, job).await?;
    }
    Ok(())
}

async fn keep_replaced_mode(env: &ItemEnv, plan: &PlanItem, src: &Entry, mode: WriteMode) {
    let Some(wanted) = wanted_mode(env, src, mode).filter(|m| src.mode != Some(*m)) else {
        return;
    };
    let changes = AttributeChanges {
        mode: Some(wanted),
        modified: None,
    };
    if let Err(e) = env.dst.set_attributes(&plan.dst.path, changes).await {
        log::warn!("could not keep the permissions of the replaced file: {e}");
    }
}

fn fits_the_drive(caps: &Capabilities, size: Option<u64>) -> Result<()> {
    match (size, caps.max_file_bytes) {
        (Some(size), Some(max)) if size > max => Err(Error::new(
            ErrorKind::FileTooLarge,
            format!("{size} bytes, the drive takes {max}"),
        )),
        _ => Ok(()),
    }
}

async fn server_copy_to(env: &ItemEnv, plan: &PlanItem, part: Uri, size: u64) -> Result<()> {
    let claim = claim_room_beside(env, plan, &part.path, size).await?;
    let (dst, from, to) = (Arc::clone(&env.dst), plan.src.path.clone(), part.path.clone());
    let opts = CopyOptions {
        replace: false,
        preserve_mtime: env.options.preserve_mtime,
    };
    let progress = following(claim.as_ref(), size, env);
    let copy = async move { dst.server_copy(&from, &to, opts, progress).await };
    if is_bridge_location(&part.location) {
        env.server_copies.run(part, copy).await
    } else {
        copy.await
    }
}

async fn committed_offset(
    env: &ItemEnv,
    write_path: &VPath,
    total: Option<u64>,
    mode: WriteMode,
    temp_used: bool,
    partial_is_ours: bool,
) -> Result<u64> {
    if !temp_used && !mode.resume {
        return Ok(0);
    }
    if !mode.resume && !partial_is_ours {
        remove_if_exists(&*env.dst, write_path).await?;
        return Ok(0);
    }
    let Some(existing) = stat_opt(&*env.dst, write_path).await? else {
        return Ok(0);
    };
    if existing.kind != Kind::File {
        return Err(Error::kind(ErrorKind::AlreadyExists));
    }
    let size = existing.size.unwrap_or(0);
    let can = env.dst.capabilities().has(cap::RESUME_UPLOAD) && size > 0 && total.is_some_and(|t| size <= t);
    if can {
        return Ok(size);
    }
    if mode.resume {
        return Err(Error::new(
            ErrorKind::InvalidArgument,
            "the partial file cannot be resumed",
        ));
    }
    env.dst.remove_file(write_path).await?;
    Ok(0)
}

fn clamp_to(done: u64, total: Option<u64>) -> u64 {
    total.map_or(done, |t| done.min(t))
}

fn phase_sinks(report: &ProgressSink, base: u64, total: Option<u64>) -> (ProgressSink, ProgressSink) {
    let down = Arc::new(AtomicU64::new(base));
    let up = Arc::new(AtomicU64::new(base));
    let make = |mine: Arc<AtomicU64>, other: Arc<AtomicU64>| -> ProgressSink {
        let report = Arc::clone(report);
        Arc::new(move |done, _| {
            mine.store(clamp_to(done.max(base), total), Ordering::Relaxed);
            let sum = mine
                .load(Ordering::Relaxed)
                .saturating_add(other.load(Ordering::Relaxed));
            report(sum / 2, total);
        })
    };
    (make(Arc::clone(&down), Arc::clone(&up)), make(up, down))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
        .map_err(Error::from)
}

async fn stream_to(
    env: &ItemEnv,
    job: &ItemJob,
    write_path: &VPath,
    offset: u64,
    total: Option<u64>,
    mode: WriteMode,
    src_entry: &Entry,
) -> Result<()> {
    (env.progress)(offset, total);
    if offset > 0 && total == Some(offset) {
        return Ok(());
    }
    let plan = &job.plan;
    if let Some(fd) = env.src.open_local(&plan.src.path).await? {
        return upload_direct(env, job, write_path, offset, total, mode, src_entry, fd).await;
    }
    let opts = WriteOptions {
        disposition: disposition(job, write_path, offset, mode),
        offset,
        size: total,
        modified: wanted_mtime(env, plan, src_entry),
        mode: writable_mode(env, src_entry, mode),
        lane: Lane::Bulk,
    };
    if let Some(fd) = env.dst.open_local_write(write_path, &opts).await? {
        return download_direct(env, plan, offset, total, File::from(fd)).await;
    }
    let dir = env.scratch_dir.clone();
    let scratch = blocking(move || {
        std::fs::create_dir_all(&dir)?; // NOSONAR
        tempfile::tempfile_in(dir)
    })
    .await?;
    let end = total.unwrap_or(0);
    let claim = claim_room(env, PHONE, &scratch, end.saturating_sub(offset)).await?;
    let (down, up) = phase_sinks(&env.progress, offset, total);
    let fd = OwnedFd::from(scratch.try_clone().map_err(Error::from)?);
    env.src
        .download_into(
            &plan.src.path,
            fd,
            ReadOptions { offset },
            claim.follow(end, down),
        )
        .await?;
    let len = file_len(&scratch).await?;
    if total.is_some_and(|t| t != len) {
        return Err(Error::new(
            ErrorKind::Io,
            "the source changed or ended early while reading",
        ));
    }
    let opts = WriteOptions {
        disposition: disposition(job, write_path, offset, mode),
        offset,
        size: Some(len),
        modified: wanted_mtime(env, plan, src_entry),
        mode: writable_mode(env, src_entry, mode),
        lane: Lane::Bulk,
    };
    env.dst
        .upload_from(OwnedFd::from(scratch), write_path, opts, claim.follow(end, up))
        .await
}

pub(super) fn keeps_room(env: &ItemEnv) -> bool {
    env.dst.capabilities().has(cap::TRASH)
}

fn following(claim: Option<&Arc<Claim>>, end: u64, env: &ItemEnv) -> ProgressSink {
    let progress = Arc::clone(&env.progress);
    match claim {
        Some(claim) => claim.follow(end, progress),
        None => progress,
    }
}

async fn claim_room_beside(
    env: &ItemEnv,
    plan: &PlanItem,
    write_path: &VPath,
    need: u64,
) -> Result<Option<Arc<Claim>>> {
    let stays_on_the_phone = is_move(env) && env.src.capabilities().has(cap::TRASH);
    if !keeps_room(env) || stays_on_the_phone {
        return Ok(None);
    }
    let dir = write_path.parent().unwrap_or_else(VPath::root);
    let space = || async {
        let space = env.dst.space(&dir).await.map_err(|e| e.about(&plan.dst))?;
        Ok((space.free, space.total))
    };
    env.room.claim(PHONE, Need::lasting(need), space).await.map(Some)
}

async fn claim_room(env: &ItemEnv, disk: &str, file: &File, need: u64) -> Result<Arc<Claim>> {
    let space = || async {
        let (room, probe) = (env.room.clone(), file.try_clone().map_err(Error::from)?);
        tokio::task::spawn_blocking(move || room.space(probe.as_fd()))
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
    };
    env.room.claim(disk, Need::lasting(need), space).await
}

async fn download_direct(
    env: &ItemEnv,
    plan: &PlanItem,
    offset: u64,
    total: Option<u64>,
    file: File,
) -> Result<()> {
    let disk = if keeps_room(env) {
        PHONE
    } else {
        plan.dst.location.as_str()
    };
    let end = total.unwrap_or(0);
    let claim = claim_room(env, disk, &file, end.saturating_sub(offset)).await?;
    let fd = OwnedFd::from(file.try_clone().map_err(Error::from)?);
    env.src
        .download_into(
            &plan.src.path,
            fd,
            ReadOptions { offset },
            claim.follow(end, Arc::clone(&env.progress)),
        )
        .await
}

#[allow(clippy::too_many_arguments)]
async fn upload_direct(
    env: &ItemEnv,
    job: &ItemJob,
    write_path: &VPath,
    offset: u64,
    total: Option<u64>,
    mode: WriteMode,
    src_entry: &Entry,
    fd: OwnedFd,
) -> Result<()> {
    let file = File::from(fd);
    let len = file_len(&file).await?;
    if total.is_some_and(|t| t != len) {
        return Err(Error::new(
            ErrorKind::Io,
            "the source changed or ended early while reading",
        ));
    }
    let claim = claim_room_beside(env, &job.plan, write_path, len.saturating_sub(offset)).await?;
    let opts = WriteOptions {
        disposition: disposition(job, write_path, offset, mode),
        offset,
        size: Some(len),
        modified: wanted_mtime(env, &job.plan, src_entry),
        mode: writable_mode(env, src_entry, mode),
        lane: Lane::Bulk,
    };
    env.dst
        .upload_from(
            OwnedFd::from(file),
            write_path,
            opts,
            following(claim.as_ref(), len, env),
        )
        .await
}

fn disposition(job: &ItemJob, write_path: &VPath, offset: u64, mode: WriteMode) -> Disposition {
    if offset > 0 {
        Disposition::Resume
    } else if mode.replace && !write_path_is_temp(job, write_path) {
        Disposition::Truncate
    } else {
        Disposition::Create
    }
}

fn write_path_is_temp(job: &ItemJob, write_path: &VPath) -> bool {
    write_path.name() == Some(job.temp_name.as_slice())
}

async fn file_len(f: &File) -> Result<u64> {
    let f = f.try_clone().map_err(Error::from)?;
    blocking(move || f.metadata().map(|m| m.len())).await // NOSONAR
}

fn wanted_mtime(env: &ItemEnv, plan: &PlanItem, src: &Entry) -> Option<std::time::SystemTime> {
    if !env.options.preserve_mtime {
        return None;
    }
    src.modified.or_else(|| plan.mtime_ms.map(ms_to_system_time))
}

fn wanted_mode(env: &ItemEnv, src: &Entry, mode: WriteMode) -> Option<u32> {
    if !env.dst.capabilities().has(cap::PERMISSIONS) {
        return None;
    }
    let from_src = env.options.preserve_mode && env.src.capabilities().has(cap::PERMISSIONS);
    src.mode.filter(|_| from_src).or(mode.permissions)
}

fn writable_mode(env: &ItemEnv, src: &Entry, mode: WriteMode) -> Option<u32> {
    wanted_mode(env, src, mode).map(|m| m | 0o200)
}

fn digests_match(a: &[u8], b: &[u8]) -> Result<()> {
    if a == b {
        Ok(())
    } else {
        Err(Error::new(ErrorKind::Io, "verification failed: checksums differ"))
    }
}

async fn verify_checksum(env: &ItemEnv, src: &VPath, dst: &VPath) -> Result<bool> {
    let Some(alg) = common_algorithm(&env.src.capabilities(), &env.dst.capabilities()) else {
        return Ok(false);
    };
    let (a, b) = tokio::join!(env.src.checksum(src, &alg), env.dst.checksum(dst, &alg));
    match (a, b) {
        (Ok(x), Ok(y)) => digests_match(&x, &y).map(|()| true),
        (Err(e), _) | (_, Err(e)) if e.kind == ErrorKind::Unsupported => Ok(false),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}

async fn apply_attributes(
    env: &ItemEnv,
    path: &VPath,
    got: &Entry,
    plan: &PlanItem,
    src: &Entry,
    mode: WriteMode,
) -> Result<()> {
    let modified = wanted_mtime(env, plan, src).filter(|t| got.modified != Some(*t));
    let mode = wanted_mode(env, src, mode).filter(|m| got.mode != Some(*m));
    if modified.is_none() && mode.is_none() {
        return Ok(());
    }
    match env
        .dst
        .set_attributes(path, AttributeChanges { mode, modified })
        .await
    {
        Err(e) if !matches!(e.kind, ErrorKind::Unsupported | ErrorKind::PermissionDenied) => Err(e),
        _ => Ok(()),
    }
}

async fn finish_placement(
    env: &ItemEnv,
    job: &ItemJob,
    write_path: &VPath,
    expected: Option<u64>,
    mode: WriteMode,
    temp_used: bool,
    src_entry: &Entry,
) -> Result<()> {
    let plan = &job.plan;
    let got = env.dst.stat(write_path, false, Lane::Bulk).await?;
    let checked = match source_unchanged(env, plan, src_entry).await {
        Ok(()) => check_written(env, plan, write_path, &got, expected).await,
        Err(e) => Err(e),
    };
    match checked {
        Ok(check) => (env.checked)(check),
        Err(e) => {
            if matches!(e.kind, ErrorKind::Io | ErrorKind::SourceChanged) && temp_used {
                cleanup_temp(&*env.dst, job).await;
            }
            return Err(e);
        }
    }
    apply_attributes(env, write_path, &got, plan, src_entry, mode).await?;
    if temp_used {
        commit(env, true)?;
        env.dst
            .rename(write_path, &plan.dst.path, rename_mode(mode))
            .await?;
    }
    Ok(())
}

async fn source_unchanged(env: &ItemEnv, plan: &PlanItem, before: &Entry) -> Result<()> {
    let now = env.src.stat(&plan.src.path, true, Lane::Bulk).await?;
    if now.size != before.size || now.modified != before.modified {
        return Err(source_changed(plan));
    }
    Ok(())
}

fn source_changed(plan: &PlanItem) -> Error {
    Error::new(
        ErrorKind::SourceChanged,
        "the file changed while it was being copied",
    )
    .about(&plan.src)
}

async fn check_written(
    env: &ItemEnv,
    plan: &PlanItem,
    write_path: &VPath,
    got: &Entry,
    expected: Option<u64>,
) -> Result<Option<Check>> {
    if expected.is_some() && got.size != expected {
        return Err(Error::new(
            ErrorKind::Io,
            "verification failed: size differs after writing",
        ));
    }
    if (env.options.verify_checksums || is_move(env))
        && verify_checksum(env, &plan.src.path, write_path).await?
    {
        return Ok(Some(Check::Checksum));
    }
    Ok(expected.map(|_| Check::Size))
}

pub(super) async fn keep_both(env: &ItemEnv, plan: &PlanItem) -> Result<Outcome> {
    let (Some(parent), Some(name)) = (plan.dst.parent(), plan.dst.name()) else {
        return Err(Error::new(ErrorKind::InvalidArgument, "destination has no name"));
    };
    let is_dir = plan.kind == Kind::Dir;
    let base = keep_both_base(plan, name, is_dir);
    for n in 2..1000 {
        let candidate = parent.join(&numbered(&base, n, is_dir))?;
        match stat_dst(env, &candidate.path).await {
            Ok(None) => return Ok(Outcome::KeepBoth(candidate)),
            Ok(Some(_)) | Err(None) => {}
            Err(Some(e)) => return Err(e),
        }
    }
    Err(Error::new(ErrorKind::AlreadyExists, "no free name for the copy"))
}

#[must_use]
pub fn keep_both_guess(plan: &PlanItem) -> Vec<u8> {
    let name = plan.dst.name().unwrap_or_default();
    let is_dir = plan.kind == Kind::Dir;
    let base = keep_both_base(plan, name, is_dir);
    let first = numbered(&base, 2, is_dir);
    if first == name {
        numbered(&base, 3, is_dir)
    } else {
        first
    }
}

pub async fn a_server_is_silent(
    resolver: &dyn ProviderResolver,
    options: &TransferOptions,
    job: &ItemJob,
) -> bool {
    let packed = options.packing.iter().flat_map(|p| &p.sources);
    let archive = options.archive.iter().flat_map(|a| a.files());
    let servers: BTreeSet<&str> = [&job.plan.src, &job.plan.dst]
        .into_iter()
        .chain(packed)
        .chain(archive)
        .map(|uri| uri.location.as_str())
        .filter(|location| is_bridge_location(location))
        .collect();
    for server in servers {
        let Ok(provider) = resolver.provider(server) else {
            continue;
        };
        if let Err(e) = provider.stat(&VPath::root(), true, Lane::Bulk).await {
            if matches!(
                e.kind,
                ErrorKind::TimedOut | ErrorKind::NetworkUnreachable | ErrorKind::ConnectionLost
            ) {
                return true;
            }
        }
    }
    false
}

#[must_use]
pub fn saves_start_first(job: &ItemJob, op: OperationKind) -> bool {
    job.fresh && job.plan.kind == Kind::Dir && op != OperationKind::Delete
}

fn keep_both_base(plan: &PlanItem, name: &[u8], is_dir: bool) -> Vec<u8> {
    let first = plan
        .proposed_name
        .as_deref()
        .or_else(|| plan.src.name())
        .unwrap_or(name);
    if first != name && (2..1000).any(|n| numbered(first, n, is_dir) == name) {
        first.to_vec()
    } else {
        name.to_vec()
    }
}

async fn run_dir(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    let plan = &job.plan;
    let can_resume = env.dst.capabilities().has(cap::RESUME_UPLOAD);
    let add_only = add_only(env);
    let existing = match stat_dst(env, &plan.dst.path).await {
        Ok(existing) => existing,
        Err(None) => return keep_both(env, plan).await,
        Err(Some(e)) => return Err(e),
    };
    let one_rename = env.same_location && moves_source(env, plan);
    let decision = match resumed_dir(env, job, existing.as_ref(), one_rename).await? {
        Resumed::Moved => return Ok(Outcome::Subtree),
        Resumed::Merge => Decision::Proceed(WriteMode {
            merge: true,
            ..WriteMode::default()
        }),
        Resumed::Decide => {
            let same = existing.is_some() && same_file(env, plan).await;
            let answered = existing.as_ref().and_then(|found| {
                env.options
                    .answer_for(&build_conflict(plan, found, same, can_resume, add_only))
            });
            decide(plan, existing.as_ref(), same, answered, can_resume, add_only)
        }
    };
    let mode = match decision {
        Decision::Proceed(m) => m,
        Decision::Skip => return Ok(Outcome::Skipped),
        Decision::KeepBoth => return keep_both(env, plan).await,
        Decision::Ask(c) => return Ok(Outcome::Ask(c)),
    };
    commit(env, true)?;
    if one_rename && !mode.merge {
        let by_name = RenameMode::NoReplace;
        match env.dst.rename(&plan.src.path, &plan.dst.path, by_name).await {
            Ok(()) => return Ok(Outcome::Subtree),
            Err(e) if rename_unavailable(env, plan, by_name, &e).await => {}
            Err(e) => return Err(e),
        }
    }
    let contents = if one_rename && !job.children_planned {
        unplanned_contents(env, plan).await?
    } else {
        Vec::new()
    };
    match env.dst.make_dir(&plan.dst.path, !mode.merge).await {
        Ok(()) if contents.is_empty() => Ok(Outcome::Done),
        Ok(()) => Ok(Outcome::Unpacked(contents)),
        Err(e) if e.kind == ErrorKind::AlreadyExists => match stat_dst(env, &plan.dst.path).await {
            Ok(Some(d)) => Ok(Outcome::Ask(build_conflict(
                plan, &d, false, can_resume, add_only,
            ))),
            Ok(None) => Err(e),
            Err(None) => keep_both(env, plan).await,
            Err(Some(s)) => Err(s),
        },
        Err(e) => Err(e),
    }
}

enum Resumed {
    Moved,
    Merge,
    Decide,
}

async fn resumed_dir(
    env: &ItemEnv,
    job: &ItemJob,
    existing: Option<&Entry>,
    one_rename: bool,
) -> Result<Resumed> {
    let made_before =
        !job.fresh && existing.is_some_and(|found| found.kind == Kind::Dir) && unanswered(&job.plan);
    if !made_before {
        return Ok(Resumed::Decide);
    }
    if one_rename && stat_opt(&*env.src, &job.plan.src.path).await?.is_none() {
        return Ok(Resumed::Moved);
    }
    Ok(Resumed::Merge)
}

fn unanswered(plan: &PlanItem) -> bool {
    plan.conflict.is_none() && plan.resolution.is_none()
}

async fn unplanned_contents(env: &ItemEnv, plan: &PlanItem) -> Result<Vec<PlanItem>> {
    commit(env, false)?;
    let contents = plan_contents(env.op, plan, &*env.resolver).await?;
    if plan.link_target.is_some() && !contents.is_empty() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "a link to a folder cannot be moved to another drive",
        ));
    }
    commit(env, true)?;
    Ok(contents)
}

async fn run_symlink(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    let plan = &job.plan;
    let existing = stat_opt(&*env.dst, &plan.dst.path).await?;
    let same = existing.is_some() && same_file(env, plan).await;
    let mode = match decide(
        plan,
        existing.as_ref(),
        same,
        env.options.resolve_all,
        false,
        add_only(env),
    ) {
        Decision::Proceed(m) => m,
        Decision::Skip => return Ok(Outcome::Skipped),
        Decision::KeepBoth => return keep_both(env, plan).await,
        Decision::Ask(c) => return Ok(Outcome::Ask(c)),
    };
    let target = match &plan.link_target {
        Some(t) => t.clone(),
        None => env.src.read_link(&plan.src.path).await?,
    };
    commit(env, true)?;
    if mode.replace {
        let temp = temp_path(&plan.dst, &job.temp_name)?;
        remove_if_exists(&*env.dst, &temp).await?;
        env.dst.make_symlink(&target, &temp).await?;
        env.dst.rename(&temp, &plan.dst.path, RenameMode::Replace).await?;
    } else {
        env.dst.make_symlink(&target, &plan.dst.path).await?;
    }
    if is_move(env) {
        remove_if_exists(&*env.src, &plan.src.path).await?;
    }
    Ok(Outcome::Done)
}

fn trash_watch(env: &ItemEnv) -> TrashWatch<'_> {
    TrashWatch {
        progress: Arc::clone(&env.progress),
        commit: &*env.commit,
        waiting: &*env.waiting,
    }
}

async fn run_restore(env: &ItemEnv, id: i64) -> Result<Outcome> {
    let trasher = env
        .trasher
        .as_ref()
        .ok_or_else(|| Error::kind(ErrorKind::Unsupported))?;
    trasher.restore(id, &trash_watch(env)).await?;
    Ok(Outcome::Done)
}

async fn run_delete(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    let plan = &job.plan;
    if env.options.trash {
        let trashed = match &env.trasher {
            Some(t) => match t.trash(&plan.src, &trash_watch(env)).await {
                Err(e) if e.kind == ErrorKind::NotFound => {
                    return match stat_opt(&*env.src, &plan.src.path).await? {
                        None => Ok(Outcome::Subtree),
                        Some(_) => Err(e),
                    };
                }
                trashed => trashed?,
            },
            None => false,
        };
        if !trashed {
            remove_tree(&*env.src, &plan.src.path, plan.kind == Kind::Dir).await?;
        }
        return Ok(Outcome::Subtree);
    }
    let removed = match plan.kind {
        Kind::Dir if env.src.capabilities().has(cap::RECURSIVE_DELETE) => {
            env.src.remove_tree(&plan.src.path).await
        }
        Kind::Dir => env.src.remove_dir(&plan.src.path).await,
        _ => env.src.remove_file(&plan.src.path).await,
    };
    match removed {
        Err(e) if e.kind == ErrorKind::DirectoryNotEmpty && plan.kind == Kind::Symlink => Err(Error::new(
            ErrorKind::Unsupported,
            "the server cannot delete this link",
        )),
        Err(e) if e.kind != ErrorKind::NotFound => Err(e),
        _ => Ok(Outcome::Done),
    }
}

pub async fn remove_tree(p: &dyn Provider, root: &VPath, is_dir: bool) -> Result<()> {
    if !is_dir {
        return remove_if_exists(p, root).await;
    }
    let mut dirs = vec![root.clone()];
    let mut next = 0;
    while let Some(dir) = dirs.get(next).cloned() {
        next = next.saturating_add(1);
        for e in list_all(p, &dir, Lane::Bulk).await? {
            let child = dir.join(&e.name)?;
            if e.kind == Kind::Dir {
                dirs.push(child);
            } else {
                remove_if_exists(p, &child).await?;
            }
        }
    }
    for dir in dirs.iter().rev() {
        match p.remove_dir(dir).await {
            Err(e) if e.kind != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::num::Num as _;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::no_progress;

    fn vp(s: &str) -> VPath {
        VPath::parse(s.as_bytes()).unwrap()
    }

    fn item(src: &str, dst: &str, kind: Kind, size: u64) -> PlanItem {
        PlanItem {
            src: Uri::new("a", vp(src)),
            dst: Uri::new("b", vp(dst)),
            kind,
            size: Some(size),
            mtime_ms: Some(5000),
            mode: None,
            link_target: None,
            conflict: None,
            proposed_name: None,
            resolution: None,
            keep_source: false,
            failure: None,
        }
    }

    fn job(plan: PlanItem) -> ItemJob {
        let name = plan.dst.name().unwrap_or(b"x").to_vec();
        ItemJob {
            temp_name: temp_name_for(&name, 1, 0),
            plan,
            fresh: false,
            children_planned: false,
            placed: false,
        }
    }

    fn env(src: &MemoryProvider, dst: &MemoryProvider, same: bool, op: OperationKind) -> ItemEnv {
        ItemEnv {
            src: Arc::new(src.clone()),
            dst: Arc::new(dst.clone()),
            resolver: Arc::new(crate::provider::StaticResolver::default()),
            same_location: same,
            op,
            options: TransferOptions::default(),
            scratch_dir: std::env::temp_dir(),
            room: Room::default(),
            trasher: None,
            progress: no_progress(),
            commit: Arc::new(|_| true),
            waiting: Arc::new(|_| ()),
            placed: Arc::new(|_| {}),
            checked: Arc::new(|_| {}),
            server_copies: ServerCopies::default(),
        }
    }

    fn plain() -> MemoryProvider {
        MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::SET_MTIME]))
    }

    #[test]
    fn a_long_utf8_name_keeps_a_valid_utf8_temp_name() {
        let name = format!("{}.pdf", "東".repeat(70));
        let n = temp_name_for(name.as_bytes(), 1, 0);
        let text = std::str::from_utf8(&n).expect("valid UTF-8");
        assert!(
            text.starts_with(&format!(".{}.lautta-", "東".repeat(66))),
            "{text}"
        );
    }

    #[test]
    fn a_long_name_that_is_not_utf8_is_cut_at_the_byte_limit() {
        let name = vec![0xff; 300];
        let n = temp_name_for(&name, 1, 0);
        assert_eq!(&n[..202], [&[b'.'][..], &[0xff; 200][..], &[b'.'][..]].concat());
    }

    #[test]
    fn temp_names() {
        let n = temp_name_for(b"movie.mkv", 7, 3);
        let s = String::from_utf8(n.clone()).unwrap();
        assert!(
            s.starts_with(".movie.mkv.lautta-") && s.ends_with(".partial"),
            "{s}"
        );
        assert_eq!(n, temp_name_for(b"movie.mkv", 7, 3));
        assert_ne!(n, temp_name_for(b"movie.mkv", 7, 4));
        assert_ne!(n, temp_name_for(b"movie.mkv", 8, 3));
        let long = temp_name_for(&[b'a'; 300], 1, 1);
        assert!(long.len() < 255);
    }

    #[test]
    fn an_archive_is_staged_under_a_fresh_bounded_name_servers_were_tested_with() {
        let long = format!("{}.zip", "x".repeat(251));
        let (a, b) = (own_temp_name(long.as_bytes()), own_temp_name(long.as_bytes()));
        assert_ne!(a, b, "every compress gets a part file of its own");
        assert!(a.len() <= 255, "{}", a.len());
        let shape = |n: &[u8]| {
            let n = String::from_utf8(n.to_vec()).unwrap();
            let token = n
                .strip_prefix(&format!(".{}.lautta-", long.get(..200).unwrap()))?
                .strip_suffix(".partial")?
                .to_owned();
            Some(token.len() == 8 && token.bytes().all(|c| c.is_ascii_hexdigit()))
        };
        assert_eq!(shape(&a), Some(true), "{}", String::from_utf8_lossy(&a));
        assert!(String::from_utf8(own_temp_name(b"a.zip"))
            .unwrap()
            .starts_with(".a.zip.lautta-"));
    }

    #[test]
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    fn temp_names_are_not_ones_nextcloud_refuses() {
        let s = String::from_utf8(temp_name_for(b"movie.mkv", 7, 3)).unwrap();
        let lower = s.to_lowercase();
        assert!(!lower.ends_with(".part") && !lower.ends_with(".filepart"), "{s}");
    }

    #[test]
    fn algorithm_negotiation() {
        let both = Capabilities::with(&[cap::CHECKSUMS]);
        assert_eq!(common_algorithm(&both, &both).as_deref(), Some("sha256"));
        assert_eq!(common_algorithm(&both, &Capabilities::default()), None);
        let mut a = Capabilities::with(&[cap::CHECKSUMS]);
        let mut b = a.clone();
        a.checksum_algorithms = vec!["md5".into(), "sha1".into()];
        b.checksum_algorithms = vec!["sha1".into(), "md5".into(), "sha256".into()];
        assert_eq!(common_algorithm(&a, &b).as_deref(), Some("sha1"));
        a.checksum_algorithms = vec!["crc32".into(), "xxh".into()];
        b.checksum_algorithms = vec!["xxh".into(), "crc32".into()];
        assert_eq!(common_algorithm(&a, &b).as_deref(), Some("crc32"));
        b.checksum_algorithms = vec!["blake3".into()];
        assert_eq!(common_algorithm(&a, &b), None);
    }

    #[test]
    fn a_side_that_names_no_algorithms_is_taken_to_know_sha256() {
        let silent = Capabilities::with(&[cap::CHECKSUMS]);
        let mut md5_only = silent.clone();
        md5_only.checksum_algorithms = vec!["md5".into()];
        assert_eq!(common_algorithm(&silent, &md5_only).as_deref(), Some("sha256"));
        assert_eq!(common_algorithm(&md5_only, &silent).as_deref(), Some("sha256"));
    }

    #[tokio::test]
    async fn removing_what_is_already_gone_is_fine_but_other_failures_are_not() {
        let p = MemoryProvider::default();
        remove_if_exists(&p, &vp("none")).await.unwrap();
        p.add_file("f", b"x", 1);
        p.fail_next("remove_file", "f", Error::kind(ErrorKind::PermissionDenied));
        assert_eq!(
            remove_if_exists(&p, &vp("f")).await.unwrap_err().kind,
            ErrorKind::PermissionDenied
        );
        assert!(p.exists("f"));
    }

    async fn finish_set_aside(p: &MemoryProvider) -> Result<()> {
        remove_unless_it_is_the_target(p, &vp("a/f"), &vp("a/.f.moved"), p, &vp("b/f")).await
    }

    #[tokio::test]
    async fn a_source_set_aside_before_the_app_closed_is_removed_or_put_back_afterwards() {
        for (there, left) in [(true, "b/f"), (false, "a/f")] {
            let p = MemoryProvider::default();
            p.add_dir("a");
            p.add_dir("b");
            p.add_file("a/.f.moved", b"x", 1);
            if there {
                p.add_file("b/f", b"x", 1);
            }
            finish_set_aside(&p).await.unwrap();
            let files: Vec<String> = p.paths().into_iter().filter(|f| f.contains('/')).collect();
            assert_eq!(files, [left]);
        }
    }

    #[tokio::test]
    async fn a_source_set_aside_comes_back_when_nobody_can_say_whether_the_target_is_there() {
        let p = MemoryProvider::default();
        p.add_file("a/f", b"x", 1);
        p.add_file("b/f", b"x", 1);
        p.fail_next("stat", "b/f", Error::kind(ErrorKind::ConnectionLost));
        assert_eq!(
            finish_set_aside(&p).await.unwrap_err().kind,
            ErrorKind::ConnectionLost
        );
        assert_eq!(p.paths(), ["a", "a/f", "b", "b/f"]);
    }

    #[tokio::test]
    async fn a_source_that_cannot_be_set_aside_stays_and_says_so() {
        let p = MemoryProvider::default();
        p.add_file("a/f", b"x", 1);
        p.add_file("b/f", b"x", 1);
        p.fail_next("rename", "a/f", Error::kind(ErrorKind::PermissionDenied));
        assert_eq!(
            finish_set_aside(&p).await.unwrap_err().kind,
            ErrorKind::PermissionDenied
        );
        assert_eq!(p.paths(), ["a", "a/f", "b", "b/f"]);
    }

    #[test]
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    fn a_source_is_set_aside_under_a_name_no_cleanup_removes() {
        let part = temp_name_for(b"f", 1, 0);
        let aside = String::from_utf8(set_aside_name(&part)).unwrap();
        assert!(
            aside.starts_with(".f.lautta-") && aside.ends_with(".moved"),
            "{aside}"
        );
    }

    #[tokio::test]
    async fn a_refused_look_at_a_readable_destination_is_an_error() {
        let src = MemoryProvider::default();
        let dst = MemoryProvider::default();
        dst.fail_next("stat", "f", Error::kind(ErrorKind::PermissionDenied));
        let e = env(&src, &dst, false, OperationKind::Copy);
        match stat_dst(&e, &vp("f")).await {
            Err(Some(err)) => assert_eq!(err.kind, ErrorKind::PermissionDenied),
            other => panic!("{other:?}"),
        }
        dst.fail_next("stat", "f", Error::kind(ErrorKind::Io));
        match stat_dst(&e, &vp("f")).await {
            Err(Some(err)) => assert_eq!(err.kind, ErrorKind::Io),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_refused_look_at_a_drop_box_hides_what_is_there() {
        let src = MemoryProvider::default();
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::NO_READ]));
        dst.fail_next("stat", "f", Error::kind(ErrorKind::PermissionDenied));
        let e = env(&src, &dst, false, OperationKind::Copy);
        assert!(matches!(stat_dst(&e, &vp("f")).await, Err(None)));
    }

    #[tokio::test]
    async fn a_move_in_one_place_whose_rename_is_refused_fails_and_copies_nothing() {
        let p = MemoryProvider::default();
        p.add_file("a", b"data", 1);
        p.fail_next("rename", "a", Error::kind(ErrorKind::PermissionDenied));
        let e = env(&p, &p, true, OperationKind::Move);
        let err = run_item(&e, &job(item("a", "b", Kind::File, 4)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);
        assert!(p.exists("a"));
        assert!(!p.exists("b"));
        assert!(!p.calls().iter().any(|c| c.starts_with("server_copy")));
    }

    fn atomic_server() -> MemoryProvider {
        MemoryProvider::new(Capabilities::with(&[
            cap::WRITE,
            cap::ATOMIC_PUT,
            cap::SERVER_COPY,
        ]))
    }

    #[tokio::test]
    async fn a_twin_that_appears_during_a_direct_server_copy_is_asked_about() {
        let p = atomic_server();
        p.add_file("a", b"data", 1);
        let twin = p.clone();
        p.call_on_next("server_copy", "a", move || twin.add_file("b", b"other", 2));
        let e = env(&p, &p, true, OperationKind::Copy);
        let out = run_item(&e, &job(item("a", "b", Kind::File, 4))).await.unwrap();
        assert!(matches!(out, Outcome::Ask(_)), "{out:?}");
        assert_eq!(p.read_file("b").unwrap(), b"other");
    }

    #[tokio::test]
    async fn a_direct_server_copy_replaces_when_told_to() {
        let p = atomic_server();
        p.add_file("a", b"data", 1);
        p.add_file("b", b"other", 2);
        let e = env(&p, &p, true, OperationKind::Copy);
        let mut it = item("a", "b", Kind::File, 4);
        it.resolution = Some(ConflictChoice::Replace);
        assert_eq!(run_item(&e, &job(it)).await.unwrap(), Outcome::Done);
        assert_eq!(p.read_file("b").unwrap(), b"data");
    }

    #[test]
    fn modes_are_kept_only_where_both_sides_have_them() {
        let with = MemoryProvider::default();
        let without = plain();
        let mut src = Entry::new(b"f", Kind::File);
        src.mode = Some(0o600);
        for (a, b) in [(&with, &without), (&without, &with)] {
            let mut e = env(a, b, false, OperationKind::Copy);
            e.options.preserve_mode = true;
            assert_eq!(wanted_mode(&e, &src, WriteMode::default()), None);
        }
        let mut e = env(&with, &with, false, OperationKind::Copy);
        e.options.preserve_mode = true;
        assert_eq!(wanted_mode(&e, &src, WriteMode::default()), Some(0o600));
    }

    #[tokio::test]
    async fn a_checksum_one_side_cannot_make_for_this_file_skips_the_check() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        src.fail_next("checksum", "a", Error::kind(ErrorKind::Unsupported));
        let e = env(&src, &dst, false, OperationKind::Move);
        assert_eq!(
            run_item(&e, &job(item("a", "a", Kind::File, 4))).await.unwrap(),
            Outcome::Done
        );
        assert!(!src.exists("a"));
    }

    fn dated(ms: i64) -> Entry {
        let mut e = Entry::new(b"f", Kind::File);
        e.modified = Some(ms_to_system_time(ms));
        e
    }

    #[tokio::test]
    async fn a_written_file_gets_the_source_date_it_lacks() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        dst.add_file("f", b"x", 1000);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let plan = item("f", "f", Kind::File, 1);
        apply_attributes(
            &e,
            &vp("f"),
            &dated(1000),
            &plan,
            &dated(7000),
            WriteMode::default(),
        )
        .await
        .unwrap();
        let now = dst.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
        assert_eq!(now.modified_ms(), Some(7000));
    }

    #[tokio::test]
    async fn a_written_file_that_has_the_source_date_is_left_alone() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        dst.add_file("f", b"x", 7000);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let plan = item("f", "f", Kind::File, 1);
        apply_attributes(
            &e,
            &vp("f"),
            &dated(7000),
            &plan,
            &dated(7000),
            WriteMode::default(),
        )
        .await
        .unwrap();
        assert!(!dst.calls().iter().any(|c| c.starts_with("set_attributes")));
    }

    #[tokio::test]
    async fn a_written_file_gets_the_source_mode_it_lacks() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        dst.add_file("f", b"x", 7000);
        let mut e = env(&src, &dst, false, OperationKind::Copy);
        e.options.preserve_mode = true;
        let plan = item("f", "f", Kind::File, 1);
        let mut got = dated(7000);
        got.mode = Some(0o644);
        let mut from = dated(7000);
        from.mode = Some(0o600);
        apply_attributes(&e, &vp("f"), &got, &plan, &from, WriteMode::default())
            .await
            .unwrap();
        let now = dst.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
        assert_eq!(now.mode, Some(0o600));
        dst.clear_calls();
        from.mode = Some(0o644);
        apply_attributes(&e, &vp("f"), &got, &plan, &from, WriteMode::default())
            .await
            .unwrap();
        assert!(!dst.calls().iter().any(|c| c.starts_with("set_attributes")));
    }

    #[tokio::test]
    async fn dates_a_destination_refuses_are_let_go_but_other_failures_are_not() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        dst.add_file("f", b"x", 1000);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let plan = item("f", "f", Kind::File, 1);
        for (kind, fails) in [
            (ErrorKind::Unsupported, false),
            (ErrorKind::PermissionDenied, false),
            (ErrorKind::Io, true),
        ] {
            dst.fail_next("set_attributes", "f", Error::kind(kind));
            let r = apply_attributes(
                &e,
                &vp("f"),
                &dated(1000),
                &plan,
                &dated(7000),
                WriteMode::default(),
            )
            .await;
            assert_eq!(r.map_err(|e| e.kind).err(), fails.then_some(kind), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn a_check_that_fails_on_the_way_keeps_the_partial_file_for_next_time() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let j = job(item("a", "a", Kind::File, 4));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.fail_next("checksum", &temp, Error::kind(ErrorKind::ConnectionLost));
        let e = env(&src, &dst, false, OperationKind::Move);
        assert_eq!(
            run_item(&e, &j).await.unwrap_err().kind,
            ErrorKind::ConnectionLost
        );
        assert!(dst.exists(&temp));
        assert!(src.exists("a"));
    }

    #[tokio::test]
    async fn a_twin_that_appears_while_a_folder_is_made_is_asked_about() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_dir("F");
        let twin = dst.clone();
        dst.call_on_next("make_dir", "F", move || twin.add_file("F", b"x", 1));
        let e = env(&src, &dst, false, OperationKind::Copy);
        let out = run_item(&e, &job(item("F", "F", Kind::Dir, 0))).await.unwrap();
        assert!(matches!(out, Outcome::Ask(_)), "{out:?}");
    }

    #[tokio::test]
    async fn a_folder_that_cannot_be_made_fails_even_with_a_twin_in_the_way() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_dir("F");
        let twin = dst.clone();
        dst.call_on_next("make_dir", "F", move || twin.add_file("F", b"x", 1));
        dst.fail_next("make_dir", "F", Error::kind(ErrorKind::Io));
        let e = env(&src, &dst, false, OperationKind::Copy);
        let err = run_item(&e, &job(item("F", "F", Kind::Dir, 0)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
    }

    #[tokio::test]
    async fn a_folder_a_resumed_copy_made_is_finished_even_once_its_source_is_gone() {
        let (src, dst) = (plain(), plain());
        dst.add_dir("d/F");
        let e = env(&src, &dst, false, OperationKind::Copy);
        let mut it = item("F", "d/F", Kind::Dir, 0);
        it.size = None;
        assert_eq!(run_item(&e, &resumed(it)).await.unwrap(), Outcome::Done);
    }

    struct RefusingTrash;

    #[async_trait::async_trait]
    impl Trasher for RefusingTrash {
        async fn trash(&self, _uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            Err(Error::kind(ErrorKind::PermissionDenied))
        }
    }

    #[tokio::test]
    async fn a_trash_that_refuses_an_item_already_gone_still_reports_it() {
        let p = MemoryProvider::default();
        let mut e = env(&p, &p, true, OperationKind::Delete);
        e.options.trash = true;
        e.trasher = Some(Arc::new(RefusingTrash));
        let err = run_item(&e, &job(item("gone", "gone", Kind::File, 1)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn removing_a_tree_lets_folders_already_gone_go_but_not_refusals() {
        let p = MemoryProvider::default();
        p.add_file("d/sub/f", b"x", 1);
        p.fail_next("remove_dir", "d", Error::kind(ErrorKind::NotFound));
        remove_tree(&p, &vp("d"), true).await.unwrap();
        assert!(!p.exists("d/sub"));
        p.add_file("e/sub/f", b"x", 1);
        p.fail_next("remove_dir", "e/sub", Error::kind(ErrorKind::PermissionDenied));
        assert_eq!(
            remove_tree(&p, &vp("e"), true).await.unwrap_err().kind,
            ErrorKind::PermissionDenied
        );
        assert!(p.exists("e/sub"));
    }

    #[test]
    fn digest_comparison() {
        digests_match(b"ab", b"ab").unwrap();
        assert_eq!(digests_match(b"ab", b"ac").unwrap_err().kind, ErrorKind::Io);
    }

    #[test]
    fn progress_halves_and_clamps() {
        let seen = Arc::new(AtomicU64::new(0));
        let s2 = Arc::clone(&seen);
        let report: ProgressSink = Arc::new(move |d, _| s2.store(d, Ordering::SeqCst));
        let (down, up) = phase_sinks(&report, 10, Some(100));
        down(100, Some(100));
        assert_eq!(seen.load(Ordering::SeqCst), 55);
        up(50, Some(100));
        assert_eq!(seen.load(Ordering::SeqCst), 75);
        up(500, Some(100));
        assert_eq!(seen.load(Ordering::SeqCst), 100);
        down(0, None);
        assert_eq!(seen.load(Ordering::SeqCst), 55, "never below the committed base");
        assert_eq!(clamp_to(7, None), 7);
    }

    #[tokio::test]
    async fn generic_copy_goes_through_a_temp_name_and_preserves_mtime() {
        let (src, dst) = (MemoryProvider::default(), plain());
        src.add_file("f", b"hello", 5000);
        let j = job(item("f", "out/f", Kind::File, 5));
        dst.add_dir("out");
        let e = env(&src, &dst, false, OperationKind::Copy);
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
        assert_eq!(dst.read_file("out/f").unwrap(), b"hello");
        assert!(src.exists("f"));
        let calls = dst.calls().join("|");
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        assert!(calls.contains(&format!("upload_from out/{temp}")), "{calls}");
        assert!(calls.contains(&format!("rename out/{temp}")), "{calls}");
        assert!(!dst.exists(&format!("out/{temp}")));
        let m = dst.stat(&vp("out/f"), false, Lane::Bulk).await.unwrap();
        assert_eq!(m.modified_ms(), Some(5000));
    }

    fn replacing(mut plan: PlanItem) -> PlanItem {
        plan.resolution = Some(ConflictChoice::Replace);
        plan
    }

    fn changes(p: &MemoryProvider) -> Vec<String> {
        let names = ["upload_from", "rename", "server_copy", "remove_file"];
        let made = |c: &String| names.iter().any(|n| c.starts_with(n));
        p.calls().into_iter().filter(made).collect()
    }

    #[tokio::test]
    async fn a_file_is_replaced_in_place_where_an_upload_is_atomic() {
        let src = MemoryProvider::default();
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::ATOMIC_PUT]));
        src.add_file("f", b"abc", 1);
        dst.add_file("f", b"old one", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = job(replacing(item("f", "f", Kind::File, 3)));
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
        assert_eq!(dst.read_file("f").unwrap(), b"abc");
        assert_eq!(changes(&dst), ["upload_from f"]);
    }

    #[tokio::test]
    async fn a_new_file_goes_through_a_temp_name_even_where_an_upload_is_atomic() {
        let src = MemoryProvider::default();
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::ATOMIC_PUT]));
        src.add_file("f", b"abc", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = job(item("f", "f", Kind::File, 3));
        run_item(&e, &j).await.unwrap();
        assert_eq!(dst.read_file("f").unwrap(), b"abc");
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        let made = changes(&dst).join("|");
        assert!(made.contains(&format!("upload_from {temp}")), "{made}");
        assert!(made.contains(&format!("rename {temp}")), "{made}");
    }

    #[tokio::test]
    async fn a_server_side_copy_over_a_file_goes_through_a_temp_name() {
        let p = MemoryProvider::new(Capabilities::with(&[
            cap::WRITE,
            cap::ATOMIC_PUT,
            cap::SERVER_COPY,
        ]));
        p.add_file("a", b"new", 1);
        p.add_file("b", b"old", 1);
        let e = env(&p, &p, true, OperationKind::Copy);
        let j = job(replacing(item("a", "b", Kind::File, 3)));
        run_item(&e, &j).await.unwrap();
        assert_eq!(p.read_file("b").unwrap(), b"new");
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        let made = changes(&p).join("|");
        assert!(made.contains(&format!("rename {temp}")), "{made}");
        assert!(!p.exists(&temp));
    }

    #[tokio::test]
    async fn a_file_cancelled_before_its_last_step_never_reaches_its_name() {
        let src = MemoryProvider::default();
        src.add_file("a", b"new", 1);
        let dst = MemoryProvider::default();
        dst.add_file("b", b"old", 1);
        let mut e = env(&src, &dst, false, OperationKind::Copy);
        e.commit = Arc::new(|_| false);
        let err = run_item(&e, &job(replacing(item("a", "b", Kind::File, 3))))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Canceled);
        assert_eq!(dst.read_file("b").unwrap(), b"old");
    }

    #[tokio::test]
    async fn a_cancelled_move_on_one_server_renames_nothing() {
        let p = MemoryProvider::default();
        p.add_file("a", b"data", 1);
        let mut e = env(&p, &p, true, OperationKind::Move);
        e.commit = Arc::new(|_| false);
        let err = run_item(&e, &job(item("a", "b", Kind::File, 4)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Canceled);
        assert!(p.exists("a") && !p.exists("b"));
    }

    #[tokio::test]
    async fn same_location_uses_server_copy_when_capable_and_streams_otherwise() {
        let p = MemoryProvider::default();
        p.add_file("a", b"data", 1);
        let e = env(&p, &p, true, OperationKind::Copy);
        run_item(&e, &job(item("a", "b", Kind::File, 4))).await.unwrap();
        assert_eq!(p.read_file("b").unwrap(), b"data");
        let calls = p.calls().join("|");
        assert!(calls.contains("server_copy a"), "{calls}");
        assert!(!calls.contains("upload_from"), "{calls}");

        let q = plain();
        q.add_file("a", b"data", 1);
        let e = env(&q, &q, true, OperationKind::Copy);
        run_item(&e, &job(item("a", "b", Kind::File, 4))).await.unwrap();
        assert_eq!(q.read_file("b").unwrap(), b"data");
        assert!(q.calls().join("|").contains("upload_from"));
    }

    #[tokio::test]
    async fn same_location_local_copy_reports_progress() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a"), vec![7u8; 9 << 20]).unwrap();
        let local: Arc<dyn Provider> = Arc::new(crate::provider::local::LocalProvider::new(d.path().into()));
        let seen = Arc::new(AtomicU64::new(0));
        let s2 = Arc::clone(&seen);
        let e = ItemEnv {
            src: Arc::clone(&local),
            dst: local,
            resolver: Arc::new(crate::provider::StaticResolver::default()),
            same_location: true,
            op: OperationKind::Copy,
            options: TransferOptions::default(),
            scratch_dir: d.path().join("scratch"),
            room: Room::default(),
            trasher: None,
            progress: Arc::new(move |done, _| s2.store(done, Ordering::SeqCst)),
            commit: Arc::new(|_| true),
            waiting: Arc::new(|_| ()),
            placed: Arc::new(|_| {}),
            checked: Arc::new(|_| {}),
            server_copies: ServerCopies::default(),
        };
        let out = run_item(&e, &job(item("a", "b", Kind::File, 9 << 20))).await;
        assert_eq!(out.unwrap(), Outcome::Done);
        assert_eq!(seen.load(Ordering::SeqCst), 9 << 20);
        assert!(!d.path().join("scratch").exists(), "no streaming through scratch");
    }

    fn disk_of(capacity: u64) -> Room {
        Room::new(
            0,
            Arc::new(move |fd| {
                let used = rustix::fs::fstat(fd)?.st_size.unsigned_abs();
                Ok(crate::sys::VfsInfo {
                    free: capacity.saturating_sub(used),
                    total: capacity,
                    used,
                    read_only: false,
                    name_max: 255,
                })
            }),
        )
    }

    #[tokio::test]
    async fn compressing_onto_the_phone_stops_before_it_is_full() {
        let d = tempfile::tempdir().unwrap();
        let mut seed = 9u64;
        let noise: Vec<u8> = (0..6 << 17)
            .flat_map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed.to_le_bytes()
            })
            .collect();
        let mem = plain();
        mem.add_file("film.bin", &noise, 1);
        for (on_the_phone, capacity) in [(true, 2 << 20), (true, 16 << 20), (false, 2 << 20)] {
            let out = tempfile::tempdir_in(d.path()).unwrap();
            let mut local = crate::provider::local::LocalProvider::new(out.path().to_owned());
            if on_the_phone {
                local = local.with_capability(cap::TRASH);
            }
            let packing = crate::transfer::Packing::new(
                vec![Uri::parse("lautta://mem/film.bin").unwrap()],
                crate::compress::ArchiveKind::Zip,
                None,
            );
            let mut e = env(&mem, &mem, false, OperationKind::Compress);
            e.dst = Arc::new(local);
            e.resolver =
                Arc::new(crate::provider::StaticResolver::default().with("mem", Arc::new(mem.clone())));
            e.room = disk_of(capacity);
            e.options.packing = Some(Box::new(packing));
            let done = run_item(
                &e,
                &job(item("film.bin", "film.zip", Kind::File, noise.len() as u64)),
            )
            .await;
            if on_the_phone && capacity == 2 << 20 {
                assert_eq!(done.unwrap_err().kind, ErrorKind::NoSpace);
                assert!(!out.path().join("film.zip").exists());
            } else {
                assert_eq!(done.unwrap(), Outcome::Done);
                assert!(out.path().join("film.zip").exists());
            }
        }
    }

    async fn extract_bomb(capacity: u64) -> (Result<Outcome>, MemoryProvider, tempfile::TempDir) {
        use std::io::Write as _;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        w.start_file("bomb.bin", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(&vec![0u8; 8 << 20]).unwrap();
        let zip = w.finish().unwrap().into_inner();
        let holder = MemoryProvider::default();
        holder.add_file("a.zip", &zip, 0);
        let d = tempfile::tempdir().unwrap();
        let archive = crate::provider::archive::ArchiveProvider::open(
            Arc::new(holder),
            vp("a.zip"),
            d.path().join("archives"),
            disk_of(u64::MAX),
            None,
        )
        .await
        .unwrap();
        let dst = plain();
        dst.add_dir("out");
        let e = ItemEnv {
            src: Arc::new(archive),
            scratch_dir: d.path().join("scratch"),
            room: disk_of(capacity),
            op: OperationKind::Extract,
            ..env(&MemoryProvider::default(), &dst, false, OperationKind::Extract)
        };
        let out = run_item(&e, &job(item("bomb.bin", "out/bomb.bin", Kind::File, 8 << 20))).await;
        (out, dst, d)
    }

    type Probed = Arc<Mutex<Vec<PathBuf>>>;

    fn watched_disk(free: u64) -> (Room, Probed) {
        let probed = Probed::default();
        let seen = Arc::clone(&probed);
        let room = Room::new(
            0,
            Arc::new(move |fd| {
                use std::os::fd::AsRawFd;
                let path = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
                seen.lock().unwrap().push(path);
                Ok(crate::sys::VfsInfo {
                    free,
                    total: 1 << 40,
                    used: 0,
                    read_only: false,
                    name_max: 255,
                })
            }),
        );
        (room, probed)
    }

    fn download_to_phone(src: &MemoryProvider, room: Room) -> (ItemEnv, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("phone")).unwrap();
        let phone = crate::provider::local::LocalProvider::new(d.path().join("phone"));
        let e = ItemEnv {
            dst: Arc::new(phone),
            scratch_dir: d.path().join("scratch"),
            room,
            ..env(src, &MemoryProvider::default(), false, OperationKind::Copy)
        };
        (e, d)
    }

    #[tokio::test]
    async fn a_download_to_the_phone_goes_straight_into_place_and_checks_room_there() {
        let src = MemoryProvider::default();
        src.add_file("a", b"data", 1);
        let (room, probed) = watched_disk(1 << 30);
        let (e, d) = download_to_phone(&src, room);
        run_item(&e, &job(item("a", "b", Kind::File, 4))).await.unwrap();
        assert_eq!(std::fs::read(d.path().join("phone/b")).unwrap(), b"data");
        assert!(!d.path().join("scratch").exists(), "no copy in the cache first");
        let probed = probed.lock().unwrap().clone();
        assert_eq!(probed.len(), 1, "{probed:?}");
        assert!(probed[0].starts_with(d.path().join("phone")), "{probed:?}");
    }

    #[tokio::test]
    async fn a_download_to_a_full_phone_fails_before_reading() {
        let src = MemoryProvider::default();
        src.add_file("a", b"data", 1);
        let (room, _) = watched_disk(0);
        let (e, d) = download_to_phone(&src, room);
        let err = run_item(&e, &job(item("a", "b", Kind::File, 4)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NoSpace);
        assert!(!src.calls().iter().any(|c| c.starts_with("download_into")));
        assert!(!d.path().join("phone/b").exists());
    }

    #[tokio::test]
    async fn archive_entry_bigger_than_free_space_fails_before_the_scratch_copy() {
        let (out, dst, _d) = extract_bomb((8 << 20) - 1).await;
        assert_eq!(out.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
        assert_eq!(
            dst.calls()
                .iter()
                .filter(|c| c.starts_with("upload_from"))
                .count(),
            0
        );
        assert!(!dst.exists("out/bomb.bin"));
        let (out, dst, _d) = extract_bomb(8 << 20).await;
        assert_eq!(out.unwrap(), Outcome::Done, "a disk with room extracts it");
        assert_eq!(dst.read_file("out/bomb.bin").unwrap().len(), 8 << 20);
    }

    #[tokio::test]
    async fn same_location_move_is_a_rename() {
        let p = MemoryProvider::default();
        p.add_file("a", b"data", 1);
        let e = env(&p, &p, true, OperationKind::Move);
        run_item(&e, &job(item("a", "b", Kind::File, 4))).await.unwrap();
        assert!(!p.exists("a"));
        assert_eq!(p.read_file("b").unwrap(), b"data");
        let calls = p.calls().join("|");
        assert!(
            !calls.contains("server_copy") && !calls.contains("upload_from"),
            "{calls}"
        );
    }

    fn copy_only(mut plan: PlanItem) -> PlanItem {
        plan.keep_source = true;
        plan
    }

    #[tokio::test]
    async fn a_copy_only_file_of_a_move_in_one_place_is_copied_not_renamed() {
        let p = MemoryProvider::default();
        p.add_file("a", b"data", 1);
        let e = env(&p, &p, true, OperationKind::Move);
        run_item(&e, &job(copy_only(item("a", "b", Kind::File, 4))))
            .await
            .unwrap();
        assert_eq!(p.read_file("a").as_deref(), Some(&b"data"[..]));
        assert_eq!(p.read_file("b").as_deref(), Some(&b"data"[..]));
    }

    #[tokio::test]
    async fn a_copy_only_file_of_a_move_elsewhere_keeps_its_source() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let e = env(&src, &dst, false, OperationKind::Move);
        run_item(&e, &job(copy_only(item("a", "a", Kind::File, 4))))
            .await
            .unwrap();
        assert_eq!(src.read_file("a").as_deref(), Some(&b"data"[..]));
        assert_eq!(dst.read_file("a").as_deref(), Some(&b"data"[..]));
    }

    #[tokio::test]
    async fn a_copy_only_folder_of_a_move_in_one_place_is_made_not_renamed() {
        let p = MemoryProvider::default();
        p.add_file("d/x", b"data", 1);
        let e = env(&p, &p, true, OperationKind::Move);
        let outcome = run_item(&e, &job(copy_only(item("d", "e", Kind::Dir, 0))))
            .await
            .unwrap();
        assert_eq!(outcome, Outcome::Done, "its files follow one by one");
        assert!(p.exists("d/x"));
        assert!(p.exists("e"));
    }

    #[tokio::test]
    async fn rename_that_crosses_devices_falls_back_to_copy_then_delete() {
        let p = MemoryProvider::default();
        p.add_file("a", b"data", 1);
        p.fail_next("rename", "a", Error::kind(ErrorKind::CrossesDevice));
        let e = env(&p, &p, true, OperationKind::Move);
        run_item(&e, &job(item("a", "b", Kind::File, 4))).await.unwrap();
        assert!(!p.exists("a"));
        assert_eq!(p.read_file("b").unwrap(), b"data");
    }

    #[tokio::test]
    async fn a_file_too_large_for_the_drive_is_refused_before_a_byte_is_written() {
        for (size, fits) in [(5, true), (6, false)] {
            let src = MemoryProvider::default();
            src.add_file("a", &vec![b'x'; size], 1);
            let mut caps = Capabilities::with(&[cap::WRITE]);
            caps.max_file_bytes = Some(5);
            let dst = MemoryProvider::new(caps);
            let e = env(&src, &dst, false, OperationKind::Copy);
            let out = run_item(&e, &job(item("a", "b", Kind::File, size as u64))).await;
            assert_eq!(dst.exists("b"), fits);
            if !fits {
                assert_eq!(out.unwrap_err().kind, ErrorKind::FileTooLarge);
                let calls = dst.calls();
                assert!(calls.iter().all(|c| c.starts_with("stat")), "{calls:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_file_is_copied_when_a_server_refuses_its_rename_without_saying_why() {
        for replace in [false, true] {
            let p = MemoryProvider::default();
            p.add_file("a", b"data", 1);
            let mut it = item("a", "b", Kind::File, 4);
            if replace {
                p.add_file("b", b"old", 1);
                it.resolution = Some(ConflictChoice::Replace);
            }
            p.fail_next("rename", "a", Error::kind(ErrorKind::ProtocolError));
            let e = env(&p, &p, true, OperationKind::Move);
            run_item(&e, &job(it)).await.unwrap();
            assert!(!p.exists("a"));
            assert_eq!(p.read_file("b").unwrap(), b"data");
        }
    }

    #[tokio::test]
    async fn a_refused_rename_is_an_error_when_the_file_is_gone_or_the_name_was_taken_meanwhile() {
        for (gone, taken) in [(true, false), (false, true)] {
            let p = MemoryProvider::default();
            p.add_file("a", b"data", 1);
            p.fail_next("rename", "a", Error::kind(ErrorKind::ProtocolError));
            let meanwhile = p.clone();
            p.call_on_next("rename", "a", move || {
                if gone {
                    meanwhile.fail_next("stat", "a", Error::kind(ErrorKind::NotFound));
                }
                if taken {
                    meanwhile.add_file("b", b"other", 1);
                }
            });
            let e = env(&p, &p, true, OperationKind::Move);
            let out = run_item(&e, &job(item("a", "b", Kind::File, 4))).await;
            assert_eq!(out.unwrap_err().kind, ErrorKind::ProtocolError);
            assert_eq!(p.exists("b"), taken);
        }
    }

    fn at_home(p: &MemoryProvider) -> ItemEnv {
        let resolver = crate::provider::StaticResolver::default()
            .with("a", Arc::new(p.clone()))
            .with("b", Arc::new(p.clone()));
        ItemEnv {
            resolver: Arc::new(resolver),
            ..env(p, p, true, OperationKind::Move)
        }
    }

    fn unpacked(out: Result<Outcome>) -> Vec<(String, String, Kind)> {
        match out {
            Ok(Outcome::Unpacked(items)) => items
                .iter()
                .map(|i| (i.src.path.display(), i.dst.path.display(), i.kind))
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_folder_whose_rename_is_refused_is_made_and_hands_back_its_contents() {
        for kind in [
            ErrorKind::CrossesDevice,
            ErrorKind::Unsupported,
            ErrorKind::ProtocolError,
        ] {
            let p = MemoryProvider::default();
            p.add_file("d/sub/f", b"data", 1);
            p.fail_next("rename", "d", Error::kind(kind));
            let out = run_item(&at_home(&p), &job(item("d", "e", Kind::Dir, 0))).await;
            assert_eq!(
                unpacked(out),
                [
                    ("d/sub".into(), "e/sub".into(), Kind::Dir),
                    ("d/sub/f".into(), "e/sub/f".into(), Kind::File),
                ]
            );
            assert!(p.exists("d/sub/f"));
            assert!(p.exists("e"));
        }
    }

    #[tokio::test]
    async fn a_followed_folder_link_that_cannot_be_renamed_stays_where_it_is() {
        let p = MemoryProvider::default();
        p.add_file("d/f", b"data", 1);
        p.fail_next("rename", "d", Error::kind(ErrorKind::CrossesDevice));
        let mut it = item("d", "e", Kind::Dir, 0);
        it.link_target = Some(b"/elsewhere".to_vec());
        let out = run_item(&at_home(&p), &job(it)).await;
        assert_eq!(out.unwrap_err().kind, ErrorKind::Unsupported);
        assert!(p.exists("d/f"));
        assert!(!p.exists("e"));
    }

    #[tokio::test]
    async fn a_folder_whose_rename_crosses_devices_is_made_when_empty_or_its_children_are_planned() {
        for (children_planned, file) in [(false, None), (true, Some("d/f"))] {
            let p = MemoryProvider::default();
            p.add_dir("d");
            if let Some(f) = file {
                p.add_file(f, b"data", 1);
            }
            p.fail_next("rename", "d", Error::kind(ErrorKind::CrossesDevice));
            let j = ItemJob {
                children_planned,
                ..job(item("d", "e", Kind::Dir, 0))
            };
            assert_eq!(run_item(&at_home(&p), &j).await.unwrap(), Outcome::Done);
            assert!(p.exists("e"));
        }
    }

    #[tokio::test]
    async fn merging_a_folder_moved_within_one_place_hands_back_contents_nobody_planned() {
        for children_planned in [false, true] {
            let p = MemoryProvider::default();
            p.add_file("d/f", b"data", 1);
            p.add_dir("e");
            let mut it = item("d", "e", Kind::Dir, 0);
            it.resolution = Some(ConflictChoice::Merge);
            let j = ItemJob {
                children_planned,
                ..job(it)
            };
            let out = run_item(&at_home(&p), &j).await;
            if children_planned {
                assert_eq!(out.unwrap(), Outcome::Done);
            } else {
                assert_eq!(unpacked(out), [("d/f".into(), "e/f".into(), Kind::File)]);
            }
            assert!(p.exists("d/f"));
        }
    }

    #[tokio::test]
    async fn replacing_a_file_with_a_link_that_cannot_be_made_keeps_the_file() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_symlink("l", "target");
        dst.add_file("l", b"keep me", 1);
        let mut it = item("l", "l", Kind::Symlink, 0);
        it.resolution = Some(ConflictChoice::Replace);
        let j = job(it);
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.fail_next("make_symlink", &temp, Error::kind(ErrorKind::PermissionDenied));
        let e = env(&src, &dst, false, OperationKind::Copy);
        let out = run_item(&e, &j).await;
        assert_eq!(out.unwrap_err().kind, ErrorKind::PermissionDenied);
        assert_eq!(dst.read_file("l").as_deref(), Some(&b"keep me"[..]));
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
        assert_eq!(dst.read_link(&vp("l")).await.unwrap(), b"target");
        assert!(!dst.exists(&temp));
    }

    #[tokio::test]
    async fn cross_location_move_copies_verifies_and_deletes_the_source() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let e = env(&src, &dst, false, OperationKind::Move);
        run_item(&e, &job(item("a", "a", Kind::File, 4))).await.unwrap();
        assert!(!src.exists("a"));
        assert_eq!(dst.read_file("a").unwrap(), b"data");
        let sums: Vec<String> = src
            .calls()
            .into_iter()
            .chain(dst.calls())
            .filter(|c| c.starts_with("checksum"))
            .collect();
        assert_eq!(sums.len(), 2, "both sides were summed: {sums:?}");
    }

    #[tokio::test]
    async fn a_moved_file_already_in_place_only_has_its_source_removed() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 5000);
        dst.add_file("a", b"data", 1);
        let e = env(&src, &dst, false, OperationKind::Move);
        let j = ItemJob {
            placed: true,
            ..job(item("a", "a", Kind::File, 4))
        };
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
        assert!(!src.exists("a"));
        assert_eq!(dst.calls(), ["stat a", "sync a"]);
        assert!(!src
            .calls()
            .iter()
            .any(|c| c.starts_with("open_read") || c.starts_with("checksum")));
    }

    #[tokio::test]
    async fn a_moved_file_changed_on_either_side_since_keeps_its_source() {
        for (source, mtime_ms, placed) in [
            (&b"newer"[..], 5000, Some(&b"data"[..])),
            (b"more", 6000, Some(b"data")),
            (b"data", 5000, Some(b"cut")),
            (b"data", 5000, None),
        ] {
            let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
            src.add_file("a", source, mtime_ms);
            if let Some(bytes) = placed {
                dst.add_file("a", bytes, 1);
            }
            let e = env(&src, &dst, false, OperationKind::Move);
            let j = ItemJob {
                placed: true,
                ..job(item("a", "a", Kind::File, 4))
            };
            let kind = run_item(&e, &j).await.unwrap_err().kind;
            let expected = placed.map_or(ErrorKind::NotFound, |_| ErrorKind::SourceChanged);
            assert_eq!(kind, expected);
            assert_eq!(src.read_file("a").unwrap(), source);
        }
    }

    #[tokio::test]
    async fn a_moved_file_whose_source_cannot_be_checked_keeps_it() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 5000);
        dst.add_file("a", b"data", 1);
        src.fail_next("stat", "a", Error::kind(ErrorKind::TimedOut));
        let e = env(&src, &dst, false, OperationKind::Move);
        let j = ItemJob {
            placed: true,
            ..job(item("a", "a", Kind::File, 4))
        };
        assert_eq!(run_item(&e, &j).await.unwrap_err().kind, ErrorKind::TimedOut);
        assert!(src.exists("a"));
    }

    #[tokio::test]
    async fn a_moved_file_whose_source_is_gone_already_is_done() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        dst.add_file("a", b"data", 1);
        let e = env(&src, &dst, false, OperationKind::Move);
        let j = ItemJob {
            placed: true,
            ..job(item("a", "a", Kind::File, 4))
        };
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
    }

    #[tokio::test]
    async fn a_copied_file_marked_in_place_keeps_its_source() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = ItemJob {
            placed: true,
            ..job(item("a", "a", Kind::File, 4))
        };
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
        assert!(src.exists("a"));
        assert_eq!(dst.read_file("a").unwrap(), b"data");
    }

    #[tokio::test]
    async fn a_move_reports_the_file_in_place_before_it_removes_the_source() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let seen = Arc::new(Mutex::new(None));
        let (s2, d2, out) = (src.clone(), dst.clone(), Arc::clone(&seen));
        let e = ItemEnv {
            placed: Arc::new(move |_| {
                *out.lock().unwrap() = Some((s2.exists("a"), d2.read_file("a")));
            }),
            ..env(&src, &dst, false, OperationKind::Move)
        };
        run_item(&e, &job(item("a", "a", Kind::File, 4))).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), Some((true, Some(b"data".to_vec()))));
        let copy = env(&src, &dst, false, OperationKind::Copy);
        src.add_file("b", b"data", 1);
        let told = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let t2 = Arc::clone(&told);
        let copy = ItemEnv {
            placed: Arc::new(move |_| t2.store(true, Ordering::SeqCst)),
            ..copy
        };
        run_item(&copy, &job(item("b", "b", Kind::File, 4)))
            .await
            .unwrap();
        assert!(!told.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_move_keeps_the_source_until_the_copy_is_on_storage() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        dst.fail_next("sync", "a", Error::kind(ErrorKind::Io));
        let e = env(&src, &dst, false, OperationKind::Move);
        let err = run_item(&e, &job(item("a", "a", Kind::File, 4)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert_eq!(src.read_file("a").as_deref(), Some(&b"data"[..]));
    }

    #[tokio::test]
    async fn a_copy_does_not_wait_for_storage() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        run_item(&e, &job(item("a", "a", Kind::File, 4))).await.unwrap();
        assert!(!dst.calls().iter().any(|c| c.starts_with("sync")));
    }

    #[tokio::test]
    async fn copy_verifies_checksums_only_when_enabled() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        let mut e = env(&src, &dst, false, OperationKind::Copy);
        run_item(&e, &job(item("a", "a", Kind::File, 4))).await.unwrap();
        assert!(!dst.calls().iter().any(|c| c.starts_with("checksum")));
        e.options.verify_checksums = true;
        run_item(&e, &job(item("a", "c", Kind::File, 4))).await.unwrap();
        assert!(dst.calls().iter().any(|c| c.starts_with("checksum")));
    }

    #[tokio::test]
    async fn checksum_is_skipped_when_a_side_cannot_do_it() {
        let src = MemoryProvider::default();
        let dst = plain();
        src.add_file("a", b"data", 1);
        let mut e = env(&src, &dst, false, OperationKind::Move);
        e.options.verify_checksums = true;
        run_item(&e, &job(item("a", "a", Kind::File, 4))).await.unwrap();
        assert!(!src.exists("a"));
        assert!(!src.calls().iter().any(|c| c.starts_with("checksum")));
    }

    #[tokio::test]
    async fn a_checksum_error_fails_the_item_and_keeps_the_source() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("a", b"data", 1);
        src.fail_next("checksum", "a", Error::kind(ErrorKind::TimedOut));
        let e = env(&src, &dst, false, OperationKind::Move);
        let err = run_item(&e, &job(item("a", "a", Kind::File, 4)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::TimedOut);
        assert!(src.exists("a"), "never delete before verification");
    }

    #[tokio::test]
    async fn resumes_from_the_partial_temp_file() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("big", b"0123456789", 5000);
        let j = job(item("big", "big", Kind::File, 10));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.add_file(&temp, b"ABCD", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        run_item(&e, &j).await.unwrap();
        assert_eq!(dst.read_file("big").unwrap(), b"ABCD456789");
        assert!(!dst.exists(&temp));
    }

    #[tokio::test]
    async fn a_fresh_copy_does_not_continue_a_stale_partial_of_another_file() {
        for stale in [&b"OLD"[..], b"OLD content"] {
            let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
            src.add_file("f", b"new content", 5000);
            let j = ItemJob {
                fresh: true,
                ..job(item("f", "f", Kind::File, 11))
            };
            let temp = String::from_utf8(j.temp_name.clone()).unwrap();
            dst.add_file(&temp, stale, 1);
            let e = env(&src, &dst, false, OperationKind::Copy);
            run_item(&e, &j).await.unwrap();
            assert_eq!(dst.read_file("f").unwrap(), b"new content");
            assert!(!dst.exists(&temp));
        }
    }

    #[tokio::test]
    async fn a_partial_is_not_continued_once_its_source_changed() {
        for (size, mtime_ms) in [(11, 6000), (12, 5000)] {
            let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
            src.add_file("f", &b"new content!"[..size], mtime_ms);
            let j = job(item("f", "f", Kind::File, 11));
            let temp = String::from_utf8(j.temp_name.clone()).unwrap();
            dst.add_file(&temp, b"old c", 1);
            let e = env(&src, &dst, false, OperationKind::Copy);
            run_item(&e, &j).await.unwrap();
            assert_eq!(dst.read_file("f").unwrap(), &b"new content!"[..size]);
        }
    }

    #[tokio::test]
    async fn restarts_when_the_destination_cannot_resume() {
        let src = MemoryProvider::default();
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE]));
        src.add_file("big", b"0123456789", 1);
        let j = job(item("big", "big", Kind::File, 10));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.add_file(&temp, b"XXXX", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        run_item(&e, &j).await.unwrap();
        assert_eq!(dst.read_file("big").unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn an_oversized_or_complete_partial_is_handled() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"0123", 5000);
        let j = job(item("f", "f", Kind::File, 4));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.add_file(&temp, b"0123456", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        run_item(&e, &j).await.unwrap();
        assert_eq!(dst.read_file("f").unwrap(), b"0123");

        let j = job(item("f", "g", Kind::File, 4));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.add_file(&temp, b"0123", 1);
        run_item(&e, &j).await.unwrap();
        assert_eq!(dst.read_file("g").unwrap(), b"0123");
        let uploads_after = dst
            .calls()
            .iter()
            .filter(|c| c.starts_with("upload_from"))
            .count();
        assert_eq!(uploads_after, 1, "a complete partial is not uploaded again");
    }

    #[tokio::test]
    async fn existing_destination_asks_and_never_overwrites() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"new", 1);
        dst.add_file("f", b"old", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let out = run_item(&e, &fresh(item("f", "f", Kind::File, 3))).await.unwrap();
        assert!(matches!(out, Outcome::Ask(_)));
        assert_eq!(dst.read_file("f").unwrap(), b"old");
    }

    #[tokio::test]
    async fn resolutions_replace_skip_keep_both() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"new", 1);
        dst.add_file("f", b"old", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let with = |c| {
            let mut p = item("f", "f", Kind::File, 3);
            p.resolution = Some(c);
            job(p)
        };
        assert_eq!(
            run_item(&e, &with(ConflictChoice::Skip)).await.unwrap(),
            Outcome::Skipped
        );
        assert_eq!(dst.read_file("f").unwrap(), b"old");
        let Outcome::KeepBoth(u) = run_item(&e, &with(ConflictChoice::KeepBoth)).await.unwrap() else {
            panic!("keep both");
        };
        assert_eq!(u.path.display(), "f 2");
        dst.add_file("f 2", b"", 1);
        let Outcome::KeepBoth(u) = run_item(&e, &with(ConflictChoice::KeepBoth)).await.unwrap() else {
            panic!("keep both");
        };
        assert_eq!(u.path.display(), "f 3");
        assert_eq!(
            run_item(&e, &with(ConflictChoice::Replace)).await.unwrap(),
            Outcome::Done
        );
        assert_eq!(dst.read_file("f").unwrap(), b"new");
    }

    #[tokio::test]
    async fn resume_in_place_continues_the_destination_file() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"0123456789", 1);
        dst.add_file("f", b"0123", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let mut p = item("f", "f", Kind::File, 10);
        p.resolution = Some(ConflictChoice::Resume);
        assert_eq!(run_item(&e, &job(p)).await.unwrap(), Outcome::Done);
        assert_eq!(dst.read_file("f").unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn a_race_at_the_final_rename_becomes_a_question() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"new", 1);
        let j = job(item("f", "f", Kind::File, 3));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.fail_next("stat", "f", Error::kind(ErrorKind::NotFound));
        dst.fail_next("rename", &temp, Error::kind(ErrorKind::AlreadyExists));
        dst.add_file("f", b"appeared", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        assert!(matches!(run_item(&e, &j).await.unwrap(), Outcome::Ask(_)));
        assert_eq!(dst.read_file("f").unwrap(), b"appeared");
    }

    #[tokio::test]
    async fn already_exists_from_the_final_rename_without_a_visible_file_asks() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"new", 1);
        let j = job(item("f", "f", Kind::File, 3));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.fail_next("rename", &temp, Error::kind(ErrorKind::AlreadyExists));
        let e = env(&src, &dst, false, OperationKind::Copy);
        let Outcome::Ask(c) = run_item(&e, &j).await.unwrap() else {
            panic!("expected a question");
        };
        assert!(!c.resumable);
        assert!(!dst.exists(&temp));
    }

    #[tokio::test]
    async fn folders_symlinks_and_merge() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        let e = env(&src, &dst, false, OperationKind::Copy);
        assert_eq!(
            run_item(&e, &job(item("d", "d", Kind::Dir, 0))).await.unwrap(),
            Outcome::Done
        );
        assert!(dst.exists("d"));
        assert!(matches!(
            run_item(&e, &fresh(item("d", "d", Kind::Dir, 0))).await.unwrap(),
            Outcome::Ask(_)
        ));
        let mut merge = item("d", "d", Kind::Dir, 0);
        merge.resolution = Some(ConflictChoice::Merge);
        assert_eq!(run_item(&e, &job(merge)).await.unwrap(), Outcome::Done);

        src.add_symlink("l", "target");
        let mut link = item("l", "d/l", Kind::Symlink, 0);
        link.link_target = Some(b"target".to_vec());
        assert_eq!(run_item(&e, &job(link)).await.unwrap(), Outcome::Done);
        assert_eq!(
            dst.stat(&vp("d/l"), false, Lane::Bulk).await.unwrap().kind,
            Kind::Symlink
        );
        let read = job(item("l", "d/l2", Kind::Symlink, 0));
        run_item(&e, &read).await.unwrap();
        assert!(dst.exists("d/l2"));

        let special = item("s", "s", Kind::Special, 0);
        assert_eq!(
            run_item(&e, &job(special)).await.unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }

    #[tokio::test]
    async fn same_location_folder_move_is_one_rename() {
        let p = MemoryProvider::default();
        p.add_file("d/f", b"x", 1);
        let e = env(&p, &p, true, OperationKind::Move);
        let mut it = item("d", "e", Kind::Dir, 0);
        it.dst = Uri::new("a", vp("e"));
        assert_eq!(run_item(&e, &job(it)).await.unwrap(), Outcome::Subtree);
        assert!(p.exists("e/f") && !p.exists("d"));
    }

    #[tokio::test]
    async fn symlink_move_removes_the_source_link() {
        let p = MemoryProvider::default();
        let q = MemoryProvider::default();
        p.add_symlink("l", "t");
        let e = env(&p, &q, false, OperationKind::Move);
        run_item(&e, &job(item("l", "l", Kind::Symlink, 0)))
            .await
            .unwrap();
        assert!(!p.exists("l") && q.exists("l"));
    }

    #[tokio::test]
    async fn deletes_children_first_and_tolerates_missing() {
        let p = MemoryProvider::default();
        p.add_file("d/f", b"x", 1);
        let e = env(&p, &p, true, OperationKind::Delete);
        let file = job(item("d/f", "d/f", Kind::File, 1));
        assert_eq!(run_item(&e, &file).await.unwrap(), Outcome::Done);
        assert_eq!(run_item(&e, &file).await.unwrap(), Outcome::Done);
        let dir = job(item("d", "d", Kind::Dir, 0));
        assert_eq!(run_item(&e, &dir).await.unwrap(), Outcome::Done);
        assert!(!p.exists("d"));
        p.add_file("d/f", b"x", 1);
        assert_eq!(
            run_item(&e, &dir).await.unwrap_err().kind,
            ErrorKind::DirectoryNotEmpty
        );
    }

    fn phone(caps: &[&str]) -> MemoryProvider {
        MemoryProvider::new(Capabilities::with(&[&[cap::WRITE, cap::TRASH], caps].concat()))
    }

    fn on_disk(name: &str, caps: &[&str]) -> (tempfile::TempDir, crate::provider::local::LocalProvider) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(name), [1; 100]).unwrap();
        let local = crate::provider::local::LocalProvider::new(d.path().to_owned());
        let local = caps.iter().fold(local, |l, c| l.with_capability(c));
        (d, local)
    }

    #[tokio::test]
    async fn a_copy_onto_the_phone_leaves_some_space_free() {
        let (_d, card) = on_disk("f", &[]);
        for same in [false, true] {
            let p = phone(&[cap::SERVER_COPY]);
            p.add_file("f", &[1; 100], 1);
            let mut e = env(&p, &p, same, OperationKind::Copy);
            if !same {
                e.src = Arc::new(card.clone());
            }
            let it = job(item("f", "g", Kind::File, 100));
            p.set_free(121);
            let err = run_item(&e, &it).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NoSpace, "within the phone: {same}");
            assert!(!p.exists("g"));
            p.set_free(122);
            run_item(&e, &it).await.unwrap();
            assert_eq!(p.read_file("g").unwrap(), [1; 100]);
        }
    }

    async fn until_asked(asked: impl Fn() -> usize) {
        crate::wait::eventually("a second look at the free space", || asked() == 2).await;
    }

    #[tokio::test]
    async fn two_copies_onto_the_phone_do_not_count_on_the_same_free_space() {
        let (_d, card) = on_disk("f", &[]);
        for (free, written, fits) in [(150, 0, false), (200, 0, true), (150, 50, true)] {
            let p = phone(&[]);
            let mut e = env(&p, &p, false, OperationKind::Copy);
            e.src = Arc::new(card.clone());
            e.room = disk_of(u64::MAX);
            let (one, two) = ["g", "h"].map(|to| job(item("f", to, Kind::File, 100))).into();
            let part = String::from_utf8(one.temp_name.clone()).unwrap();
            p.report_next("upload_from", &part, written);
            let held = p.hold_next("upload_from", &part);
            p.set_free(free);
            let second = async {
                held.reached.await.unwrap();
                let release = async {
                    until_asked(|| p.calls().iter().filter(|c| c.starts_with("space")).count()).await;
                    p.set_free(free - 100);
                    held.release.send(()).unwrap();
                };
                tokio::join!(run_item(&e, &two), release).0
            };
            let (first, second) = tokio::join!(run_item(&e, &one), second);
            assert_eq!(first.unwrap(), Outcome::Done);
            assert_eq!(second.map_err(|e| e.kind).ok(), fits.then_some(Outcome::Done));
            assert_eq!((p.exists("g"), p.exists("h")), (true, fits), "{free} bytes free");
        }
    }

    #[tokio::test]
    async fn two_downloads_to_the_phone_do_not_count_on_the_same_free_space() {
        let src = MemoryProvider::default();
        for name in ["a", "b"] {
            src.add_file(name, &[1; 100], 1);
        }
        let free = Arc::new(AtomicU64::new(150));
        let asked = Arc::new(AtomicU64::new(0));
        let (left, looks) = (Arc::clone(&free), Arc::clone(&asked));
        let room = Room::new(
            0,
            Arc::new(move |_| {
                looks.fetch_add(1, Ordering::SeqCst);
                Ok(crate::sys::VfsInfo {
                    free: left.load(Ordering::SeqCst),
                    total: 1 << 40,
                    used: 0,
                    read_only: false,
                    name_max: 255,
                })
            }),
        );
        let (e, d) = download_to_phone(&src, room);
        let (one, two) = ["a", "b"].map(|n| job(item(n, n, Kind::File, 100))).into();
        let held = src.hold_next("download_into", "a");
        let second = async {
            held.reached.await.unwrap();
            let release = async {
                until_asked(|| asked.load(Ordering::SeqCst).to_usize()).await;
                free.store(50, Ordering::SeqCst);
                held.release.send(()).unwrap();
            };
            tokio::join!(run_item(&e, &two), release).0
        };
        let (first, second) = tokio::join!(run_item(&e, &one), second);
        assert_eq!(first.unwrap(), Outcome::Done);
        assert_eq!(second.unwrap_err().kind, ErrorKind::NoSpace);
        assert!(d.path().join("phone/a").exists() && !d.path().join("phone/b").exists());

        free.store(150, Ordering::SeqCst);
        let (to_card, to_phone) = ["c", "d"].map(|to| job(item("a", to, Kind::File, 100))).into();
        let phone = crate::provider::local::LocalProvider::new(d.path().join("phone"));
        let mut other = e.clone();
        other.dst = Arc::new(phone.with_capability(cap::TRASH));
        let held = src.hold_next("download_into", "a");
        let beside = async {
            held.reached.await.unwrap();
            let done = run_item(&other, &to_phone);
            let done = tokio::time::timeout(std::time::Duration::from_secs(30), done).await;
            held.release.send(()).unwrap();
            done
        };
        let (_, beside) = tokio::join!(run_item(&e, &to_card), beside);
        beside.expect("a card is another disk").unwrap();
    }

    #[tokio::test]
    async fn a_card_may_be_filled_and_moves_within_the_phone_need_no_space_left() {
        let (_d, card) = on_disk("f", &[]);
        let other_card = plain();
        other_card.set_free(100);
        let mut e = env(&other_card, &other_card, false, OperationKind::Copy);
        e.src = Arc::new(card.clone());
        let it = job(item("f", "g", Kind::File, 100));
        run_item(&e, &it).await.unwrap();

        let (documents_dir, documents) = on_disk("f", &[cap::TRASH]);
        let downloads = phone(&[]);
        downloads.set_free(100);
        let mut e = env(&downloads, &downloads, false, OperationKind::Move);
        e.src = Arc::new(documents);
        run_item(&e, &it).await.unwrap();
        assert!(downloads.exists("g") && !documents_dir.path().join("f").exists());

        let (from_card_dir, from_card) = on_disk("h", &[]);
        e.src = Arc::new(from_card);
        let err = run_item(&e, &job(item("h", "h", Kind::File, 100)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NoSpace, "a move from a card is a copy");
        assert!(from_card_dir.path().join("h").exists());
    }

    struct FakeTrash(Mutex<Vec<String>>, bool);

    #[async_trait::async_trait]
    impl Trasher for FakeTrash {
        async fn trash(&self, uri: &Uri, _how: &TrashWatch<'_>) -> Result<bool> {
            self.0.lock().unwrap().push(uri.path.display());
            Ok(self.1)
        }
    }

    #[tokio::test]
    async fn a_link_the_server_takes_for_a_full_folder_is_not_called_a_folder_that_is_not_empty() {
        let p = MemoryProvider::default();
        p.add_dir("d");
        p.add_symlink("l", "d");
        let e = env(&p, &p, true, OperationKind::Delete);
        for (kind, op, name, said) in [
            (Kind::Symlink, "remove_file", "l", ErrorKind::Unsupported),
            (Kind::Dir, "remove_dir", "d", ErrorKind::DirectoryNotEmpty),
        ] {
            p.fail_next(op, name, Error::kind(ErrorKind::DirectoryNotEmpty));
            let refused = run_item(&e, &job(item(name, name, kind, 0))).await;
            assert_eq!(refused.unwrap_err().kind, said);
        }
        assert!(p.exists("l"));
    }

    #[tokio::test]
    async fn a_restore_needs_a_trash_that_can_give_back() {
        let p = MemoryProvider::default();
        p.add_file("d/f", b"x", 1);
        let mut e = env(&p, &p, true, OperationKind::Move);
        e.options.restore = Some(7);
        let dir = job(item("d", "d", Kind::Dir, 0));
        let trashers: [Option<Arc<dyn Trasher>>; 2] =
            [None, Some(Arc::new(FakeTrash(Mutex::default(), true)))];
        for trasher in trashers {
            e.trasher = trasher;
            let err = run_item(&e, &dir).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Unsupported);
        }
        assert!(p.exists("d/f"));
    }

    #[tokio::test]
    async fn trash_mode_uses_the_trasher_or_deletes_the_tree() {
        let p = MemoryProvider::default();
        p.add_file("d/sub/f", b"x", 1);
        p.add_file("keep", b"x", 1);
        let mut e = env(&p, &p, true, OperationKind::Delete);
        e.options.trash = true;
        let trash = Arc::new(FakeTrash(Mutex::default(), true));
        e.trasher = Some(Arc::<FakeTrash>::clone(&trash));
        let dir = job(item("d", "d", Kind::Dir, 0));
        assert_eq!(run_item(&e, &dir).await.unwrap(), Outcome::Subtree);
        assert_eq!(*trash.0.lock().unwrap(), vec!["d".to_owned()]);
        assert!(p.exists("d"), "the fake trasher moved nothing");

        e.trasher = Some(Arc::new(FakeTrash(Mutex::default(), false)));
        assert_eq!(run_item(&e, &dir).await.unwrap(), Outcome::Subtree);
        assert!(!p.exists("d") && p.exists("keep"));

        p.add_file("d2/f", b"x", 1);
        e.trasher = None;
        let dir2 = job(item("d2", "d2", Kind::Dir, 0));
        run_item(&e, &dir2).await.unwrap();
        assert!(!p.exists("d2"));
    }

    #[tokio::test]
    async fn cleanup_removes_the_partial_file() {
        let dst = MemoryProvider::default();
        let j = job(item("f", "out/f", Kind::File, 1));
        let temp = String::from_utf8(j.temp_name.clone()).unwrap();
        dst.add_file(&format!("out/{temp}"), b"x", 1);
        cleanup_temp(&dst, &j).await;
        assert!(!dst.exists(&format!("out/{temp}")));
        cleanup_temp(&dst, &j).await;
    }

    #[tokio::test]
    async fn modes_are_copied_only_when_enabled_and_supported() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"x", 1);
        src.set_attributes(
            &vp("f"),
            AttributeChanges {
                mode: Some(0o600),
                modified: None,
            },
        )
        .await
        .unwrap();
        let mut e = env(&src, &dst, false, OperationKind::Copy);
        run_item(&e, &job(item("f", "plain", Kind::File, 1)))
            .await
            .unwrap();
        let m = dst.stat(&vp("plain"), false, Lane::Bulk).await.unwrap();
        assert_eq!(m.mode, Some(0o644));
        e.options.preserve_mode = true;
        run_item(&e, &job(item("f", "kept", Kind::File, 1)))
            .await
            .unwrap();
        let m = dst.stat(&vp("kept"), false, Lane::Bulk).await.unwrap();
        assert_eq!(m.mode, Some(0o600));
    }

    #[tokio::test]
    async fn an_unfinished_copy_over_a_read_only_file_stays_writable() {
        for (replaced, fails) in [
            (0o400, &["set_attributes"][..]),
            (0o600, &["set_attributes", "rename"]),
        ] {
            let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
            src.add_file("f", b"new", 1);
            dst.add_file("f", b"old", 1);
            let changes = AttributeChanges {
                mode: Some(replaced),
                modified: None,
            };
            dst.set_attributes(&vp("f"), changes).await.unwrap();
            let mut it = item("f", "f", Kind::File, 3);
            it.resolution = Some(ConflictChoice::Replace);
            let j = job(it);
            let temp = String::from_utf8(j.temp_name.clone()).unwrap();
            for op in fails {
                dst.fail_next(op, &temp, Error::kind(ErrorKind::ConnectionLost));
            }
            let e = env(&src, &dst, false, OperationKind::Copy);
            run_item(&e, &j).await.unwrap_err();
            let left = dst.stat(&vp(&temp), false, Lane::Bulk).await.unwrap();
            assert_eq!(left.mode, Some(0o600));
            assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
            let now = dst.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
            assert_eq!(now.mode, Some(replaced));
        }
    }

    #[tokio::test]
    async fn a_replaced_file_keeps_its_permissions() {
        let with_mode = |p: &MemoryProvider, name: &str, mode: u32| {
            p.add_file(name, b"old", 1);
            let changes = AttributeChanges {
                mode: Some(mode),
                modified: None,
            };
            let (p, at) = (p.clone(), vp(name));
            async move { p.set_attributes(&at, changes).await.unwrap() }
        };
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        with_mode(&src, "f", 0o640).await;
        for (server, preserve, mode) in [(false, false, 0o755), (true, false, 0o600), (false, true, 0o640)] {
            with_mode(&dst, "f", if server { 0o600 } else { 0o4755 }).await;
            dst.add_file("other", b"new", 1);
            let from = if server { &dst } else { &src };
            let mut e = env(from, &dst, server, OperationKind::Copy);
            e.options.preserve_mode = preserve;
            let mut it = item(if server { "other" } else { "f" }, "f", Kind::File, 3);
            it.resolution = Some(ConflictChoice::Replace);
            assert_eq!(run_item(&e, &job(it)).await.unwrap(), Outcome::Done);
            let now = dst.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
            assert_eq!(
                now.mode,
                Some(mode),
                "server {server}, keep permissions {preserve}"
            );
        }
    }

    #[tokio::test]
    async fn a_file_replaced_by_a_move_in_its_place_keeps_its_permissions() {
        for (preserve, fails, mode) in [(false, false, 0o600), (true, false, 0o644), (false, true, 0o644)] {
            let files = MemoryProvider::default();
            for (name, data, mode) in [("new", b"new", 0o644), ("f", b"old", 0o600)] {
                files.add_file(name, data, 1);
                let changes = AttributeChanges {
                    mode: Some(mode),
                    modified: None,
                };
                files.set_attributes(&vp(name), changes).await.unwrap();
            }
            if fails {
                files.fail_next("set_attributes", "f", Error::kind(ErrorKind::ConnectionLost));
            }
            let mut e = env(&files, &files, true, OperationKind::Move);
            e.options.preserve_mode = preserve;
            let mut it = item("new", "f", Kind::File, 3);
            it.resolution = Some(ConflictChoice::Replace);
            assert_eq!(run_item(&e, &job(it)).await.unwrap(), Outcome::Done);
            assert_eq!(files.read_file("f").unwrap(), b"new");
            assert!(!files.exists("new"));
            let now = files.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
            assert_eq!(now.mode, Some(mode), "keep permissions {preserve}, fails {fails}");
        }
    }

    #[tokio::test]
    async fn mtime_is_not_preserved_when_disabled() {
        let (src, dst) = (MemoryProvider::default(), plain());
        src.add_file("f", b"x", 12345);
        let mut e = env(&src, &dst, false, OperationKind::Copy);
        e.options.preserve_mtime = false;
        run_item(&e, &job(item("f", "f", Kind::File, 1))).await.unwrap();
        let m = dst.stat(&vp("f"), false, Lane::Bulk).await.unwrap();
        assert_ne!(m.modified_ms(), Some(12345));
    }

    #[tokio::test]
    async fn the_plan_size_is_a_hint_and_the_source_stat_is_the_truth() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"ab", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = job(item("f", "f", Kind::File, 3));
        assert_eq!(run_item(&e, &j).await.unwrap(), Outcome::Done);
        assert_eq!(dst.read_file("f").unwrap(), b"ab");
    }

    #[tokio::test]
    async fn a_short_read_fails_without_leaving_a_partial() {
        let (src, dst) = (MemoryProvider::default(), MemoryProvider::default());
        src.add_file("f", b"abc", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = job(item("f", "f", Kind::File, 3));
        src.fail_next("download_into", "f", Error::kind(ErrorKind::PermissionDenied));
        let err = run_item(&e, &j).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);
        assert!(dst.paths().is_empty(), "{:?}", dst.paths());
    }

    #[test]
    fn disposition_truncates_only_a_replaced_target_written_in_place() {
        let j = job(item("f", "out/f", Kind::File, 5));
        let temp = vp("out").join(&j.temp_name).unwrap();
        let replace = WriteMode {
            replace: true,
            ..WriteMode::default()
        };
        let target = vp("out/f");
        assert_eq!(disposition(&j, &target, 3, replace), Disposition::Resume);
        assert_eq!(disposition(&j, &target, 0, replace), Disposition::Truncate);
        assert_eq!(disposition(&j, &temp, 0, replace), Disposition::Create);
        assert_eq!(
            disposition(&j, &target, 0, WriteMode::default()),
            Disposition::Create
        );
    }

    fn fresh(plan: PlanItem) -> ItemJob {
        ItemJob {
            fresh: true,
            ..job(plan)
        }
    }

    fn temp_of(j: &ItemJob) -> String {
        let dir = j.plan.dst.path.parent().unwrap();
        dir.join(&j.temp_name).unwrap().display()
    }

    #[tokio::test]
    async fn a_source_rewritten_while_it_is_copied_fails_and_leaves_nothing_behind() {
        let (src, dst) = (plain(), plain());
        src.add_file("big.bin", b"0123456789", 5000);
        dst.add_dir("d");
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = fresh(item("big.bin", "d/big.bin", Kind::File, 10));
        let hold = dst.hold_next("stat", &temp_of(&j));
        let run = tokio::spawn({
            let j = ItemJob { ..j };
            async move { run_item(&e, &j).await }
        });
        hold.reached.await.unwrap();
        src.add_file("big.bin", b"0123456789", 9000);
        hold.release.send(()).unwrap();
        let err = run.await.unwrap().unwrap_err();
        assert_eq!(err.kind, ErrorKind::SourceChanged);
        assert_eq!(err.subject, Some(Uri::new("a", vp("big.bin"))));
        assert_eq!(dst.paths(), vec!["d".to_owned()], "no torn copy, no temporary");
    }

    #[tokio::test]
    async fn a_source_that_grew_while_it_is_copied_fails() {
        let (src, dst) = (plain(), plain());
        src.add_file("log.txt", b"12345", 5000);
        dst.add_dir("d");
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = fresh(item("log.txt", "d/log.txt", Kind::File, 5));
        let hold = dst.hold_next("stat", &temp_of(&j));
        let run = tokio::spawn(async move { run_item(&e, &j).await });
        hold.reached.await.unwrap();
        src.add_file("log.txt", b"123456", 5000);
        hold.release.send(()).unwrap();
        assert_eq!(run.await.unwrap().unwrap_err().kind, ErrorKind::SourceChanged);
        assert!(!dst.exists("d/log.txt"));
    }

    #[tokio::test]
    async fn an_untouched_source_copies_as_before() {
        let (src, dst) = (plain(), plain());
        src.add_file("a.txt", b"12345", 5000);
        dst.add_dir("d");
        let e = env(&src, &dst, false, OperationKind::Copy);
        let out = run_item(&e, &fresh(item("a.txt", "d/a.txt", Kind::File, 5))).await;
        assert_eq!(out.unwrap(), Outcome::Done);
        assert_eq!(dst.read_file("d/a.txt").unwrap(), b"12345");
    }

    #[tokio::test]
    async fn a_name_the_destination_refuses_as_taken_asks_and_leaves_no_temporary() {
        let (src, dst) = (plain(), plain());
        src.add_file("readme.txt", b"12345", 5000);
        dst.add_dir("d");
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = fresh(item("readme.txt", "d/readme.txt", Kind::File, 5));
        dst.fail_next("rename", &temp_of(&j), Error::kind(ErrorKind::AlreadyExists));
        let Outcome::Ask(c) = run_item(&e, &j).await.unwrap() else {
            panic!("expected a question");
        };
        assert!(c.choices.contains(&ConflictChoice::KeepBoth));
        assert!(c.choices.contains(&ConflictChoice::Skip));
        assert_eq!(
            dst.paths(),
            vec!["d".to_owned()],
            "the uploaded temporary is gone"
        );
    }

    #[tokio::test]
    async fn a_twin_that_appears_during_the_upload_asks_and_leaves_no_temporary() {
        let (src, dst) = (plain(), plain());
        src.add_file("ReadMe.txt", b"12345", 5000);
        dst.add_dir("d");
        let e = env(&src, &dst, false, OperationKind::Copy);
        let j = fresh(item("ReadMe.txt", "d/ReadMe.txt", Kind::File, 5));
        let hold = dst.hold_next("stat", &temp_of(&j));
        let temp = temp_of(&j);
        let run = tokio::spawn(async move { run_item(&e, &j).await });
        hold.reached.await.unwrap();
        dst.add_file("d/ReadMe.txt", b"other", 1);
        hold.release.send(()).unwrap();
        let out = run.await.unwrap().unwrap();
        assert!(matches!(out, Outcome::Ask(_)), "{out:?}");
        assert!(!dst.exists(&temp));
        assert_eq!(dst.read_file("d/ReadMe.txt").unwrap(), b"other");
    }

    #[tokio::test]
    async fn keep_both_numbers_from_the_original_name_not_from_an_earlier_copy() {
        let (src, dst) = (plain(), plain());
        src.add_file("a.txt", b"1", 1);
        for name in ["d/a.txt", "d/a 2.txt", "d/a 3.txt"] {
            dst.add_file(name, b"x", 1);
        }
        let e = env(&src, &dst, false, OperationKind::Copy);
        let mut it = item("a.txt", "d/a 2.txt", Kind::File, 1);
        it.resolution = Some(ConflictChoice::KeepBoth);
        let Outcome::KeepBoth(u) = run_item(&e, &job(it)).await.unwrap() else {
            panic!("expected keep both");
        };
        assert_eq!(u.path.display(), "d/a 4.txt");
    }

    #[tokio::test]
    async fn keep_both_during_a_transfer_names_like_the_planner_and_the_dialog() {
        for (name, kind) in [
            ("backup.tar.gz", Kind::File),
            ("Notes.final draft", Kind::File),
            ("Holiday.2024", Kind::Dir),
        ] {
            let (src, dst) = (plain(), plain());
            if kind == Kind::Dir {
                src.add_dir(name);
                dst.add_dir(&format!("d/{name}"));
            } else {
                src.add_file(name, b"1", 1);
                dst.add_file(&format!("d/{name}"), b"x", 1);
            }
            let e = env(&src, &dst, false, OperationKind::Copy);
            let mut it = item(name, &format!("d/{name}"), kind, 1);
            it.resolution = Some(ConflictChoice::KeepBoth);
            let guess = keep_both_guess(&it);
            let Outcome::KeepBoth(u) = run_item(&e, &job(it)).await.unwrap() else {
                panic!("{name}: expected keep both");
            };
            let planned = crate::ops::names::keep_both_for(name.as_bytes(), kind == Kind::Dir, &|_| false);
            assert_eq!(u.name().unwrap(), &planned[..], "{name}");
            assert_eq!(guess, planned, "{name}");
        }
    }

    #[test]
    fn only_a_fresh_folder_to_copy_or_move_is_saved_as_started_before_it_runs() {
        let dir = |fresh| ItemJob {
            fresh,
            ..job(item("F", "d/F", Kind::Dir, 0))
        };
        assert!(saves_start_first(&dir(true), OperationKind::Copy));
        assert!(saves_start_first(&dir(true), OperationKind::Move));
        assert!(!saves_start_first(&dir(false), OperationKind::Copy));
        assert!(!saves_start_first(&dir(true), OperationKind::Delete));
        assert!(!saves_start_first(
            &fresh(item("f", "d/f", Kind::File, 1)),
            OperationKind::Copy
        ));
    }

    #[test]
    fn the_keep_both_guess_never_offers_the_name_in_conflict() {
        let it = item("a.txt", "d/a 2.txt", Kind::File, 1);
        assert_eq!(keep_both_guess(&it), b"a 3.txt");
        let it = item("a.txt", "d/a.txt", Kind::File, 1);
        assert_eq!(keep_both_guess(&it), b"a 2.txt");
    }

    #[test]
    fn keep_both_starts_from_the_name_the_planner_gave() {
        let named = |src: &str, dst: &str, proposed: Option<&str>| {
            let mut it = item(src, dst, Kind::File, 1);
            it.proposed_name = proposed.map(|p| p.as_bytes().to_vec());
            let name = it.dst.name().unwrap().to_vec();
            String::from_utf8(keep_both_base(&it, &name, false)).unwrap()
        };
        assert_eq!(named("a.txt", "d/a 2.txt", None), "a.txt");
        assert_eq!(named("a.txt", "d/a 17.txt", None), "a.txt");
        assert_eq!(
            named("Photo 2023.jpg", "d/Photo 2023.jpg", None),
            "Photo 2023.jpg"
        );
        assert_eq!(named("a?.txt", "d/a_ 2.txt", Some("a_.txt")), "a_.txt");
        assert_eq!(named("scan.pdf", "d/Report 2.pdf", None), "Report 2.pdf");
        assert_eq!(named("a.txt", "d/a 1000.txt", None), "a 1000.txt");
        let mut dir = item("Photos", "d/Photos 2", Kind::Dir, 0);
        dir.size = None;
        assert_eq!(keep_both_base(&dir, b"Photos 2", true), b"Photos".to_vec());
    }

    type Change = fn(&mut PlanItem, &mut ItemJob, &MemoryProvider);

    fn resumed(plan: PlanItem) -> ItemJob {
        job(plan)
    }

    #[tokio::test]
    async fn a_folder_this_transfer_already_made_is_merged_when_resumed() {
        let (src, dst) = (plain(), plain());
        src.add_file("F/a.txt", b"1", 1);
        dst.add_file("d/F/a.txt", b"1", 1);
        let e = env(&src, &dst, false, OperationKind::Copy);
        let mut it = item("F", "d/F", Kind::Dir, 0);
        it.size = None;
        assert_eq!(run_item(&e, &resumed(it)).await.unwrap(), Outcome::Done);
        assert_eq!(dst.read_file("d/F/a.txt").unwrap(), b"1");
    }

    #[tokio::test]
    async fn a_folder_this_move_already_renamed_counts_as_moved_when_resumed() {
        let m = plain();
        m.add_file("d/F/a.txt", b"1", 1);
        let e = env(&m, &m, true, OperationKind::Move);
        let mut it = item("F", "d/F", Kind::Dir, 0);
        it.src = Uri::new("b", vp("F"));
        it.size = None;
        assert_eq!(run_item(&e, &resumed(it)).await.unwrap(), Outcome::Subtree);
        assert_eq!(m.read_file("d/F/a.txt").unwrap(), b"1");
    }

    #[tokio::test]
    async fn a_folder_at_the_destination_is_not_taken_as_ours_without_every_sign() {
        let cases: [(&str, Change); 3] = [
            ("fresh item", |_, j, _| j.fresh = true),
            ("planned conflict", |p, _, _| {
                p.conflict = Some(build_conflict(
                    p,
                    &Entry::new(b"F", Kind::Dir),
                    false,
                    false,
                    false,
                ));
            }),
            ("answered", |p, _, _| p.resolution = Some(ConflictChoice::Skip)),
        ];
        for (what, change) in cases {
            let (src, dst) = (plain(), plain());
            src.add_file("F/a.txt", b"1", 1);
            dst.add_file("d/F/a.txt", b"1", 1);
            let e = env(&src, &dst, false, OperationKind::Copy);
            let mut it = item("F", "d/F", Kind::Dir, 0);
            it.size = None;
            let mut j = resumed(it.clone());
            change(&mut it, &mut j, &dst);
            j.plan = it;
            let out = run_item(&e, &j).await.unwrap();
            assert!(
                matches!(out, Outcome::Ask(_) | Outcome::Skipped),
                "{what}: {out:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_file_in_the_way_of_a_resumed_folder_move_is_asked_about() {
        let m = plain();
        m.add_file("d/F", b"x", 1);
        let e = env(&m, &m, true, OperationKind::Move);
        let mut it = item("F", "d/F", Kind::Dir, 0);
        it.src = Uri::new("b", vp("F"));
        it.size = None;
        let out = run_item(&e, &resumed(it)).await.unwrap();
        assert!(matches!(out, Outcome::Ask(_)), "{out:?}");
        assert_eq!(m.read_file("d/F").unwrap(), b"x");
    }

    #[tokio::test]
    async fn a_file_this_transfer_already_put_in_place_counts_as_done_when_resumed() {
        let (src, dst) = (plain(), plain());
        src.add_file("small.bin", b"12345", 5000);
        dst.add_file("d/small.bin", b"12345", 5000);
        let e = env(&src, &dst, false, OperationKind::Copy);
        src.clear_calls();
        let out = run_item(&e, &resumed(item("small.bin", "d/small.bin", Kind::File, 5))).await;
        assert_eq!(out.unwrap(), Outcome::Done);
        assert!(src.calls().is_empty(), "nothing read again: {:?}", src.calls());
    }

    #[tokio::test]
    async fn a_file_at_the_destination_is_not_taken_as_ours_without_every_sign() {
        let cases: [(&str, Change); 5] = [
            ("fresh item", |_, j, _| j.fresh = true),
            ("other size", |p, _, _| p.size = Some(4)),
            ("planned conflict", |p, _, d| {
                p.conflict = Some(build_conflict(
                    p,
                    &Entry::new(b"small.bin", Kind::File),
                    false,
                    false,
                    false,
                ));
                let _ = d;
            }),
            ("answered", |p, _, _| p.resolution = Some(ConflictChoice::Skip)),
            ("temporary still there", |_, j, d| {
                let t = temp_of(j);
                d.add_file(&t, b"12", 1);
            }),
        ];
        for (what, change) in cases {
            let (src, dst) = (plain(), plain());
            src.add_file("small.bin", b"12345", 5000);
            dst.add_file("d/small.bin", b"12345", 5000);
            let e = env(&src, &dst, false, OperationKind::Copy);
            let mut it = item("small.bin", "d/small.bin", Kind::File, 5);
            let mut j = resumed(it.clone());
            change(&mut it, &mut j, &dst);
            j.plan = it;
            src.clear_calls();
            let out = run_item(&e, &j).await.unwrap();
            assert!(
                out != Outcome::Done || !src.calls().is_empty(),
                "{what}: taken as done without looking at the source"
            );
        }
    }
}
