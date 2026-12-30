// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::entry::Kind;
use crate::error::{Error, ErrorKind, Result};
use crate::locations::LocationRegistry;
use crate::ops::{OperationKind, Plan, PlanItem, PlanTotals};
use crate::preparing::{Preparing, Request};
use crate::provider::local::copy::{Stop, StopOnDrop};
use crate::provider::{Lane, ProviderResolver};
use crate::room::Claim;
use crate::transfer::{TransferId, TransferOptions, TrashWatch, Trasher};
use crate::trash::{weigh, CopiedBack, CopiedIn, Moved, Space, Trash, TrashItem, Watch, Weight};
use crate::uri::Uri;
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TASK_FROM_BYTES: u64 = 256 << 20;

#[derive(Debug, Default)]
pub struct Deleted {
    pub transfer: Option<TransferId>,
    pub gone: Vec<Uri>,
    pub too_big: Vec<Uri>,
    pub error: Option<Error>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub uri: Uri,
    pub transfer: Option<TransferId>,
}

pub(crate) struct LocalTrasher {
    pub locations: LocationRegistry,
    pub trash: Trash,
}

struct Copying {
    watch: Watch,
    _stop: StopOnDrop,
}

impl TrashWatch<'_> {
    fn commit(&self, on: bool) -> Result<()> {
        if (self.commit)(on) {
            Ok(())
        } else {
            Err(Error::kind(ErrorKind::Canceled))
        }
    }

    async fn claim(&self, space: Space, size: u64) -> Result<Arc<Claim>> {
        if let Ok(Some(claim)) = space.try_claim(size).await {
            return Ok(claim);
        }
        (self.waiting)(true);
        let claim = space.claim(size).await;
        (self.waiting)(false);
        claim
    }

    fn copying(&self, claim: &Arc<Claim>, size: u64) -> Copying {
        let stop = Arc::new(Stop::default());
        Copying {
            watch: Watch {
                progress: claim.follow(size, Arc::clone(&self.progress)),
                stop: Arc::clone(&stop),
            },
            _stop: StopOnDrop(stop),
        }
    }
}

#[async_trait]
impl Trasher for LocalTrasher {
    async fn trash(&self, uri: &Uri, how: &TrashWatch<'_>) -> Result<bool> {
        if !self.locations.keeps_trash(&uri.location) {
            return Ok(false);
        }
        let path = path_of(&self.locations, uri)?;
        let size = weighed(&path).await?.bytes;
        how.commit(true)?;
        if let Moved::Done(_) = move_in(&self.trash, &path, uri, size).await? {
            return Ok(true);
        }
        how.commit(false)?;
        let claim = how.claim(self.trash.space()?, size).await?;
        let Copying { watch, _stop } = how.copying(&claim, size);
        let (trash, uri) = (self.trash.clone(), uri.clone());
        let copied = blocking(move || Ok((trash.copy_in(&path, &uri, &watch)?, claim))).await?;
        how.commit(true)?;
        finish(copied, CopiedIn::finish).await.map(|_| true)
    }

    async fn restore(&self, id: i64, how: &TrashWatch<'_>) -> Result<()> {
        let item = self.trash.get(id)?;
        let size = weighed(&item.stored_path()).await?.bytes;
        let dest = self.locations.to_local_path(&item.original_uri);
        let space = self.trash.space_at(&dest.unwrap_or_else(|| item.stored_path()));
        let claim = how.claim(space, size).await?;
        let Copying { watch, _stop } = how.copying(&claim, size);
        let (trash, locations) = (self.trash.clone(), self.locations.clone());
        let copied = blocking(move || {
            let copied = trash.copy_back(id, &|uri| locations.to_local_path(uri), &watch)?;
            Ok((copied, claim))
        })
        .await?;
        how.commit(true)?;
        finish(copied, CopiedBack::finish).await.map(|_| ())
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?
}

async fn finish<C: Send + 'static, T: Send + 'static>(
    (copied, claim): (C, Arc<Claim>),
    finish: fn(C) -> Result<T>,
) -> Result<T> {
    blocking(move || {
        let finished = finish(copied);
        drop(claim);
        finished
    })
    .await
}

fn path_of(locations: &LocationRegistry, uri: &Uri) -> Result<PathBuf> {
    locations.provider(&uri.location)?;
    locations
        .to_local_path(uri)
        .ok_or_else(|| Error::new(ErrorKind::Unsupported, "not a local item"))
}

async fn stoppable<T: Send + 'static>(work: impl FnOnce(&Stop) -> Result<T> + Send + 'static) -> Result<T> {
    let stop = Arc::new(Stop::default());
    let _stop = StopOnDrop(Arc::clone(&stop));
    blocking(move || work(&stop)).await
}

