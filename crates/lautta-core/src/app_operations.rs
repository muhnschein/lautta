// SPDX-License-Identifier: LGPL-2.1-or-later

pub(crate) mod parts;

use crate::app::{check_name, Core, Started};
use crate::app_directory::file_url;
use crate::app_home::RecentLook;
use crate::compress::ArchiveKind;
use crate::entry::{cap, Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::mime;
use crate::ops::conflict as conflict_ops;
use crate::ops::names::{
    fold_name, keep_both_dir_name, keep_both_name, numbered, split_extension, NameRules,
};
use crate::ops::{Conflict, ConflictChoice, OperationKind, Plan, PlanHold, PlanItem, PlanTotals};
use crate::password::Password;
use crate::provider::{list_all, Lane};
use crate::room::Room;
use crate::settings::Settings;
use crate::thumbs::{thumbnail_source, ThumbSettings, ThumbSource};
use crate::transfer::{Packing, TransferId, TransferOptions};
use crate::trash::{being_restored, TrashItem};
use crate::uri::Uri;
use crate::vpath::display_name;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const CRUMB: &str = " › ";
const SUMMARY_RENAMES: usize = 50;
const MAC_LEFTOVERS: &[u8] = b"__MACOSX";
const SECS_PER_DAY: i64 = 86_400;

fn guard<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[derive(Default)]
pub struct PendingPlans {
    next: AtomicU64,
    plans: Mutex<HashMap<u64, Slot>>,
    returned: tokio::sync::Notify,
}

crate::opaque_debug!(PendingPlans);

enum Slot {
    Ready(Box<Plan>),
    Lent,
}

impl PendingPlans {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, plan: Plan) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        guard(&self.plans).insert(id, Slot::Ready(Box::new(plan)));
        id
    }

    pub fn take(&self, id: u64) -> Option<Plan> {
        self.take_unless_lent(id).ok().flatten()
    }

    fn take_unless_lent(&self, id: u64) -> std::result::Result<Option<Plan>, ()> {
        let mut plans = guard(&self.plans);
        match plans.remove(&id) {
            Some(Slot::Ready(plan)) => Ok(Some(*plan)),
            Some(Slot::Lent) => {
                plans.insert(id, Slot::Lent);
                drop(plans);
                Err(())
            }
            None => Ok(None),
        }
    }

    pub async fn take_when_returned(&self, id: u64) -> Option<Plan> {
        loop {
            let returned = self.returned.notified();
            let mut returned = std::pin::pin!(returned);
            returned.as_mut().enable();
            if let Ok(plan) = self.take_unless_lent(id) {
                return plan;
            }
            returned.await;
        }
    }

    pub fn lend(&self, id: u64) -> Option<Plan> {
        let mut plans = guard(&self.plans);
        match std::mem::replace(plans.get_mut(&id)?, Slot::Lent) {
            Slot::Ready(plan) => Some(*plan),
            Slot::Lent => None,
        }
    }

    pub fn put_back(&self, id: u64, plan: Plan) {
        if let Some(slot) = guard(&self.plans).get_mut(&id) {
            *slot = Slot::Ready(Box::new(plan));
        }
        self.returned.notify_waiters();
    }

    pub fn discard(&self, id: u64) -> bool {
        let found = guard(&self.plans).remove(&id).is_some();
        self.returned.notify_waiters();
        found
    }

    pub fn with<R>(&self, id: u64, f: impl FnOnce(&Plan) -> R) -> Option<R> {
        match guard(&self.plans).get(&id) {
            Some(Slot::Ready(plan)) => Some(f(plan)),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        guard(&self.plans).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct DeleteSummary {
    pub lost: usize,
    pub name: String,
    pub place: String,
    pub trashed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenamePair {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct StartOptions {
    pub verify_checksums: bool,
    pub preserve_mtime: bool,
    pub preserve_mode: bool,
    pub suggested_names: bool,
}

impl StartOptions {
    #[must_use]
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            verify_checksums: s.verify_checksums,
            preserve_mtime: s.preserve_mtimes,
            preserve_mode: s.preserve_permissions,
            suggested_names: true,
        }
    }

    #[must_use]
    pub fn merged_with_json(self, text: &str) -> Self {
        let Ok(Value::Object(m)) = serde_json::from_str::<Value>(text) else {
            return self;
        };
        let flag = |key: &str, old: bool| m.get(key).and_then(Value::as_bool).unwrap_or(old);
        Self {
            verify_checksums: flag("verifyChecksums", self.verify_checksums),
            preserve_mtime: flag("preserveMtime", self.preserve_mtime),
            preserve_mode: flag("preserveMode", self.preserve_mode),
            suggested_names: flag("suggestedNames", self.suggested_names),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanSummary {
    pub kind: String,
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub conflicts: u64,
    pub renamed: u64,
    pub destination: String,
    pub destination_name: String,
    pub destination_folder: String,
    pub origin: Option<Origin>,
    pub free_bytes: Option<u64>,
    pub fits: bool,
    pub renames: Vec<RenamePair>,
    pub permissions_supported: bool,
    pub options: StartOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Origin {
    pub uri: String,
    pub name: String,
    pub folder: String,
    pub more: u64,
    pub is_dir: bool,
    pub look: RecentLook,
}

#[must_use]
pub fn kind_name(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Copy => "copy",
        OperationKind::Move => "move",
        OperationKind::Delete => "delete",
        OperationKind::Compress => "compress",
        OperationKind::Extract => "extract",
    }
}

fn rebase(uri: &Uri, old_root: &Uri, new_root: &Uri) -> Uri {
    match uri.path.strip_prefix(&old_root.path) {
        Some(rel) if uri.location == old_root.location => {
            Uri::new(new_root.location.clone(), new_root.path.join_path(&rel))
        }
        _ => uri.clone(),
    }
}

pub fn revert_suggested_names(plan: &mut Plan) {
    for i in 0..plan.items.len() {
        let Some(item) = plan.items.get_mut(i) else {
            break;
        };
        if item.proposed_name.take().is_none() {
            continue;
        }
        let old = item.dst.clone();
        let original = item.src.name().map(<[u8]>::to_vec);
        let (Some(parent), Some(name)) = (old.parent(), original) else {
            continue;
        };
        let Ok(new) = parent.join(&name) else { continue };
        for item in plan.items.get_mut(i..).unwrap_or_default() {
            item.dst = rebase(&item.dst, &old, &new);
        }
    }
    plan.totals.renamed = 0;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictEntry {
    pub index: usize,
    pub name: String,
    pub folder: String,
    pub source: String,
    pub destination: String,
    pub conflict: Conflict,
    pub source_look: RecentLook,
    pub destination_look: RecentLook,
    pub default_choice: ConflictChoice,
    pub keep_both_name: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Measure {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

impl ArchiveKind {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "zip" => Some(Self::Zip),
            "7z" => Some(Self::SevenZ),
            "tar.xz" => Some(Self::TarXz),
            "tar.gz" | "targz" | "tgz" => Some(Self::TarGz),
            _ => None,
        }
    }

    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::SevenZ => ".7z",
            Self::TarXz => ".tar.xz",
            Self::TarGz => ".tar.gz",
        }
    }
}

#[must_use]
pub fn archive_file_name(name: &str, kind: ArchiveKind) -> String {
    let ext = kind.extension();
    if name.to_lowercase().ends_with(ext) {
        name.to_owned()
    } else {
        format!("{name}{ext}")
    }
}

#[must_use]
pub fn archive_folder_name(name: &str) -> String {
    let (stem, _) = split_extension(name.as_bytes(), false);
    let stem = String::from_utf8_lossy(stem).into_owned();
    if stem.is_empty() {
        name.to_owned()
    } else {
        stem
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry {
    pub id: i64,
    pub name: String,
    pub original_uri: String,
    pub folder_uri: String,
    pub folder_name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub trashed_at: i64,
    pub days_left: i64,
    pub mime_type: String,
    pub thumbnail_source: String,
}

fn trash_thumbnail(item: &TrashItem, settings: &Settings) -> String {
    let kind = if item.is_dir { Kind::Dir } else { Kind::File };
    let mut entry = Entry::new(item.original_uri.name().unwrap_or_default(), kind);
    entry.size = item.size;
    let set = ThumbSettings::new(settings);
    let source = thumbnail_source(&entry, true, settings.thumbnails_local, &set);
    let stored = item.stored_path();
    if source != ThumbSource::System || !std::fs::symlink_metadata(&stored).is_ok_and(|m| m.is_file()) {
        return String::new();
    }
    file_url(&stored)
}

#[must_use]
pub fn days_left(trashed_at: i64, now: i64, retention_days: u32) -> i64 {
    let ends = trashed_at.saturating_add(i64::from(retention_days).saturating_mul(SECS_PER_DAY));
    ends.saturating_sub(now)
        .max(0)
        .saturating_add(SECS_PER_DAY)
        .saturating_sub(1)
        .checked_div(SECS_PER_DAY)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub readable: bool,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShareFolder {
    pub uri: String,
    pub name: String,
    pub place: String,
    pub remote: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SharePlaces {
    pub start: String,
    pub recent: Vec<ShareFolder>,
}

const SHARE_FIRST_PLACE: &str = "user-downloads";

fn left_out_items(root: &Uri, target: &Uri, names: &[Vec<u8>]) -> Vec<PlanItem> {
    let shown = |part: &[u8]| -> Vec<u8> { part.iter().map(|b| if *b == 0 { b'_' } else { *b }).collect() };
    let mut items = Vec::with_capacity(names.len());
    for raw in names {
        let (mut src, mut dst) = (root.clone(), target.clone());
        for part in raw.split(|b| *b == b'/').map(shown) {
            if let (Ok(s), Ok(d)) = (src.join(&part), dst.join(&part)) {
                (src, dst) = (s, d);
            }
        }
        items.push(PlanItem {
            src,
            dst,
            kind: Kind::File,
            size: None,
            mtime_ms: None,
            mode: None,
            link_target: None,
            conflict: None,
            proposed_name: None,
            resolution: None,
            keep_source: false,
            failure: Some(Error::kind(ErrorKind::InvalidName).to_string()),
        });
    }
    items
}

impl Core {
    pub fn delete_summary(&self, items: &[Uri], for_good: bool) -> DeleteSummary {
        let (trashed, lost): (Vec<&Uri>, Vec<&Uri>) =
            items.iter().partition(|u| !for_good && self.deletes_to_trash(u));
        let place = match lost.split_first() {
            Some((first, rest)) if rest.iter().all(|u| u.location == first.location) => {
                self.locations.name(&first.location).unwrap_or_default()
            }
            _ => String::new(),
        };
        let name = match lost.as_slice() {
            [one] => one.name().map_or_else(|| place.clone(), display_name),
            _ => String::new(),
        };
        DeleteSummary {
            lost: lost.len(),
            name,
            place,
            trashed: trashed.len(),
        }
    }

    pub fn display_path(&self, uri: &Uri) -> String {
        let mut parts = vec![self
            .location(&uri.location)
            .map_or_else(|| uri.location.clone(), |l| l.name)];
        parts.extend(uri.path.components().map(display_name));
        parts.join(CRUMB)
    }

    pub fn display_folder(&self, uri: &Uri) -> String {
        uri.parent()
            .map_or_else(|| self.display_path(uri), |p| self.display_path(&p))
    }

    pub fn display_title(&self, uri: &Uri) -> String {
        uri.name().map_or_else(
            || {
                self.location(&uri.location)
                    .map_or_else(|| uri.location.clone(), |l| l.name)
            },
            display_name,
        )
    }

    fn parent_title(&self, uri: &Uri) -> String {
        uri.parent().map(|p| self.display_title(&p)).unwrap_or_default()
    }

    pub(crate) fn archive_file(&self, uri: &Uri) -> Option<Uri> {
        self.location(&uri.location)?.archive_file()
    }

    fn origin(&self, plan: &Plan, settings: &Settings) -> Option<Origin> {
        let tops: Vec<&PlanItem> = plan
            .items
            .iter()
            .filter(|it| it.dst.parent().as_ref() == Some(&plan.destination))
            .collect();
        let first = tops.first()?;
        let archive = match plan.kind {
            OperationKind::Extract => self.archive_file(&first.src),
            _ => None,
        };
        let (uri, is_dir, more) = match archive {
            Some(file) => (file, false, 0),
            None => (
                first.src.clone(),
                first.kind == Kind::Dir,
                (tops.len() as u64).saturating_sub(1),
            ),
        };
        Some(Origin {
            name: self.display_title(&uri),
            folder: self.parent_title(&uri),
            more,
            is_dir,
            look: self.item_look(&uri, is_dir, settings),
            uri: uri.to_string(),
        })
    }

    pub async fn plan_summary(&self, plan: &Plan) -> PlanSummary {
        let dest = &plan.destination;
        let space = match self.provider(&dest.location) {
            Ok(p) => match p.space(&dest.path).await {
                Ok(s) => Some(s),
                Err(_) => match dest.path.parent() {
                    Some(up) => p.space(&up).await.ok(),
                    None => None,
                },
            },
            Err(_) => None,
        };
        let on_the_phone = |location: &str| {
            self.provider(location)
                .is_ok_and(|p| p.capabilities().has(cap::TRASH))
        };
        let stays_put = plan.kind == OperationKind::Move
            && plan.items.iter().all(|it| {
                let from = &it.src.location;
                *from == dest.location || (on_the_phone(from) && on_the_phone(&dest.location))
            });
        let fits = stays_put
            || space.is_none_or(|s| {
                if on_the_phone(&dest.location) {
                    Room::default().check(s.free, s.total, plan.totals.bytes).is_ok()
                } else {
                    s.free >= plan.totals.bytes
                }
            });
        let has_modes = |location: &str| {
            self.provider(location)
                .is_ok_and(|p| p.capabilities().has(cap::PERMISSIONS))
        };
        let permissions_supported = has_modes(&dest.location)
            && plan
                .items
                .first()
                .is_none_or(|first| has_modes(&first.src.location));
        let renames = plan
            .items
            .iter()
            .filter(|it| it.proposed_name.is_some())
            .take(SUMMARY_RENAMES)
            .map(|it| RenamePair {
                from: it.src.name().map(display_name).unwrap_or_default(),
                to: it.dst.name().map(display_name).unwrap_or_default(),
            })
            .collect();
        let settings = self.settings();
        PlanSummary {
            kind: kind_name(plan.kind).to_owned(),
            files: plan.totals.files,
            dirs: plan.totals.dirs,
            bytes: plan.totals.bytes,
            conflicts: plan.totals.conflicts,
            renamed: plan.totals.renamed,
            destination: dest.to_string(),
            destination_name: self.display_title(dest),
            destination_folder: self.parent_title(dest),
            origin: self.origin(plan, &settings),
            free_bytes: space.map(|s| s.free),
            fits,
            renames,
            permissions_supported,
            options: StartOptions::from_settings(&settings),
        }
    }

    pub async fn start_plan_with(&self, mut plan: Plan, options: StartOptions) -> Result<TransferId> {
        if !options.suggested_names {
            revert_suggested_names(&mut plan);
        }
        let saved = self.settings();
        let wanted = Settings {
            verify_checksums: options.verify_checksums,
            preserve_mtimes: options.preserve_mtime,
            preserve_permissions: options.preserve_mode,
            ..saved.clone()
        };
        if wanted == saved {
            return self.start_plan(plan).await;
        }
        self.apply_settings(wanted.clone());
        let started = self.start_plan(plan).await;
        if self.settings() == wanted {
            self.apply_settings(saved);
        }
        started
    }

    pub fn unresolved_conflicts(&self, plan: &Plan) -> Vec<ConflictEntry> {
        let settings = self.settings();
        conflict_ops::unresolved(plan)
            .into_iter()
            .filter_map(|index| {
                let item = plan.items.get(index)?;
                let conflict = item.conflict.clone()?;
                let name = item.dst.name().unwrap_or_default();
                Some(ConflictEntry {
                    index,
                    name: display_name(name),
                    keep_both_name: display_name(&numbered(name, 2, item.kind == Kind::Dir)),
                    folder: self.display_folder(&item.dst),
                    source: item.src.to_string(),
                    destination: item.dst.to_string(),
                    default_choice: conflict_ops::default_choice(&conflict),
                    source_look: self.item_look(&item.src, conflict.src_is_dir, &settings),
                    destination_look: self.item_look(&item.dst, conflict.dst_is_dir, &settings),
                    conflict,
                })
            })
            .collect()
    }

    pub async fn resolve_plan_conflict(
        &self,
        plan: &mut Plan,
        index: usize,
        choice: ConflictChoice,
        apply_to_all: bool,
    ) -> Result<usize> {
        conflict_ops::resolve(plan, index, choice, apply_to_all, &self.locations).await
    }

    pub async fn measure(&self, sources: &[Uri]) -> Result<Measure> {
        let first = sources
            .first()
            .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "nothing selected"))?;
        let dest = first.parent().unwrap_or_else(|| first.clone());
        let plan = self.plan(OperationKind::Delete, sources.to_vec(), dest).await?;
        Ok(Measure {
            files: plan.totals.files,
            dirs: plan.totals.dirs,
            bytes: plan.totals.bytes,
        })
    }

    pub async fn extract(&self, archive: &Uri, password: Option<Password>) -> Result<Started> {
        let folder = archive
            .parent()
            .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "archive is no file"))?;
        let target = self.provider(&folder.location)?;
        if !self.may_add_to(&folder) {
            return Err(Error::kind(ErrorKind::ReadOnlyFilesystem));
        }
        let Some(preparing) = self.prepare(OperationKind::Extract, std::slice::from_ref(archive), &folder)
        else {
            return Ok(Started::Nothing);
        };
        let (location, hold) = preparing.watch(self.open_archive(archive, password)).await?;
        let root = Uri::root(location.clone());
        let source = self.provider(&location)?;
        let mut children = list_all(source.as_ref(), &root.path, Lane::Interactive).await?;
        if children.iter().any(|e| e.name != MAC_LEFTOVERS) {
            children.retain(|e| e.name != MAC_LEFTOVERS);
        }
        let (sources, dest, made) = match children.as_slice() {
            [] => return Err(Error::new(ErrorKind::InvalidArgument, "the archive is empty")),
            [only] => (vec![root.join(&only.name)?], folder.clone(), false),
            many => {
                let taken: HashSet<Vec<u8>> = list_all(target.as_ref(), &folder.path, Lane::Interactive)
                    .await?
                    .into_iter()
                    .map(|e| e.name)
                    .collect();
                let name = archive_folder_name(&archive.name().map(display_name).unwrap_or_default());
                let name = free_dir_name(name.as_bytes(), &taken);
                let dest = folder.join(&name)?;
                target.make_dir(&dest.path, true).await?;
                let sources = many
                    .iter()
                    .map(|e| root.join(&e.name))
                    .collect::<Result<Vec<_>>>()?;
                (sources, dest, true)
            }
        };
        let planning = self.plan(OperationKind::Copy, sources, dest.clone());
        let planned = preparing.watch(planning).await;
        if made {
            target.remove_dir(&dest.path).await.ok();
        }
        self.invalidate(&folder);
        let mut plan = planned?;
        let left_out = left_out_items(&root, &dest, &source.left_out());
        plan.totals.files = plan.totals.files.saturating_add(left_out.len() as u64);
        plan.items.extend(left_out);
        if dest == folder && plan.items.first().is_some_and(|it| it.conflict.is_some()) {
            conflict_ops::resolve(&mut plan, 0, ConflictChoice::KeepBoth, false, &self.locations).await?;
            plan.totals.conflicts = conflict_ops::unresolved(&plan).len() as u64;
        }
        plan.kind = OperationKind::Extract;
        plan.hold = PlanHold {
            archive: hold,
            reading: preparing.reading(),
        };
        if plan.needs_summary {
            return Ok(Started::NeedsSummary(Box::new(plan)));
        }
        self.start_plan(plan).await.map(Started::Transfer)
    }

    pub async fn compress(
        &self,
        sources: &[Uri],
        dest_dir: &Uri,
        name: &str,
        kind: ArchiveKind,
        password: Option<Password>,
    ) -> Result<TransferId> {
        let first = sources
            .first()
            .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "nothing to compress"))?;
        let provider = self.provider(&dest_dir.location)?;
        if !self.may_add_to(dest_dir) {
            return Err(Error::kind(ErrorKind::ReadOnlyFilesystem));
        }
        let name = name.trim();
        let file_name = archive_file_name(name, kind);
        check_name(&*provider, file_name.as_bytes()).await?;
        let archive = dest_dir.join(file_name.as_bytes())?;
        let Some(preparing) = self.prepare(OperationKind::Compress, sources, &archive) else {
            return Err(Error::kind(ErrorKind::Canceled));
        };
        let size = match preparing.watch(self.measure(sources)).await {
            Err(e) if e.kind == ErrorKind::Canceled => return Err(e),
            measured => measured.ok().map(|m| m.bytes),
        };
        let rules = NameRules::from_capabilities(&provider.known_capabilities().await);
        let mut taken: HashSet<Vec<u8>> = list_all(provider.as_ref(), &dest_dir.path, Lane::Interactive)
            .await?
            .into_iter()
            .map(|e| folded(&e.name, rules))
            .collect();
        let coming = self.engine.unfinished_archives(dest_dir);
        taken.extend(coming.iter().map(|n| folded(n, rules)));
        let final_name = free_name_by(file_name.as_bytes(), &|n| taken.contains(&folded(n, rules)));
        let plan = Plan {
            kind: OperationKind::Compress,
            destination: dest_dir.clone(),
            items: vec![PlanItem {
                src: first.clone(),
                dst: dest_dir.join(&final_name)?,
                kind: Kind::File,
                size,
                mtime_ms: None,
                mode: None,
                link_target: None,
                conflict: None,
                proposed_name: Some(file_name.into_bytes()),
                resolution: None,
                keep_source: false,
                failure: None,
            }],
            totals: PlanTotals {
                files: 1,
                bytes: size.unwrap_or(0),
                ..PlanTotals::default()
            },
            needs_summary: false,
            hold: PlanHold::default(),
        };
        let title = match sources {
            [only] => self.display_title(only),
            _ => name.to_owned(),
        };
        let options = TransferOptions {
            packing: Some(Box::new(Packing::new(sources.to_vec(), kind, password))),
            ..TransferOptions::default()
        };
        let id = self.engine.add(plan, &title, options).await?;
        if let Some(reading) = preparing.reading() {
            reading.hand_over();
        }
        self.invalidate(dest_dir);
        Ok(id)
    }

    pub fn trash_entries(&self, now_secs: i64) -> Result<Vec<TrashEntry>> {
        let settings = self.settings();
        let retention = settings.recently_deleted_retention_days;
        let mut items = self.trash.list()?;
        items.sort_by(|a, b| b.trashed_at.cmp(&a.trashed_at).then(b.id.cmp(&a.id)));
        Ok(items
            .into_iter()
            .map(|item| {
                let folder = item.original_uri.parent();
                let name = item.original_uri.name().unwrap_or_default();
                let kind = if item.is_dir {
                    None
                } else {
                    mime::type_of_name(name)
                };
                TrashEntry {
                    id: item.id,
                    name: display_name(name),
                    original_uri: item.original_uri.to_string(),
                    folder_uri: folder.as_ref().map(Uri::to_string).unwrap_or_default(),
                    folder_name: self.display_folder(&item.original_uri),
                    is_dir: item.is_dir,
                    size: item.size,
                    trashed_at: item.trashed_at,
                    days_left: days_left(item.trashed_at, now_secs, retention),
                    mime_type: kind.map_or_else(String::new, |(m, _)| m.to_owned()),
                    thumbnail_source: trash_thumbnail(&item, &settings),
                }
            })
            .collect())
    }

    pub fn purge_trash(&self, now_secs: i64) -> Result<usize> {
        let retention = self.settings().recently_deleted_retention_days;
        self.trash.purge_before(
            now_secs.saturating_sub(i64::from(retention).saturating_mul(SECS_PER_DAY)),
            &self.awaited(),
        )
    }

    pub fn tidy_trash(&self, now_secs: i64) -> Result<usize> {
        let purged = self.purge_trash(now_secs);
        let tidied = self.trash.tidy();
        purged.and_then(|n| tidied.map(|()| n))
    }

    pub fn empty_trash(&self) -> Result<usize> {
        self.trash.empty(&self.awaited())
    }

    pub fn delete_trashed(&self, id: i64) -> Result<()> {
        if self.awaited().contains(&id) {
            return Err(being_restored());
        }
        self.trash.delete(id)
    }

    fn awaited(&self) -> HashSet<i64> {
        let tasks = self.engine.list().into_iter();
        tasks
            .filter(|t| !t.state.is_finished())
            .filter_map(|t| t.options.restore)
            .collect()
    }

    pub fn probe_shared(&self, paths: &[PathBuf]) -> Vec<SharedFile> {
        paths
            .iter()
            .map(|path| {
                let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file);
                let opened = meta.is_some() && std::fs::File::open(path).is_ok();
                let uri = self.locations.uri_for_local_path(path);
                SharedFile {
                    path: path.display().to_string(),
                    name: path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    size: meta.map_or(0, |m| m.len()),
                    readable: opened && uri.is_some(),
                    uri: uri.map(|u| u.to_string()).unwrap_or_default(),
                }
            })
            .collect()
    }

    pub fn share_places(&self) -> SharePlaces {
        let recent: Vec<ShareFolder> = self
            .settings()
            .share_folders
            .iter()
            .filter_map(|folder| Uri::parse(folder).ok())
            .filter(|uri| self.share_folder_there(uri))
            .map(|uri| self.share_folder(&uri))
            .collect();
        let start = recent
            .first()
            .map(|folder| folder.uri.clone())
            .or_else(|| {
                self.location(SHARE_FIRST_PLACE)
                    .map(|l| Uri::root(l.id).to_string())
            })
            .unwrap_or_default();
        SharePlaces { start, recent }
    }

    fn share_folder_there(&self, uri: &Uri) -> bool {
        let Some(location) = self.location(&uri.location) else {
            return false;
        };
        !location.is_local() || self.locations.to_local_path(uri).is_some_and(|p| p.is_dir())
    }

    fn share_folder(&self, uri: &Uri) -> ShareFolder {
        ShareFolder {
            uri: uri.to_string(),
            name: uri.name().map_or_else(|| self.place_of(uri), display_name),
            place: uri.parent().map(|up| self.place_of(&up)).unwrap_or_default(),
            remote: self.location(&uri.location).is_some_and(|l| !l.is_local()),
        }
    }
}

fn free_dir_name(name: &[u8], taken: &HashSet<Vec<u8>>) -> Vec<u8> {
    if taken.contains(name) {
        keep_both_dir_name(name, &|n| taken.contains(n))
    } else {
        name.to_vec()
    }
}

pub(crate) fn free_name(name: &[u8], taken: &HashSet<Vec<u8>>) -> Vec<u8> {
    free_name_by(name, &|n| taken.contains(n))
}

fn free_name_by(name: &[u8], taken: &dyn Fn(&[u8]) -> bool) -> Vec<u8> {
    if taken(name) {
        keep_both_name(name, taken)
    } else {
        name.to_vec()
    }
}

fn folded(name: &[u8], rules: NameRules) -> Vec<u8> {
    if rules.case_insensitive {
        fold_name(name)
    } else {
        name.to_vec()
    }
}

#[must_use]
pub fn parse_choice(name: &str) -> Option<ConflictChoice> {
    Some(match name {
        "Replace" => ConflictChoice::Replace,
        "Skip" => ConflictChoice::Skip,
        "KeepBoth" => ConflictChoice::KeepBoth,
        "Merge" => ConflictChoice::Merge,
        "ReplaceIfNewer" => ConflictChoice::ReplaceIfNewer,
        "Resume" => ConflictChoice::Resume,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