async fn weighed(path: &Path) -> Result<Weight> {
    let path = path.to_owned();
    stoppable(move |stop| weigh(&path, stop)).await
}

async fn move_in(trash: &Trash, path: &Path, uri: &Uri, size: u64) -> Result<Moved<TrashItem>> {
    let (trash, path, uri) = (trash.clone(), path.to_owned(), uri.clone());
    blocking(move || trash.move_in(&path, &uri, size)).await
}

enum Way {
    Gone,
    Later(Option<Weight>),
    TooBig,
}

async fn way_in(trash: &Trash, preparing: &Preparing, path: &Path, uri: &Uri, many: bool) -> Result<Way> {
    let (asked, from) = (trash.clone(), path.to_owned());
    let looking = stoppable(move |stop| {
        let copied = asked.needs_copy(&from)?;
        if many && !copied {
            return Ok((copied, None));
        }
        Ok((copied, Some(weigh(&from, stop)?)))
    });
    match preparing.watch(looking).await? {
        (_, None) => Ok(Way::Later(None)),
        (true, Some(weight)) if !trash.space()?.may_fit(weight.bytes)? => Ok(Way::TooBig),
        (true, weight) => Ok(Way::Later(weight)),
        (false, Some(weight)) => match move_in(trash, path, uri, weight.bytes).await? {
            Moved::Done(_) => Ok(Way::Gone),
            Moved::NeedsCopy => Ok(Way::Later(Some(weight))),
        },
    }
}

async fn copy_now(trash: &Trash, path: PathBuf, uri: Uri, claim: Arc<Claim>, out: &mut Outcome) {
    let (copying, from, original) = (trash.clone(), path.clone(), uri.clone());
    let copied = blocking(move || {
        let moved = copying
            .copy_in(&from, &original, &Watch::default())
            .and_then(CopiedIn::finish);
        drop(claim);
        moved
    })
    .await;
    match copied {
        Ok(_) => out.trashed(&uri),
        Err(e) if e.kind == ErrorKind::NoSpace => out.too_big.push(uri),
        Err(_) if is_gone(&path).await => out.vanished(&uri),
        Err(e) => out.failed(uri, e),
    }
}

async fn is_gone(path: &Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn outermost(items: &[Uri]) -> Vec<Uri> {
    let chosen: HashSet<&Uri> = items.iter().collect();
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|uri| !std::iter::successors(uri.parent(), Uri::parent).any(|above| chosen.contains(&above)))
        .filter(|uri| seen.insert(*uri))
        .cloned()
        .collect()
}

#[derive(Default)]
struct Outcome {
    done: usize,
    trashed: Vec<Uri>,
    transfer: Option<TransferId>,
    left: Vec<Uri>,
    too_big: Vec<Uri>,
    vanished: Option<Error>,
    error: Option<Error>,
}

impl Outcome {
    fn is_canceled(&self) -> bool {
        self.error.as_ref().is_some_and(|e| e.kind == ErrorKind::Canceled)
    }

    fn canceled(&mut self, items: impl Iterator<Item = Uri>) {
        self.error = Some(Error::kind(ErrorKind::Canceled));
        self.left.extend(items);
    }

    fn trashed(&mut self, uri: &Uri) {
        self.done = self.done.saturating_add(1);
        self.trashed.push(uri.clone());
    }

    fn failed(&mut self, uri: Uri, e: Error) {
        self.error.get_or_insert(e);
        self.left.push(uri);
    }

    fn vanished(&mut self, uri: &Uri) {
        self.vanished
            .get_or_insert_with(|| Error::kind(ErrorKind::NotFound).about(uri));
    }

    fn started(&mut self, uris: Vec<Uri>, transfer: Result<TransferId>) {
        match transfer {
            Ok(id) => {
                self.done = self.done.saturating_add(uris.len());
                self.transfer = Some(id);
            }
            Err(e) => {
                self.error.get_or_insert(e);
                self.left.extend(uris);
            }
        }
    }
}

impl Core {
    pub async fn delete(&self, items: &[Uri]) -> Result<Deleted> {
        let (to_trash, permanent) = outermost(items)
            .into_iter()
            .partition(|uri| self.deletes_to_trash(uri));
        self.remove(items, to_trash, permanent).await
    }

    pub async fn delete_for_good(&self, items: &[Uri]) -> Result<Deleted> {
        self.remove(items, Vec::new(), outermost(items)).await
    }

    async fn remove(&self, asked: &[Uri], to_trash: Vec<Uri>, permanent: Vec<Uri>) -> Result<Deleted> {
        let mut out = Outcome::default();
        self.move_to_trash(to_trash, &mut out).await;
        if out.is_canceled() {
            out.left.extend(permanent);
        } else if !permanent.is_empty() {
            self.remove_for_good(permanent, &mut out).await;
        }
        for uri in &out.trashed {
            self.departures.tell(uri, None);
        }
        let mut parents: Vec<Uri> = asked.iter().filter_map(Uri::parent).collect();
        parents.sort_by_key(Uri::to_string);
        parents.dedup();
        for parent in &parents {
            self.invalidate(parent);
        }
        let nothing_done = out.done == 0 && out.too_big.is_empty();
        let error = out.error.or_else(|| out.vanished.filter(|_| nothing_done));
        let gone: Vec<Uri> = asked
            .iter()
            .filter(|uri| {
                !out.left
                    .iter()
                    .chain(&out.too_big)
                    .any(|left| *uri == left || uri.is_inside(left))
            })
            .cloned()
            .collect();
        match error {
            Some(e) if gone.is_empty() && out.too_big.is_empty() => Err(e),
            error => Ok(Deleted {
                transfer: out.transfer,
                gone,
                too_big: out.too_big,
                error,
            }),
        }
    }

    async fn move_to_trash(&self, items: Vec<Uri>, out: &mut Outcome) {
        let Some(first) = items.first() else { return };
        let many = items.len() as u64 >= self.settings().large_op_items;
        let request = Request {
            kind: OperationKind::Delete,
            sources: items.clone(),
            dest: first.parent().unwrap_or_else(|| first.clone()),
            trash: true,
        };
        let Some(preparing) = self.prepare_request(request) else {
            return out.left.extend(items);
        };
        let mut left = items.into_iter();
        let mut later: Vec<(Uri, PathBuf, Option<Weight>)> = Vec::new();
        while let Some(uri) = left.next() {
            let path = match path_of(&self.locations, &uri) {
                Ok(path) => path,
                Err(e) => {
                    out.failed(uri, e);
                    continue;
                }
            };
            match way_in(&self.trash, &preparing, &path, &uri, many).await {
                Ok(Way::Gone) => out.trashed(&uri),
                Ok(Way::Later(weight)) => later.push((uri, path, weight)),
                Ok(Way::TooBig) => out.too_big.push(uri),
                Err(e) if e.kind == ErrorKind::Canceled => {
                    let later = later.into_iter().map(|(uri, ..)| uri);
                    return out.canceled(later.chain([uri]).chain(left));
                }
                Err(e) if e.kind == ErrorKind::Locked => out.left.push(uri),
                Err(_) if is_gone(&path).await => out.vanished(&uri),
                Err(e) => out.failed(uri, e),
            }
        }
        let weights = later.iter().filter_map(|(.., weight)| *weight);
        let claims = if many || self.worth_a_task(weights.clone()) {
            None
        } else {
            self.claim_all(weights).await
        };
        let Some(claims) = claims else {
            let sizes = later
                .iter()
                .filter_map(|(uri, _, weight)| Some((uri.clone(), weight.as_ref()?.bytes)))
                .collect();
            let uris = later.into_iter().map(|(uri, ..)| uri).collect();
            return self.trash_in_background(&preparing, uris, &sizes, out).await;
        };
        drop(preparing);
        for ((uri, path, _), claim) in later.into_iter().zip(claims) {
            copy_now(&self.trash, path, uri, claim, out).await;
        }
    }

    async fn claim_all(&self, weights: impl Iterator<Item = Weight>) -> Option<Vec<Arc<Claim>>> {
        let space = self.trash.space().ok()?;
        let mut claims = Vec::new();
        for weight in weights {
            claims.push(space.try_claim(weight.bytes).await.ok()??);
        }
        Some(claims)
    }

    fn worth_a_task(&self, weights: impl Iterator<Item = Weight>) -> bool {
        let (bytes, items) = weights.fold((0u64, 0u64), |(bytes, items), w| {
            (bytes.saturating_add(w.bytes), items.saturating_add(w.items))
        });
        bytes >= TASK_FROM_BYTES || items >= self.settings().large_op_items
    }

    async fn remove_for_good(&self, mut items: Vec<Uri>, out: &mut Outcome) {
        let Some(first) = items.first() else { return };
        let folder = first.parent().unwrap_or_else(|| first.clone());
        let Some(preparing) = self.prepare(OperationKind::Delete, &items, &folder) else {
            return out.left.extend(items);
        };
        while !items.is_empty() {
            let planning = self.plan(OperationKind::Delete, items.clone(), folder.clone());
            let plan = match preparing.watch(planning).await {
                Ok(plan) => plan,
                Err(e) => {
                    let gone = (e.kind == ErrorKind::NotFound)
                        .then(|| items.iter().position(|uri| e.subject.as_ref() == Some(uri)))
                        .flatten();
                    match gone {
                        Some(at) => {
                            out.vanished(&items.remove(at));
                            continue;
                        }
                        None => return out.started(items, Err(e)),
                    }
                }
            };
            let title = self.plan_title(&plan);
            let started = self.engine.add(plan, &title, TransferOptions::default()).await;
            return out.started(items, started);
        }
    }

    async fn trash_in_background(
        &self,
        preparing: &Preparing,
        items: Vec<Uri>,
        sizes: &HashMap<Uri, u64>,
        out: &mut Outcome,
    ) {
        let planned = preparing.watch(self.trash_plan(&items, sizes, out)).await;
        let plan = match planned {
            Ok(Some(plan)) => plan,
            Ok(None) => return,
            Err(e) => return out.started(items, Err(e)),
        };
        let uris = plan.items.iter().map(|i| i.src.clone()).collect();
        let title = self.plan_title(&plan);
        let options = TransferOptions {
            trash: true,
            ..TransferOptions::default()
        };
        out.started(uris, self.engine.add(plan, &title, options).await);
    }

    async fn trash_plan(
        &self,
        items: &[Uri],
        sizes: &HashMap<Uri, u64>,
        out: &mut Outcome,
    ) -> Result<Option<Plan>> {
        let mut plan_items = Vec::with_capacity(items.len());
        let mut listed = self.listed_parents(items).await?;
        for uri in items {
            let names = uri.parent().and_then(|p| listed.get_mut(&p));
            let entry = match names {
                Some(names) => uri.name().and_then(|n| names.remove(n)),
                None => match self
                    .provider(&uri.location)?
                    .stat(&uri.path, false, Lane::Bulk)
                    .await
                {
                    Err(e) if e.kind == ErrorKind::NotFound => None,
                    entry => Some(entry.map_err(|e| e.about(uri))?),
                },
            };
            let Some(entry) = entry else {
                out.vanished(uri);
                continue;
            };
            plan_items.push(PlanItem {
                dst: uri.clone(),
                src: uri.clone(),
                kind: entry.kind,
                size: sizes.get(uri).copied().or(entry.size),
                mtime_ms: entry.modified_ms(),
                mode: entry.mode,
                link_target: None,
                conflict: None,
                proposed_name: None,
                resolution: None,
                keep_source: false,
                failure: None,
            });
        }
        let Some(first) = plan_items.first() else {
            return Ok(None);
        };
        Ok(Some(Plan {
            kind: OperationKind::Delete,
            destination: first.src.parent().unwrap_or_else(|| first.src.clone()),
            totals: PlanTotals {
                files: plan_items.len() as u64,
                bytes: plan_items.iter().filter_map(|i| i.size).sum(),
                ..PlanTotals::default()
            },
            items: plan_items,
            needs_summary: false,
            hold: crate::ops::PlanHold::default(),
        }))
    }

    pub async fn restore(&self, id: i64) -> Result<Restored> {
        if let Some(transfer) = self.restoring(id) {
            return Ok(transfer);
        }
        let item = self.trash.get(id)?;
        let stored = item.stored_path();
        let uri = item.original_uri;
        let (trash, locations) = (self.trash.clone(), self.locations.clone());
        let moved = blocking(move || trash.move_back(id, &|uri| locations.to_local_path(uri))).await?;
        let put = match moved {
            Moved::Done(put) => put,
            Moved::NeedsCopy => {
                let weight = weighed(&stored).await?;
                let dest = self.locations.to_local_path(&uri).unwrap_or(stored);
                let claim = self.trash.space_at(&dest).try_claim(weight.bytes).await?;
                let at_once = claim.filter(|_| !self.worth_a_task(std::iter::once(weight)));
                let Some(claim) = at_once else {
                    let kind = if item.is_dir { Kind::Dir } else { Kind::File };
                    return self.restore_in_background(id, uri, kind, weight).await;
                };
                let (trash, locations) = (self.trash.clone(), self.locations.clone());
                blocking(move || {
                    let restored = trash
                        .copy_back(id, &|uri| locations.to_local_path(uri), &Watch::default())
                        .and_then(CopiedBack::finish);
                    drop(claim);
                    restored
                })
                .await?
            }
        };
        let Some(parent) = uri.parent() else {
            return Ok(Restored { uri, transfer: None });
        };
        self.invalidate(&parent);
        Ok(Restored {
            uri: put
                .file_name()
                .map_or(Ok(uri), |name| parent.join(name.as_bytes()))?,
            transfer: None,
        })
    }

    fn restoring(&self, id: i64) -> Option<Restored> {
        let running = self
            .engine
            .list()
            .into_iter()
            .find(|t| t.options.restore == Some(id) && !t.state.is_finished())?;
        let uri = self.engine.items(running.id).ok()?.first()?.plan.dst.clone();
        Some(Restored {
            uri,
            transfer: Some(running.id),
        })
    }

    async fn restore_in_background(&self, id: i64, uri: Uri, kind: Kind, weight: Weight) -> Result<Restored> {
        let destination = uri.parent().unwrap_or_else(|| uri.clone());
        let plan = Plan {
            kind: OperationKind::Move,
            totals: PlanTotals {
                files: 1,
                bytes: weight.bytes,
                ..PlanTotals::default()
            },
            items: vec![PlanItem {
                src: uri.clone(),
                dst: uri.clone(),
                kind,
                size: Some(weight.bytes),
                mtime_ms: None,
                mode: None,
                link_target: None,
                conflict: None,
                proposed_name: None,
                resolution: None,
                keep_source: true,
                failure: None,
            }],
            destination,
            needs_summary: false,
            hold: crate::ops::PlanHold::default(),
        };
        let title = self.plan_title(&plan);
        let options = TransferOptions {
            restore: Some(id),
            ..TransferOptions::default()
        };
        let transfer = self.engine.add(plan, &title, options).await?;
        Ok(Restored {
            uri,
            transfer: Some(transfer),
        })
    }
}

#[cfg(test)]
mod room_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::paths::AppPaths;
    use crate::provider::no_progress;
    use crate::wait;
    use std::sync::Mutex;

    struct Env {
        _home: tempfile::TempDir,
        documents: tempfile::TempDir,
        trasher: LocalTrasher,
        asked: Mutex<Vec<bool>>,
        allowed: usize,
    }

    fn env(documents: tempfile::TempDir, allowed: usize) -> Env {
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(documents.path(), home.path().join("Documents")).unwrap();
        let paths = AppPaths::new(home.path());
        Env {
            trasher: LocalTrasher {
                trash: Trash::new(paths.trash_dir(), Db::open_in_memory().unwrap()),
                locations: LocationRegistry::with_media_root(paths, home.path().join("media")),
            },
            _home: home,
            documents,
            asked: Mutex::default(),
            allowed,
        }
    }

    fn on_another_mount(allowed: usize) -> Env {
        env(tempfile::tempdir_in("/dev/shm").unwrap(), allowed)
    }

    fn doc() -> Uri {
        Uri::parse("lautta://user-documents/a.txt").unwrap()
    }

    impl Env {
        fn commit(&self, on: bool) -> bool {
            let mut asked = self.asked.lock().unwrap();
            asked.push(on);
            asked.len() <= self.allowed
        }

        async fn trash(&self) -> Result<bool> {
            std::fs::write(self.documents.path().join("a.txt"), b"data").unwrap();
            let commit = |on| self.commit(on);
            let how = TrashWatch {
                progress: no_progress(),
                commit: &commit,
                waiting: &|_| (),
            };
            self.trasher.trash(&doc(), &how).await
        }

        async fn restore(&self, id: i64) -> Result<()> {
            let commit = |on| self.commit(on);
            let how = TrashWatch {
                progress: no_progress(),
                commit: &commit,
                waiting: &|_| (),
            };
            self.trasher.restore(id, &how).await
        }

        fn original(&self) -> Option<Vec<u8>> {
            std::fs::read(self.documents.path().join("a.txt")).ok()
        }

        fn stored(&self) -> usize {
            std::fs::read_dir(self.trasher.trash.dir()).unwrap().count()
        }
    }

    async fn claim(trash: &Trash) -> Arc<Claim> {
        trash.space().unwrap().claim(4).await.unwrap()
    }

    #[tokio::test]
    async fn each_item_that_does_not_reach_the_trash_says_why() {
        let e = on_another_mount(0);
        let trash = &e.trasher.trash;
        let path = |name: &str| e.documents.path().join(name);
        let uri = |name: &str| Uri::parse(&format!("lautta://user-documents/{name}")).unwrap();
        std::fs::write(path("a.txt"), b"data").unwrap();

        let mut out = Outcome::default();
        copy_now(
            &trash.clone().with_free(0, &Arc::default()),
            path("a.txt"),
            uri("a.txt"),
            claim(trash).await,
            &mut out,
        )
        .await;
        assert_eq!((&out.too_big[..], out.done), (&[uri("a.txt")][..], 0));
        let own = trash.dir().to_path_buf();
        std::fs::create_dir_all(&own).unwrap();
        copy_now(trash, path("gone"), uri("gone"), claim(trash).await, &mut out).await;
        assert!(out.vanished.is_some() && out.left.is_empty());
        copy_now(trash, own, uri("own"), claim(trash).await, &mut out).await;
        assert_eq!(out.left, [uri("own")]);
        copy_now(trash, path("a.txt"), uri("a.txt"), claim(trash).await, &mut out).await;
        assert_eq!((out.done, out.too_big.len()), (1, 1));
        assert!(!path("a.txt").exists());
    }

    async fn core_in(home: &Path) -> Arc<Core> {
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        let paths = AppPaths::new(home);
        let registry = LocationRegistry::with_media_root(paths.clone(), home.join("media"));
        Core::open_with(paths, registry).await.unwrap()
    }

    #[tokio::test]
    async fn a_copy_into_the_trash_that_is_given_up_says_so() {
        let e = on_another_mount(0);
        let path = e.documents.path().join("a.txt");
        std::fs::write(&path, b"data").unwrap();
        let trash = &e.trasher.trash;
        let _leaving = trash.copy_in(&path, &doc(), &Watch::default()).unwrap();
        let mut out = Outcome::default();
        copy_now(trash, path, doc(), claim(trash).await, &mut out).await;
        assert_eq!(out.left, [doc()]);
        assert_eq!(out.error.map(|e| e.kind), Some(ErrorKind::Locked));
    }

    #[tokio::test]
    async fn an_item_that_is_gone_before_it_is_planned_counts_as_vanished() {
        let home = tempfile::tempdir().unwrap();
        let core = core_in(home.path()).await;
        let mut out = Outcome::default();
        let plan = core.trash_plan(&[doc()], &HashMap::new(), &mut out).await;
        assert!(plan.unwrap().is_none());
        assert_eq!(out.vanished.map(|e| e.kind), Some(ErrorKind::NotFound));
        assert!(out.error.is_none() && out.left.is_empty());
    }

    #[tokio::test]
    async fn an_item_the_trash_refuses_is_left_and_says_why() {
        let home = tempfile::tempdir().unwrap();
        let core = core_in(home.path()).await;
        std::fs::write(home.path().join("Documents/a.txt"), b"data").unwrap();
        let folder = core.trash.dir().to_owned();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::fs::write(&folder, b"in the way").unwrap();
        let refused = core.delete(&[doc()]).await.unwrap_err();
        assert!(!matches!(refused.kind, ErrorKind::Locked | ErrorKind::NotFound));
        assert!(home.path().join("Documents/a.txt").exists());
    }

    #[tokio::test]
    async fn a_cancel_right_before_the_task_starts_still_counts() {
        let home = tempfile::tempdir().unwrap();
        let core = core_in(home.path()).await;
        std::fs::write(home.path().join("Documents/a.txt"), b"data").unwrap();
        let folder = doc().parent().unwrap();
        let preparing = core.prepare(OperationKind::Delete, &[doc()], &folder).unwrap();
        core.preparations.cancel(-1);
        let mut out = Outcome::default();
        core.trash_in_background(&preparing, vec![doc()], &HashMap::new(), &mut out)
            .await;
        assert!(out.is_canceled());
        assert_eq!((out.left, out.transfer), (vec![doc()], None));
        assert_eq!(core.engine.list(), []);
    }

    #[tokio::test]
    async fn an_item_already_on_its_way_to_the_trash_is_left_without_an_error() {
        let home = tempfile::tempdir().unwrap();
        let core = core_in(home.path()).await;
        let path = home.path().join("Documents/a.txt");
        std::fs::write(&path, b"data").unwrap();
        let leaving = core.trash.copy_in(&path, &doc(), &Watch::default());
        let deleted = core.delete(&[doc()]).await.unwrap();
        assert!(deleted.gone.is_empty() && deleted.error.is_none());
        assert!(path.exists());
        drop(leaving);
        assert_eq!(core.delete(&[doc()]).await.unwrap().gone, [doc()]);
        assert!(!path.exists());
    }

    #[test]
    fn a_slow_look_over_a_folder_shows_in_activity_and_can_be_stopped() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let home = tempfile::tempdir().unwrap();
            let core = core_in(home.path()).await;
            std::fs::write(home.path().join("Documents/a.txt"), b"data").unwrap();
            let on_the_card = home.path().join("media/CARD/b");
            std::fs::create_dir_all(on_the_card.parent().unwrap()).unwrap();
            std::fs::write(&on_the_card, b"data").unwrap();
            core.locations.refresh();
            let card = Uri::parse("lautta://vol-CARD/b").unwrap();
            let (slow_disk, still_reading) = std::sync::mpsc::channel::<()>();
            let reading = tokio::task::spawn_blocking(move || still_reading.recv().is_err());
            let deleting = tokio::spawn({
                let core = Arc::clone(&core);
                async move { core.delete(&[doc(), card]).await }
            });
            wait::eventually("the look over the items shows", || !core.tasks().is_empty()).await;
            let row = core.tasks().remove(0);
            assert_eq!(crate::app_transfers::shown_state(&row), "preparing");
            assert_eq!(crate::app_transfers::shown_kind(&row), "trash");
            core.preparations.cancel(row.id);
            let ended = deleting.await.unwrap().unwrap_err();
            assert_eq!(ended.kind, ErrorKind::Canceled);
            assert_eq!(core.tasks(), [], "nothing is deleted for good either");
            drop(slow_disk);
            assert!(reading.await.unwrap());
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(home.path().join("Documents/a.txt").exists() && on_the_card.exists());
            assert!(core.trash.list().unwrap().is_empty());
        });
    }

    #[tokio::test]
    async fn an_item_that_cannot_be_looked_at_is_not_taken_for_gone() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("Documents")).unwrap();
        std::fs::write(home.path().join("Documents/a.txt"), b"data").unwrap();
        let paths = AppPaths::new(home.path());
        let registry = LocationRegistry::with_media_root(paths.clone(), home.path().join("media"));
        let core = Core::open_with(paths, registry).await.unwrap();
        let mut out = Outcome::default();
        let plan = core
            .trash_plan(&[doc()], &HashMap::new(), &mut out)
            .await
            .unwrap();
        let totals = plan.unwrap().totals;
        assert_eq!((totals.files, totals.bytes), (1, 4));
        let long = Uri::root("user-documents").join(&[b'x'; 300]).unwrap();
        let err = core
            .trash_plan(&[long], &HashMap::new(), &mut out)
            .await
            .unwrap_err();
        assert_ne!(err.kind, ErrorKind::NotFound);
        assert!(out.vanished.is_none());
    }

    #[tokio::test]
    async fn a_copy_into_the_trash_can_be_stopped_until_the_copy_is_whole() {
        let e = on_another_mount(3);
        assert!(e.trash().await.unwrap());
        assert_eq!(*e.asked.lock().unwrap(), [true, false, true]);
        assert_eq!((e.original(), e.stored()), (None, 1));
        for allowed in 0..3 {
            let e = on_another_mount(allowed);
            assert_eq!(e.trash().await.unwrap_err().kind, ErrorKind::Canceled);
            assert_eq!(e.original().as_deref(), Some(&b"data"[..]));
            assert!(e.trasher.trash.list().unwrap().is_empty());
            assert!(allowed == 0 || e.stored() == 0);
        }
    }

    #[tokio::test]
    async fn a_move_into_the_trash_on_one_mount_cannot_be_stopped_halfway() {
        let e = env(tempfile::tempdir().unwrap(), 1);
        assert!(e.trash().await.unwrap());
        assert_eq!(*e.asked.lock().unwrap(), [true]);
        assert_eq!((e.original(), e.stored()), (None, 1));
    }

    #[tokio::test]
    async fn a_restore_can_be_stopped_until_the_copy_is_whole() {
        let e = on_another_mount(4);
        e.trash().await.unwrap();
        let id = e.trasher.trash.list().unwrap()[0].id;
        e.restore(id).await.unwrap();
        assert_eq!(e.asked.lock().unwrap()[3..], [true]);
        assert_eq!(e.original().as_deref(), Some(&b"data"[..]));

        let e = on_another_mount(3);
        e.trash().await.unwrap();
        let id = e.trasher.trash.list().unwrap()[0].id;
        assert_eq!(e.restore(id).await.unwrap_err().kind, ErrorKind::Canceled);
        assert_eq!((e.original(), e.stored()), (None, 1));
        assert_eq!(std::fs::read_dir(e.documents.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn an_item_of_a_place_without_a_trash_is_declined() {
        let e = on_another_mount(9);
        let card = Uri::parse("lautta://vol-CARD/a").unwrap();
        let how = TrashWatch {
            progress: no_progress(),
            commit: &|_| true,
            waiting: &|_| (),
        };
        assert!(!e.trasher.trash(&card, &how).await.unwrap());
    }
}
