// SPDX-License-Identifier: LGPL-2.1-or-later

use super::conflict::{make_conflict, ConflictContext, Side};
use super::names::{fold_name, safe_name, NameRules};
use super::{Conflict, OperationKind, Plan, PlanItem, PlanTotals};
use crate::entry::{cap, Capabilities, Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::provider::{list_all, Lane, Provider, ProviderResolver};
use crate::uri::Uri;
use crate::vpath::VPath;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const MAX_LINK_DEPTH: usize = 40;
pub const MAX_LINKED_ITEMS: usize = 100_000;
pub const DEFAULT_THRESHOLD_ITEMS: u64 = 1000;
pub const DEFAULT_THRESHOLD_BYTES: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkPolicy {
    #[default]
    Auto,
    AsLinks,
    FollowTargets,
}

#[derive(Debug, Clone)]
pub struct PlanOptions {
    pub threshold_items: u64,
    pub threshold_bytes: u64,
    pub link_policy: LinkPolicy,
    pub same_provider_kind: Option<bool>,
    pub max_linked_items: usize,
    pub follow_links_outside: bool,
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            threshold_items: DEFAULT_THRESHOLD_ITEMS,
            threshold_bytes: DEFAULT_THRESHOLD_BYTES,
            link_policy: LinkPolicy::Auto,
            same_provider_kind: None,
            max_linked_items: MAX_LINKED_ITEMS,
            follow_links_outside: false,
        }
    }
}

pub struct Planner;

crate::opaque_debug!(Planner);

type Progress<'a> = &'a (dyn Fn(u64) + Send + Sync);

impl Planner {
    pub async fn plan(
        kind: OperationKind,
        sources: Vec<Uri>,
        destination: Uri,
        resolver: &dyn ProviderResolver,
        opts: &PlanOptions,
        cancel: &AtomicBool,
        progress: Progress<'_>,
    ) -> Result<Plan> {
        let items = match kind {
            OperationKind::Copy | OperationKind::Move => {
                plan_transfer(kind, &sources, &destination, resolver, opts, cancel, progress).await?
            }
            OperationKind::Delete => plan_delete(&sources, resolver, cancel, progress).await?,
            _ => {
                return Err(Error::new(
                    ErrorKind::InvalidArgument,
                    "this operation is not planned by the file planner",
                ))
            }
        };
        let renamed_in_place = kind == OperationKind::Move && same_location_all(&sources, &destination);
        Ok(finish(kind, destination, items, opts, renamed_in_place))
    }
}

fn same_location_all(sources: &[Uri], destination: &Uri) -> bool {
    sources.iter().all(|s| s.location == destination.location)
}

fn finish(
    kind: OperationKind,
    destination: Uri,
    items: Vec<PlanItem>,
    opts: &PlanOptions,
    renames: bool,
) -> Plan {
    let mut totals = PlanTotals::default();
    for it in &items {
        if it.kind == Kind::Dir {
            totals.dirs = totals.dirs.saturating_add(1);
        } else {
            totals.files = totals.files.saturating_add(1);
        }
        let moves_bytes = !(renames && kind == OperationKind::Move);
        if it.kind != Kind::Dir && moves_bytes {
            totals.bytes = totals.bytes.saturating_add(it.size.unwrap_or(0));
        }
        totals.conflicts = totals
            .conflicts
            .saturating_add(u64::from(it.conflict.is_some() && it.failure.is_none()));
        totals.renamed = totals
            .renamed
            .saturating_add(u64::from(it.proposed_name.is_some()));
    }
    let needs_summary = totals.files.saturating_add(totals.dirs) > opts.threshold_items
        || totals.bytes > opts.threshold_bytes;
    Plan {
        kind,
        destination,
        items,
        totals,
        needs_summary,
        hold: crate::ops::PlanHold::default(),
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::kind(ErrorKind::Canceled));
    }
    Ok(())
}

pub(crate) async fn children(provider: &dyn Provider, dir: &VPath) -> Result<Vec<Entry>> {
    let mut entries = list_all(provider, dir, Lane::Interactive).await?;
    if !provider.lists_in_reading_order() {
        entries.sort_by(|a, b| a.name.cmp(&b.name));
    }
    Ok(entries)
}

fn fails_one_entry(e: &Error) -> bool {
    matches!(
        e.kind,
        ErrorKind::NotFound
            | ErrorKind::PermissionDenied
            | ErrorKind::InvalidName
            | ErrorKind::NotADirectory
            | ErrorKind::NotAFile
            | ErrorKind::Unsupported
            | ErrorKind::Io
    )
}

pub(crate) fn leads_somewhere_untold(link: &Entry, e: &Error) -> bool {
    e.kind == ErrorKind::Unsupported && matches!(link.target_kind, Kind::Dir | Kind::File)
}

async fn link_gone(provider: &dyn Provider, path: &VPath) -> bool {
    matches!(provider.stat(path, false, Lane::Interactive).await, Err(e) if e.kind == ErrorKind::NotFound)
}

pub(crate) type Print = Option<u64>;

pub(crate) fn listing_print(listing: &[Entry], hidden_links: bool) -> Print {
    use std::hash::{Hash, Hasher};
    if !hidden_links || listing.len() < 2 {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for e in listing {
        e.name.hash(&mut h);
        e.kind.to_wire().hash(&mut h);
        e.size.hash(&mut h);
        e.modified_ms().hash(&mut h);
    }
    Some(h.finish())
}

pub(crate) fn repeats(print: Print, above: &[Print]) -> bool {
    print.is_some() && above.contains(&print)
}

pub(crate) async fn hides_links(provider: &dyn Provider) -> bool {
    !provider.known_capabilities().await.has(cap::SYMLINKS)
}

#[derive(Default)]
pub(crate) struct FoldersAbove(HashMap<Uri, Print>);

impl FoldersAbove {
    pub(crate) async fn prints(
        &mut self,
        provider: &dyn Provider,
        item: &Uri,
        kind: Kind,
        print: impl Fn(&[Entry]) -> Print,
    ) -> Vec<Print> {
        let mut out = Vec::new();
        if kind != Kind::Dir || !hides_links(provider).await {
            return out;
        }
        for dir in item.path.ancestors() {
            let dir = Uri::new(item.location.clone(), dir);
            let known = if let Some(known) = self.0.get(&dir) {
                *known
            } else {
                let listing = children(provider, &dir.path).await.unwrap_or_default();
                let found = print(&listing);
                self.0.insert(dir, found);
                found
            };
            out.push(known);
        }
        out
    }
}

fn item_from(src: Uri, dst: Uri, kind: Kind, entry: &Entry) -> PlanItem {
    let is_dir = kind == Kind::Dir;
    PlanItem {
        src,
        dst,
        kind,
        size: if is_dir || kind == Kind::Symlink {
            None
        } else {
            entry.size
        },
        mtime_ms: entry.modified_ms(),
        mode: entry.mode,
        link_target: None,
        conflict: None,
        proposed_name: None,
        resolution: None,
        keep_source: false,
        failure: None,
    }
}

async fn plan_delete(
    sources: &[Uri],
    resolver: &dyn ProviderResolver,
    cancel: &AtomicBool,
    progress: Progress<'_>,
) -> Result<Vec<PlanItem>> {
    let mut scan = DeleteScan {
        resolver,
        cancel,
        progress,
        items: Vec::new(),
    };
    let mut folders_above = FoldersAbove::default();
    for src in sources {
        let provider = resolver.provider(&src.location).map_err(|e| e.about(src))?;
        let entry = provider
            .stat(&src.path, false, Lane::Interactive)
            .await
            .map_err(|e| e.about(src))?;
        if provider.known_capabilities().await.has(cap::RECURSIVE_DELETE) {
            scan.emit(src.clone(), &entry, None);
            continue;
        }
        let hidden_links = hides_links(&*provider).await;
        let above = folders_above
            .prints(&*provider, src, entry.kind, |l| listing_print(l, true))
            .await;
        scan.walk(src.clone(), entry, hidden_links, above).await?;
    }
    Ok(scan.items)
}

struct DeleteScan<'a> {
    resolver: &'a dyn ProviderResolver,
    cancel: &'a AtomicBool,
    progress: Progress<'a>,
    items: Vec<PlanItem>,
}

enum DeleteStep {
    Visit(Uri, Entry, usize),
    Emit(Uri, Entry, Option<Error>),
}

impl DeleteScan<'_> {
    async fn walk(&mut self, src: Uri, entry: Entry, hidden_links: bool, above: Vec<Print>) -> Result<()> {
        let mut stack = vec![DeleteStep::Visit(src, entry, 0)];
        let mut prints: Vec<Print> = Vec::new();
        while let Some(step) = stack.pop() {
            check_cancel(self.cancel)?;
            match step {
                DeleteStep::Visit(src, entry, depth) if entry.kind == Kind::Dir => {
                    prints.truncate(depth);
                    let provider = self.resolver.provider(&src.location)?;
                    let listing = match children(&*provider, &src.path).await {
                        Ok(listing) => listing,
                        Err(e) if depth > 0 && !hidden_links && fails_one_entry(&e) => {
                            stack.push(DeleteStep::Emit(src, entry, Some(e)));
                            continue;
                        }
                        Err(e) => return Err(e.about(&src)),
                    };
                    let print = listing_print(&listing, hidden_links);
                    if repeats(print, &prints) || repeats(print, &above) {
                        stack.push(DeleteStep::Emit(
                            src,
                            entry,
                            Some(Error::kind(ErrorKind::LinkLoop)),
                        ));
                        continue;
                    }
                    prints.push(print);
                    let mut visits = Vec::with_capacity(listing.len());
                    for child in listing {
                        visits.push(DeleteStep::Visit(
                            src.join(&child.name)?,
                            child,
                            depth.saturating_add(1),
                        ));
                    }
                    stack.push(DeleteStep::Emit(src, entry, None));
                    stack.extend(visits.into_iter().rev());
                }
                DeleteStep::Visit(src, entry, _) => self.emit(src, &entry, None),
                DeleteStep::Emit(src, entry, failure) => self.emit(src, &entry, failure),
            }
        }
        Ok(())
    }

    fn emit(&mut self, src: Uri, entry: &Entry, failure: Option<Error>) {
        let mut item = item_from(src.clone(), src, entry.kind, entry);
        item.failure = failure.map(|e| e.to_string());
        self.items.push(item);
        (self.progress)(self.items.len() as u64);
    }
}

async fn plan_transfer(
    kind: OperationKind,
    sources: &[Uri],
    destination: &Uri,
    resolver: &dyn ProviderResolver,
    opts: &PlanOptions,
    cancel: &AtomicBool,
    progress: Progress<'_>,
) -> Result<Vec<PlanItem>> {
    let dst = resolver
        .provider(&destination.location)
        .map_err(|e| e.about(destination))?;
    let dst_caps = dst.known_capabilities().await;
    if !dst_caps.writable() {
        return Err(Error::kind(ErrorKind::ReadOnlyFilesystem));
    }
    let dest_entry = dst
        .stat(&destination.path, true, Lane::Interactive)
        .await
        .map_err(|e| e.about(destination))?;
    if !dest_entry.is_dir() {
        return Err(Error::kind(ErrorKind::NotADirectory));
    }
    let mut scan = Scan {
        resolver,
        opts,
        cancel,
        progress,
        kind,
        dst,
        rules: NameRules::from_capabilities(&dst_caps),
        dst_caps,
        as_links: false,
        rename_move: false,
        items: Vec::new(),
        planned: HashMap::new(),
        linked: 0,
        root: VPath::root(),
        hidden_links: false,
        above: Vec::new(),
        folders_above: FoldersAbove::default(),
    };
    for src in sources {
        scan.add_source(src, destination).await?;
    }
    Ok(scan.items)
}

pub(crate) async fn plan_contents(
    kind: OperationKind,
    folder: &PlanItem,
    resolver: &dyn ProviderResolver,
) -> Result<Vec<PlanItem>> {
    let dst = resolver.provider(&folder.dst.location)?;
    let dst_caps = dst.known_capabilities().await;
    let cannot_be_named = || Error::new(ErrorKind::InvalidArgument, "destination has no parent");
    let parent = folder.dst.parent().ok_or_else(cannot_be_named)?;
    let name = folder.dst.name().ok_or_else(cannot_be_named)?;
    let mut scan = Scan {
        resolver,
        opts: &PlanOptions::default(),
        cancel: &AtomicBool::new(false),
        progress: &|_| {},
        kind,
        dst,
        rules: NameRules::from_capabilities(&dst_caps),
        dst_caps,
        as_links: false,
        rename_move: false,
        items: Vec::new(),
        planned: HashMap::new(),
        linked: 0,
        root: VPath::root(),
        hidden_links: false,
        above: Vec::new(),
        folders_above: FoldersAbove::default(),
    };
    scan.start_at(&folder.src, Kind::Dir, &parent).await?;
    let entry = Entry::new(name, Kind::Dir);
    scan.add_node(Node::at(&folder.src, entry), parent, Frame::TOP)
        .await?;
    Ok(scan.items.split_off(1))
}

struct Node {
    src: Uri,
    real: VPath,
    entry: Entry,
    seen: Seen,
    link: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Eq)]
enum Seen {
    Path(VPath),
    Target(Vec<u8>),
}

#[derive(Clone, Copy)]
struct Frame {
    check_dst: bool,
    link_depth: usize,
    through_link: bool,
    keep_source: bool,
}

impl Node {
    fn at(src: &Uri, entry: Entry) -> Self {
        Self {
            src: src.clone(),
            real: src.path.clone(),
            entry,
            seen: Seen::Path(src.path.clone()),
            link: None,
        }
    }
}

impl Frame {
    const TOP: Self = Self {
        check_dst: true,
        link_depth: 0,
        through_link: false,
        keep_source: false,
    };
}

struct Added {
    index: usize,
    dst_dir_exists: bool,
}

struct Pending {
    node: Node,
    parent: Uri,
    frame: Frame,
    depth: usize,
}

struct Descend {
    children: Vec<Node>,
    dst_dir: Uri,
    frame: Frame,
    seen: Seen,
    print: Print,
}

struct Scan<'a> {
    resolver: &'a dyn ProviderResolver,
    opts: &'a PlanOptions,
    cancel: &'a AtomicBool,
    progress: Progress<'a>,
    kind: OperationKind,
    dst: Arc<dyn Provider>,
    dst_caps: Capabilities,
    rules: NameRules,
    as_links: bool,
    rename_move: bool,
    items: Vec<PlanItem>,
    planned: HashMap<Vec<u8>, usize>,
    linked: usize,
    root: VPath,
    hidden_links: bool,
    above: Vec<Print>,
    folders_above: FoldersAbove,
}

impl Scan<'_> {
    async fn add_source(&mut self, src: &Uri, destination: &Uri) -> Result<()> {
        check_cancel(self.cancel)?;
        let name = src
            .name()
            .ok_or_else(|| Error::new(ErrorKind::InvalidArgument, "a location root cannot be copied"))?
            .to_vec();
        let provider = self.resolver.provider(&src.location).map_err(|e| e.about(src))?;
        let entry = provider
            .stat(&src.path, false, Lane::Interactive)
            .await
            .map_err(|e| e.about(src))?;
        let same_location = src.location == destination.location;
        if self.kind == OperationKind::Move && !provider.known_capabilities().await.writable() {
            return Err(Error::kind(ErrorKind::ReadOnlyFilesystem));
        }
        if same_location && entry.is_dir() && destination.path.starts_with(&src.path) {
            return Err(Error::new(
                ErrorKind::InvalidArgument,
                "a folder cannot be copied or moved into itself",
            ));
        }
        if self.kind == OperationKind::Move && same_location && src.parent().as_ref() == Some(destination) {
            return Ok(());
        }
        self.rename_move = self.kind == OperationKind::Move
            && same_location
            && !self
                .crosses_device(&*provider, &src.path, &destination.path)
                .await;
        self.start_at(src, entry.kind, destination).await?;
        let node = Node::at(src, Entry { name, ..entry });
        self.add_node(node, destination.clone(), Frame::TOP).await
    }

    async fn start_at(&mut self, src: &Uri, kind: Kind, destination: &Uri) -> Result<()> {
        let provider = self.resolver.provider(&src.location)?;
        self.as_links = self.links_as_links(src, destination);
        self.root = src.path.clone();
        self.hidden_links = hides_links(&*provider).await;
        self.above = self
            .folders_above
            .prints(&*provider, src, kind, |l| listing_print(l, true))
            .await;
        Ok(())
    }

    async fn crosses_device(&self, provider: &dyn Provider, src: &VPath, destination: &VPath) -> bool {
        let (from, to) = tokio::join!(provider.file_id(src), self.dst.file_id(destination));
        matches!((from, to), (Some(a), Some(b)) if a.device != b.device)
    }

    fn links_as_links(&self, src: &Uri, destination: &Uri) -> bool {
        match self.opts.link_policy {
            LinkPolicy::AsLinks => true,
            LinkPolicy::FollowTargets => false,
            LinkPolicy::Auto => {
                let same_kind = self
                    .opts
                    .same_provider_kind
                    .unwrap_or(src.location == destination.location);
                same_kind && self.dst_caps.has(cap::SYMLINKS)
            }
        }
    }

    async fn add_node(&mut self, node: Node, parent: Uri, frame: Frame) -> Result<()> {
        let mut stack = vec![Pending {
            node,
            parent,
            frame,
            depth: 0,
        }];
        let mut ancestors: Vec<Seen> = Vec::new();
        let mut prints: Vec<Print> = Vec::new();
        while let Some(next) = stack.pop() {
            check_cancel(self.cancel)?;
            ancestors.truncate(next.depth);
            prints.truncate(next.depth);
            let dir = match next.node.entry.kind {
                Kind::Symlink => self.add_link(next.node, &next.parent, next.frame).await?,
                Kind::Dir => Some((next.node, next.frame)),
                kind => {
                    self.add_item(
                        &next.node.src,
                        &next.node.entry,
                        kind,
                        &next.parent,
                        next.frame,
                        None,
                    )
                    .await?;
                    None
                }
            };
            let Some((node, frame)) = dir else { continue };
            let Some(descend) = self
                .add_dir(node, &next.parent, frame, &ancestors, &prints)
                .await?
            else {
                continue;
            };
            ancestors.push(descend.seen);
            prints.push(descend.print);
            stack.extend(descend.children.into_iter().rev().map(|child| Pending {
                node: child,
                parent: descend.dst_dir.clone(),
                frame: descend.frame,
                depth: ancestors.len(),
            }));
        }
        Ok(())
    }

    async fn add_dir(
        &mut self,
        node: Node,
        parent: &Uri,
        frame: Frame,
        ancestors: &[Seen],
        prints: &[Print],
    ) -> Result<Option<Descend>> {
        if ancestors.contains(&node.seen) {
            return Ok(None);
        }
        let added = self
            .add_item(
                &node.src,
                &node.entry,
                Kind::Dir,
                parent,
                frame,
                node.link.clone(),
            )
            .await?;
        let Some(item) = self.items.get(added.index) else {
            return Ok(None);
        };
        let merging = item.conflict.as_ref().is_some_and(|c| c.dst_is_dir);
        if self.rename_move && !merging {
            return Ok(None);
        }
        let dst_dir = item.dst.clone();
        let provider = self.resolver.provider(&node.src.location)?;
        let listing = match children(&*provider, &node.real).await {
            Ok(listing) => listing,
            Err(e) if !ancestors.is_empty() && fails_one_entry(&e) => {
                self.fail(added.index, &e);
                return Ok(None);
            }
            Err(e) => return Err(e.about(&node.src)),
        };
        let print = listing_print(&listing, self.hidden_links);
        if repeats(print, prints) || repeats(print, &self.above) {
            self.fail(added.index, &Error::kind(ErrorKind::LinkLoop));
            return Ok(None);
        }
        let mut kids = Vec::with_capacity(listing.len());
        for entry in listing {
            let real = node.real.join(&entry.name)?;
            kids.push(Node {
                src: Uri::new(node.src.location.clone(), real.clone()),
                seen: Seen::Path(real.clone()),
                real,
                entry,
                link: None,
            });
        }
        Ok(Some(Descend {
            children: kids,
            dst_dir,
            frame: Frame {
                check_dst: added.dst_dir_exists,
                keep_source: frame.keep_source || node.link.is_some(),
                ..frame
            },
            seen: node.seen,
            print,
        }))
    }

    fn fail(&mut self, index: usize, e: &Error) {
        if let Some(item) = self.items.get_mut(index) {
            item.conflict = None;
            item.failure = Some(e.to_string());
        }
    }

    fn add_failed(&mut self, src: &Uri, entry: &Entry, parent: &Uri, e: &Error) -> Result<()> {
        let dst = parent.join(&safe_name(&entry.name, self.rules))?;
        let mut item = item_from(src.clone(), dst, entry.kind, entry);
        item.failure = Some(e.to_string());
        self.items.push(item);
        (self.progress)(self.items.len() as u64);
        Ok(())
    }

    async fn add_link(&mut self, node: Node, parent: &Uri, frame: Frame) -> Result<Option<(Node, Frame)>> {
        let provider = self.resolver.provider(&node.src.location)?;
        let link = match provider.read_link(&node.src.path).await {
            Ok(link) => Some(link),
            Err(e) if leads_somewhere_untold(&node.entry, &e) => None,
            Err(e) if fails_one_entry(&e) => {
                self.add_failed(&node.src, &node.entry, parent, &e)?;
                return Ok(None);
            }
            Err(e) => return Err(e.about(&node.src)),
        };
        if self.as_links && link.is_some() {
            self.add_item(&node.src, &node.entry, Kind::Symlink, parent, frame, link)
                .await?;
            return Ok(None);
        }
        let link_depth = frame.link_depth.saturating_add(1);
        if link_depth > MAX_LINK_DEPTH {
            self.add_failed(&node.src, &node.entry, parent, &Error::kind(ErrorKind::LinkLoop))?;
            return Ok(None);
        }
        let resolved = link
            .as_ref()
            .filter(|_| !frame.through_link)
            .and_then(|link| resolve_link(&node.real, link));
        let chosen = node.src.path == self.root;
        let inside = resolved.as_ref().is_some_and(|r| r.starts_with(&self.root));
        if chosen {
            if let Some(real) = &resolved {
                self.root = real.clone();
            }
        } else if link.is_some() && !inside && !self.opts.follow_links_outside {
            self.add_failed(
                &node.src,
                &node.entry,
                parent,
                &Error::kind(ErrorKind::LinkOutside),
            )?;
            return Ok(None);
        }
        let target = match provider.stat(&node.src.path, true, Lane::Interactive).await {
            Ok(e) => e,
            Err(e) if e.kind == ErrorKind::NotFound && link_gone(&*provider, &node.src.path).await => {
                return Ok(None)
            }
            Err(e) if fails_one_entry(&e) => {
                self.add_failed(&node.src, &node.entry, parent, &e)?;
                return Ok(None);
            }
            Err(e) => return Err(e.about(&node.src)),
        };
        if target.kind == Kind::Symlink {
            self.add_failed(&node.src, &node.entry, parent, &Error::kind(ErrorKind::NotFound))?;
            return Ok(None);
        }
        let followed_link = link.clone().unwrap_or_default();
        let through_link = resolved.is_none();
        let (real, seen) = match (resolved, link) {
            (Some(real), _) => (real.clone(), Seen::Path(real)),
            (None, Some(link)) => (node.real.clone(), Seen::Target(link)),
            (None, None) => (node.real.clone(), Seen::Path(node.real)),
        };
        let followed = Node {
            src: node.src,
            real,
            entry: Entry {
                name: node.entry.name,
                ..target
            },
            seen,
            link: Some(followed_link),
        };
        let frame = Frame {
            link_depth,
            through_link,
            ..frame
        };
        if followed.entry.kind == Kind::Dir {
            return Ok(Some((followed, frame)));
        }
        let kind = followed.entry.kind;
        self.add_item(&followed.src, &followed.entry, kind, parent, frame, None)
            .await?;
        Ok(None)
    }

    async fn add_item(
        &mut self,
        src: &Uri,
        entry: &Entry,
        kind: Kind,
        parent: &Uri,
        frame: Frame,
        link_target: Option<Vec<u8>>,
    ) -> Result<Added> {
        if frame.link_depth > 0 {
            self.linked = self.linked.saturating_add(1);
            if self.linked > self.opts.max_linked_items {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "links here lead to more items than Lautta can copy at once",
                ));
            }
        }
        let safe = safe_name(&entry.name, self.rules);
        let dst = parent.join(&safe)?;
        let mut item = item_from(src.clone(), dst, kind, entry);
        item.link_target = link_target;
        item.keep_source = frame.keep_source;
        if safe != entry.name {
            item.proposed_name = Some(safe);
        }
        let (conflict, dst_dir_exists) = self.detect(&item, frame.check_dst).await?;
        item.conflict = conflict;
        let index = self.items.len();
        self.planned.insert(self.key(&item.dst), index);
        self.items.push(item);
        (self.progress)(self.items.len() as u64);
        Ok(Added {
            index,
            dst_dir_exists,
        })
    }

    fn key(&self, dst: &Uri) -> Vec<u8> {
        if self.rules.case_insensitive {
            fold_name(dst.path.as_bytes())
        } else {
            dst.path.as_bytes().to_vec()
        }
    }

    async fn detect(&self, item: &PlanItem, check_dst: bool) -> Result<(Option<Conflict>, bool)> {
        let src = Side {
            is_dir: item.kind == Kind::Dir,
            size: item.size,
            mtime_ms: item.mtime_ms,
        };
        let mut ctx = ConflictContext {
            dest_can_resume: self.dst_caps.has(cap::RESUME_UPLOAD),
            same_item: item.src == item.dst,
            dest_add_only: self.dst_caps.has(cap::NO_CHANGE),
        };
        if check_dst {
            if let Some(found) = self.stat_dst(&item.dst).await? {
                let dst = side_of(&found);
                ctx.same_item = ctx.same_item || self.same_file(item).await?;
                return Ok((Some(make_conflict(src, dst, ctx)), dst.is_dir));
            }
        }
        let earlier = self
            .planned
            .get(&self.key(&item.dst))
            .and_then(|i| self.items.get(*i));
        let conflict = earlier.map(|e| {
            let dst = Side {
                is_dir: e.kind == Kind::Dir,
                size: e.size,
                mtime_ms: e.mtime_ms,
            };
            make_conflict(src, dst, ctx)
        });
        Ok((conflict, false))
    }

    async fn same_file(&self, item: &PlanItem) -> Result<bool> {
        let src = self
            .resolver
            .provider(&item.src.location)?
            .file_id(&item.src.path)
            .await;
        Ok(src.is_some() && src == self.dst.file_id(&item.dst.path).await)
    }

    async fn stat_dst(&self, dst: &Uri) -> Result<Option<Entry>> {
        match self.dst.stat(&dst.path, false, Lane::Interactive).await {
            Ok(e) => Ok(Some(e)),
            Err(e) if matches!(e.kind, ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
            Err(e) if e.kind == ErrorKind::PermissionDenied && !self.dst_caps.readable() => Ok(None),
            Err(e) => Err(e.about(dst)),
        }
    }
}

fn side_of(e: &Entry) -> Side {
    Side {
        is_dir: e.is_dir(),
        size: e.size,
        mtime_ms: e.modified_ms(),
    }
}

pub fn resolve_link(real: &VPath, target: &[u8]) -> Option<VPath> {
    if target.first() == Some(&b'/') {
        return None;
    }
    let mut parts: Vec<Vec<u8>> = real.parent()?.components().map(<[u8]>::to_vec).collect();
    for comp in target.split(|b| *b == b'/') {
        match comp {
            b"" | b"." => {}
            b".." => {
                parts.pop()?;
            }
            c => parts.push(c.to_vec()),
        }
    }
    VPath::parse(&parts.join(&b'/')).ok()
}

#[cfg(test)]
mod tests {
    use super::entry_failure_tests::{failed, ok, rows};
    use super::*;
    use crate::ops::ConflictChoice;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::StaticResolver;
    use std::sync::atomic::AtomicU64;

    fn uri(loc: &str, path: &str) -> Uri {
        Uri::new(loc, VPath::parse(path.as_bytes()).unwrap())
    }

    fn setup() -> (MemoryProvider, StaticResolver) {
        let mem = MemoryProvider::default();
        let r = StaticResolver::default().with("m", Arc::new(mem.clone()));
        (mem, r)
    }

    async fn plan_with(
        kind: OperationKind,
        sources: &[&str],
        dest: &str,
        r: &StaticResolver,
        opts: &PlanOptions,
    ) -> Result<Plan> {
        let cancel = AtomicBool::new(false);
        Planner::plan(
            kind,
            sources.iter().map(|s| uri("m", s)).collect(),
            uri("m", dest),
            r,
            opts,
            &cancel,
            &|_| {},
        )
        .await
    }

    async fn plan(kind: OperationKind, sources: &[&str], dest: &str, r: &StaticResolver) -> Result<Plan> {
        plan_with(kind, sources, dest, r, &PlanOptions::default()).await
    }

    fn dsts(p: &Plan) -> Vec<String> {
        p.items.iter().map(|i| i.dst.path.display()).collect()
    }

    fn failures(p: &Plan) -> Vec<(String, String)> {
        p.items
            .iter()
            .filter_map(|i| {
                let f = i.failure.as_deref()?;
                Some((i.dst.path.display(), f.split(':').next().unwrap_or(f).to_owned()))
            })
            .collect()
    }

    fn srcs(p: &Plan) -> Vec<String> {
        p.items.iter().map(|i| i.src.path.display()).collect()
    }

    const DEEP: usize = 1000;

    fn deep_tree(mem: &MemoryProvider) -> String {
        let bottom = format!("s/{}", vec!["d"; DEEP].join("/"));
        mem.add_file(&format!("{bottom}/bottom.txt"), b"hello", 0);
        mem.add_dir("dst");
        bottom
    }

    #[tokio::test]
    async fn a_copy_plans_a_tree_a_thousand_folders_deep_parents_first() {
        let (mem, r) = setup();
        let bottom = deep_tree(&mem);
        let p = plan(OperationKind::Copy, &["s"], "dst", &r).await.unwrap();
        assert_eq!(p.items.len(), DEEP + 2);
        assert_eq!(p.items[0].src.path.display(), "s");
        assert_eq!(p.items[DEEP].src.path.display(), bottom);
        assert_eq!(
            p.items[DEEP + 1].dst.path.display(),
            format!("dst/{bottom}/bottom.txt")
        );
        assert!(p
            .items
            .windows(2)
            .all(|w| w[1].src.path.parent().as_ref() == Some(&w[0].src.path)));
    }

    #[tokio::test]
    async fn a_delete_plans_a_tree_a_thousand_folders_deep_children_first() {
        let (mem, r) = setup();
        let bottom = deep_tree(&mem);
        let p = plan(OperationKind::Delete, &["s"], "", &r).await.unwrap();
        assert_eq!(p.items.len(), DEEP + 2);
        assert_eq!(srcs(&p)[0], format!("{bottom}/bottom.txt"));
        assert_eq!(srcs(&p)[DEEP + 1], "s");
        assert!(p
            .items
            .windows(2)
            .all(|w| w[0].src.path.parent().as_ref() == Some(&w[1].src.path)));
    }

    #[tokio::test]
    async fn copy_scans_parents_first_with_totals() {
        let (mem, r) = setup();
        mem.add_file("s/d/b.txt", b"12345", 7);
        mem.add_file("s/d/a.txt", b"123", 8);
        mem.add_file("s/d/sub/c", b"1", 9);
        mem.add_file("s/f", b"1234567890", 10);
        mem.add_dir("dst");
        let p = plan(OperationKind::Copy, &["s/d", "s/f"], "dst", &r)
            .await
            .unwrap();
        assert_eq!(
            srcs(&p),
            vec!["s/d", "s/d/a.txt", "s/d/b.txt", "s/d/sub", "s/d/sub/c", "s/f"]
        );
        assert_eq!(
            dsts(&p),
            vec![
                "dst/d",
                "dst/d/a.txt",
                "dst/d/b.txt",
                "dst/d/sub",
                "dst/d/sub/c",
                "dst/f"
            ]
        );
        assert_eq!(p.items[0].kind, Kind::Dir);
        assert_eq!(p.items[0].size, None);
        assert_eq!(p.items[1].size, Some(3));
        assert_eq!(p.items[1].mtime_ms, Some(8));
        assert_eq!(p.items[1].mode, Some(0o644));
        assert_eq!(p.totals.files, 4);
        assert_eq!(p.totals.dirs, 2);
        assert_eq!(p.totals.bytes, 19);
        assert_eq!(p.totals.conflicts, 0);
        assert_eq!(p.totals.renamed, 0);
        assert!(!p.needs_summary);
        assert_eq!(p.kind, OperationKind::Copy);
        assert_eq!(p.destination, uri("m", "dst"));
    }

    #[tokio::test]
    async fn conflicts_are_found_by_stat_at_destination() {
        let (mem, r) = setup();
        mem.add_file("s/a", b"new!", 100);
        mem.add_file("s/d/x", b"1", 1);
        mem.add_file("s/d/y", b"2", 1);
        mem.add_file("dst/a", b"old", 50);
        mem.add_file("dst/d/x", b"1", 1);
        let p = plan(OperationKind::Copy, &["s/a", "s/d"], "dst", &r)
            .await
            .unwrap();
        assert_eq!(p.totals.conflicts, 3);
        let c = p.items[0].conflict.as_ref().unwrap();
        assert!(!c.dst_is_dir && !c.src_is_dir);
        assert_eq!((c.src_size, c.dst_size), (Some(4), Some(3)));
        assert_eq!((c.src_mtime_ms, c.dst_mtime_ms), (Some(100), Some(50)));
        assert!(c.choices.contains(&ConflictChoice::ReplaceIfNewer));
        let dir = p.items[1].conflict.as_ref().unwrap();
        assert!(dir.dst_is_dir && dir.src_is_dir);
        assert!(dir.choices.contains(&ConflictChoice::Merge));
        assert_eq!(srcs(&p), vec!["s/a", "s/d", "s/d/x", "s/d/y"]);
        assert!(p.items[2].conflict.is_some());
        assert!(p.items[3].conflict.is_none());
    }

    #[tokio::test]
    async fn children_of_a_new_folder_are_not_looked_up() {
        let (mem, r) = setup();
        mem.add_file("s/d/x", b"1", 1);
        mem.add_dir("dst");
        let p = plan(OperationKind::Copy, &["s/d"], "dst", &r).await.unwrap();
        assert!(p.items.iter().all(|i| i.conflict.is_none()));
        let calls = mem.calls();
        assert!(!calls.iter().any(|c| c.contains("dst/d/x")), "{calls:?}");
    }

    #[tokio::test]
    async fn same_name_sources_conflict_inside_the_plan() {
        let (mem, r) = setup();
        mem.add_file("a/x.txt", b"1", 1);
        mem.add_file("b/x.txt", b"22", 2);
        mem.add_dir("dst");
        let p = plan(OperationKind::Copy, &["a/x.txt", "b/x.txt"], "dst", &r)
            .await
            .unwrap();
        assert!(p.items[0].conflict.is_none());
        let c = p.items[1].conflict.as_ref().unwrap();
        assert_eq!(c.dst_size, Some(1));
        assert_eq!(p.totals.conflicts, 1);
    }

    #[tokio::test]
    async fn merging_two_same_named_folders_checks_children_against_the_plan() {
        let (mem, r) = setup();
        mem.add_file("a/d/x", b"1", 1);
        mem.add_file("b/d/x", b"2", 1);
        mem.add_dir("dst");
        let p = plan(OperationKind::Copy, &["a/d", "b/d"], "dst", &r)
            .await
            .unwrap();
        assert_eq!(srcs(&p), vec!["a/d", "a/d/x", "b/d", "b/d/x"]);
        assert!(p.items[2].conflict.as_ref().unwrap().dst_is_dir);
        assert!(p.items[3].conflict.is_some());
    }

    #[tokio::test]
    async fn copy_onto_itself_offers_keep_both_and_skip_only() {
        let (mem, r) = setup();
        mem.add_file("d/a", b"1", 1);
        let p = plan(OperationKind::Copy, &["d/a"], "d", &r).await.unwrap();
        let c = p.items[0].conflict.as_ref().unwrap();
        assert_eq!(c.choices, vec![ConflictChoice::KeepBoth, ConflictChoice::Skip]);
    }

    #[tokio::test]
    async fn folder_into_itself_or_its_subfolder_is_rejected() {
        let (mem, r) = setup();
        mem.add_file("a/b/c", b"1", 1);
        for kind in [OperationKind::Copy, OperationKind::Move] {
            for dest in ["a", "a/b"] {
                let err = plan(kind, &["a"], dest, &r).await.unwrap_err();
                assert_eq!(err.kind, ErrorKind::InvalidArgument, "{kind:?} {dest}");
            }
        }
        mem.add_dir("ab");
        plan(OperationKind::Copy, &["a"], "ab", &r).await.unwrap();
    }

    #[tokio::test]
    async fn same_location_move_is_one_rename_item_without_recursion() {
        let (mem, r) = setup();
        mem.add_file("s/d/x", b"123", 1);
        mem.add_file("s/d/sub/y", b"1", 1);
        mem.add_dir("dst");
        let p = plan(OperationKind::Move, &["s/d"], "dst", &r).await.unwrap();
        assert_eq!(srcs(&p), vec!["s/d"]);
        assert_eq!(dsts(&p), vec!["dst/d"]);
        assert_eq!(p.totals.bytes, 0);
        assert_eq!(p.totals.dirs, 1);
        assert!(
            !mem.calls().iter().any(|c| c.starts_with("list s/d")),
            "{:?}",
            mem.calls()
        );
    }

    #[tokio::test]
    async fn same_location_move_of_files_moves_no_bytes_but_a_copy_does() {
        let (mem, r) = setup();
        mem.add_file("s/f", b"12345", 1);
        mem.add_dir("dst");
        let p = plan(OperationKind::Move, &["s/f"], "dst", &r).await.unwrap();
        assert_eq!((p.totals.files, p.totals.bytes), (1, 0));
        let p = plan(OperationKind::Copy, &["s/f"], "dst", &r).await.unwrap();
        assert_eq!((p.totals.files, p.totals.bytes), (1, 5));
    }

    #[tokio::test]
    async fn same_location_move_onto_existing_folder_recurses_to_merge() {
        let (mem, r) = setup();
        mem.add_file("s/d/x", b"1", 1);
        mem.add_file("dst/d/x", b"1", 1);
        let p = plan(OperationKind::Move, &["s/d"], "dst", &r).await.unwrap();
        assert_eq!(srcs(&p), vec!["s/d", "s/d/x"]);
        assert!(p.items[1].conflict.is_some());
    }

    #[tokio::test]
    async fn move_into_its_own_folder_is_a_no_op() {
        let (mem, r) = setup();
        mem.add_file("s/a", b"1", 1);
        mem.add_file("s/b", b"1", 1);
        mem.add_dir("dst");
        let p = plan(OperationKind::Move, &["s/a", "s/b"], "s", &r).await.unwrap();
        assert!(p.items.is_empty());
        let p = plan(OperationKind::Move, &["s/a", "s/b"], "dst", &r)
            .await
            .unwrap();
        assert_eq!(p.items.len(), 2);
    }

    #[tokio::test]
    async fn cross_location_move_counts_bytes() {
        let (mem, _) = setup();
        let other = MemoryProvider::default();
        other.add_dir("in");
        mem.add_file("f", b"12345", 1);
        let r = StaticResolver::default()
            .with("m", Arc::new(mem.clone()))
            .with("o", Arc::new(other));
        let cancel = AtomicBool::new(false);
        let p = Planner::plan(
            OperationKind::Move,
            vec![uri("m", "f")],
            uri("o", "in"),
            &r,
            &PlanOptions::default(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(p.totals.bytes, 5);
        assert_eq!(p.items[0].dst, uri("o", "in/f"));
    }

    #[tokio::test]
    async fn summary_thresholds() {
        let (mem, r) = setup();
        mem.add_file("s/a", b"1234", 1);
        mem.add_file("s/b", b"1234", 1);
        mem.add_dir("dst");
        let mut opts = PlanOptions {
            threshold_items: 2,
            ..PlanOptions::default()
        };
        let p = plan_with(OperationKind::Copy, &["s/a", "s/b"], "dst", &r, &opts)
            .await
            .unwrap();
        assert!(!p.needs_summary, "2 items is not more than 2");
        opts.threshold_items = 1;
        let p = plan_with(OperationKind::Copy, &["s/a", "s/b"], "dst", &r, &opts)
            .await
            .unwrap();
        assert!(p.needs_summary);
        let opts = PlanOptions {
            threshold_bytes: 8,
            ..PlanOptions::default()
        };
        let p = plan_with(OperationKind::Copy, &["s/a", "s/b"], "dst", &r, &opts)
            .await
            .unwrap();
        assert!(!p.needs_summary, "8 bytes is not more than 8");
        let opts = PlanOptions {
            threshold_bytes: 7,
            ..PlanOptions::default()
        };
        let p = plan_with(OperationKind::Copy, &["s/a", "s/b"], "dst", &r, &opts)
            .await
            .unwrap();
        assert!(p.needs_summary);
        let d = PlanOptions::default();
        assert_eq!((d.threshold_items, d.threshold_bytes), (1000, 1 << 30));
    }

    #[tokio::test]
    async fn delete_plan_lists_children_first_and_counts() {
        let (mem, r) = setup();
        mem.add_file("d/b", b"12", 1);
        mem.add_file("d/sub/c", b"123", 1);
        mem.add_file("f", b"1", 1);
        let p = plan(OperationKind::Delete, &["d", "f"], "", &r).await.unwrap();
        assert_eq!(srcs(&p), vec!["d/b", "d/sub/c", "d/sub", "d", "f"]);
        assert!(p.items.iter().all(|i| i.src == i.dst && i.conflict.is_none()));
        assert_eq!(p.totals.files, 3);
        assert_eq!(p.totals.dirs, 2);
        assert_eq!(p.totals.bytes, 6);
    }

    #[tokio::test]
    async fn a_folder_the_server_deletes_in_one_go_is_one_item() {
        for (flags, items) in [
            (&[cap::WRITE][..], vec!["a/f", "a/sub/g", "a/sub", "a", "x"]),
            (&[cap::WRITE, cap::RECURSIVE_DELETE], vec!["a", "x"]),
        ] {
            let mem = MemoryProvider::new(Capabilities::with(flags));
            for f in ["a/f", "a/sub/g", "x"] {
                mem.add_file(f, b"1", 1);
            }
            let r = StaticResolver::default().with("m", Arc::new(mem));
            let p = plan(OperationKind::Delete, &["a", "x"], "", &r).await.unwrap();
            assert_eq!(srcs(&p), items);
        }
    }

    #[tokio::test]
    async fn deleting_a_link_that_does_not_tell_where_it_leads_removes_only_the_link() {
        let src = MemoryProvider::default().with_untold_links();
        src.add_file("shared/x", b"22", 1);
        src.add_symlink("s/linked", "../shared");
        let r = StaticResolver::default().with("m", Arc::new(src));
        let p = plan(OperationKind::Delete, &["s"], "", &r).await.unwrap();
        assert_eq!(srcs(&p), ["s/linked", "s"]);
        assert_eq!(p.items[0].kind, Kind::Symlink);
    }

    #[tokio::test]
    async fn delete_does_not_follow_symlinks() {
        let (mem, r) = setup();
        mem.add_file("real/x", b"1", 1);
        mem.add_dir("d");
        mem.add_symlink("d/l", "/real");
        let p = plan(OperationKind::Delete, &["d"], "", &r).await.unwrap();
        assert_eq!(srcs(&p), vec!["d/l", "d"]);
        assert_eq!(p.items[0].kind, Kind::Symlink);
    }

    #[tokio::test]
    async fn unsupported_kinds_and_bad_destinations() {
        let (mem, r) = setup();
        mem.add_file("f", b"1", 1);
        mem.add_file("g", b"1", 1);
        let err = plan(OperationKind::Compress, &["f"], "", &r).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidArgument);
        let err = plan(OperationKind::Copy, &["f"], "g", &r).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotADirectory);
        let err = plan(OperationKind::Copy, &["f"], "nope", &r).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        let err = plan(OperationKind::Copy, &["missing"], "", &r).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        let err = plan(OperationKind::Copy, &[""], "", &r).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidArgument);
        let err = plan(OperationKind::Copy, &["f"], "", &StaticResolver::default())
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn errors_name_the_item_that_failed() {
        let (mem, r) = setup();
        mem.add_file("s/a/x", b"1", 1);
        mem.add_file("s/b/y", b"1", 1);
        mem.add_symlink("s/b/l", "x");
        mem.add_dir("dst");
        let subject = |e: Error| e.subject.map(|u| u.to_string());
        let err = plan(OperationKind::Copy, &["s/a"], "gone", &r).await.unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "gone").to_string()));
        let err = plan(OperationKind::Copy, &["s/a", "s/c"], "dst", &r)
            .await
            .unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "s/c").to_string()));
        mem.fail_next("list", "s/b", Error::kind(ErrorKind::PermissionDenied));
        let err = plan(OperationKind::Copy, &["s/a", "s/b"], "dst", &r)
            .await
            .unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "s/b").to_string()));
        mem.fail_next("read_link", "s/b/l", Error::kind(ErrorKind::ConnectionLost));
        let err = plan(OperationKind::Copy, &["s/b"], "dst", &r).await.unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "s/b/l").to_string()));
        mem.fail_next("stat", "s/b/l", Error::kind(ErrorKind::ConnectionLost));
        let opts = PlanOptions {
            link_policy: LinkPolicy::FollowTargets,
            ..PlanOptions::default()
        };
        let err = plan_with(OperationKind::Copy, &["s/b"], "dst", &r, &opts)
            .await
            .unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "s/b/l").to_string()));
        mem.fail_next("stat", "dst/a", Error::kind(ErrorKind::ConnectionLost));
        let err = plan(OperationKind::Copy, &["s/a"], "dst", &r).await.unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "dst/a").to_string()));
        mem.fail_next("list", "s/a", Error::kind(ErrorKind::PermissionDenied));
        let err = plan(OperationKind::Delete, &["s/a"], "", &r).await.unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "s/a").to_string()));
        let err = plan(OperationKind::Delete, &["s/zz"], "", &r).await.unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "s/zz").to_string()));
        let none = StaticResolver::default();
        let err = plan(OperationKind::Copy, &["s/a"], "dst", &none)
            .await
            .unwrap_err();
        assert_eq!(subject(err), Some(uri("m", "dst").to_string()));
    }

    #[tokio::test]
    async fn read_only_destination_or_move_source_is_refused() {
        let ro = MemoryProvider::new(Capabilities::with(&[cap::READ_ONLY]));
        ro.add_file("f", b"1", 1);
        ro.add_dir("d");
        let (mem, _) = setup();
        mem.add_dir("w");
        let r = StaticResolver::default()
            .with("ro", Arc::new(ro))
            .with("m", Arc::new(mem));
        let cancel = AtomicBool::new(false);
        let go = |kind, from: Uri, to: Uri| {
            let r = &r;
            let cancel = &cancel;
            async move { Planner::plan(kind, vec![from], to, r, &PlanOptions::default(), cancel, &|_| {}).await }
        };
        let e = go(OperationKind::Copy, uri("ro", "f"), uri("ro", "d"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ReadOnlyFilesystem);
        go(OperationKind::Copy, uri("ro", "f"), uri("m", "w"))
            .await
            .unwrap();
        let e = go(OperationKind::Move, uri("ro", "f"), uri("m", "w"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ReadOnlyFilesystem);
    }

    #[tokio::test]
    async fn cancel_stops_the_scan() {
        let (mem, r) = setup();
        mem.add_file("s/a", b"1", 1);
        mem.add_dir("dst");
        let cancel = AtomicBool::new(true);
        for kind in [OperationKind::Copy, OperationKind::Delete] {
            let err = Planner::plan(
                kind,
                vec![uri("m", "s")],
                uri("m", "dst"),
                &r,
                &PlanOptions::default(),
                &cancel,
                &|_| {},
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind, ErrorKind::Canceled);
        }
    }

    #[tokio::test]
    async fn progress_counts_items() {
        let (mem, r) = setup();
        mem.add_file("s/a", b"1", 1);
        mem.add_file("s/b", b"1", 1);
        mem.add_dir("dst");
        let last = AtomicU64::new(0);
        let calls = AtomicU64::new(0);
        let cancel = AtomicBool::new(false);
        let p = Planner::plan(
            OperationKind::Copy,
            vec![uri("m", "s")],
            uri("m", "dst"),
            &r,
            &PlanOptions::default(),
            &cancel,
            &|n| {
                last.store(n, Ordering::SeqCst);
                calls.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
        assert_eq!(p.items.len(), 3);
        assert_eq!(last.load(Ordering::SeqCst), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    fn restricted_dest() -> (MemoryProvider, MemoryProvider, StaticResolver) {
        let src = MemoryProvider::default();
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::RESTRICTED_NAMES]));
        dst.add_dir("fat");
        let r = StaticResolver::default()
            .with("s", Arc::new(src.clone()))
            .with("d", Arc::new(dst.clone()));
        (src, dst, r)
    }

    #[tokio::test]
    async fn invalid_destination_names_get_safe_names() {
        let (src, dst, r) = restricted_dest();
        src.add_file("x/a:b.txt", b"1", 1);
        src.add_file("x/ok.txt", b"1", 1);
        src.add_file("x/a_b.txt", b"1", 1);
        src.add_file("y/q?/CON", b"1", 1);
        dst.add_file("fat/ok.txt", b"1", 1);
        let cancel = AtomicBool::new(false);
        let sources = ["x/a:b.txt", "x/a_b.txt", "x/ok.txt", "y/q?"];
        let p = Planner::plan(
            OperationKind::Copy,
            sources.iter().map(|s| uri("s", s)).collect(),
            uri("d", "fat"),
            &r,
            &PlanOptions::default(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(
            dsts(&p),
            vec![
                "fat/a_b.txt",
                "fat/a_b.txt",
                "fat/ok.txt",
                "fat/q_",
                "fat/q_/CON_"
            ]
        );
        assert_eq!(p.items[0].proposed_name.as_deref(), Some(&b"a_b.txt"[..]));
        assert_eq!(p.items[1].proposed_name, None);
        assert_eq!(p.items[3].proposed_name.as_deref(), Some(&b"q_"[..]));
        assert_eq!(p.items[4].proposed_name.as_deref(), Some(&b"CON_"[..]));
        assert_eq!(p.totals.renamed, 3);
        assert!(p.items[0].conflict.is_none());
        assert!(p.items[1].conflict.is_some());
        assert!(p.items[2].conflict.is_some());
        assert!(p.items[4].conflict.is_none());
    }

    #[tokio::test]
    async fn resume_is_offered_only_for_capable_destinations() {
        let (mem, r) = setup();
        mem.add_file("s/f", &[0u8; 100], 5);
        mem.add_file("dst/f", &[0u8; 40], 1);
        let p = plan(OperationKind::Copy, &["s/f"], "dst", &r).await.unwrap();
        let c = p.items[0].conflict.as_ref().unwrap();
        assert!(c.resumable, "memory provider has ResumeUpload");

        let no_resume = MemoryProvider::new(Capabilities::with(&[cap::WRITE]));
        no_resume.add_file("s/f", &[0u8; 100], 5);
        no_resume.add_file("dst/f", &[0u8; 40], 1);
        let r2 = StaticResolver::default().with("m", Arc::new(no_resume));
        let p = plan(OperationKind::Copy, &["s/f"], "dst", &r2).await.unwrap();
        assert!(!p.items[0].conflict.as_ref().unwrap().resumable);
    }

    #[tokio::test]
    async fn symlinks_are_copied_as_links_when_possible() {
        let (mem, r) = setup();
        mem.add_file("s/real", b"12345", 1);
        mem.add_symlink("s/l", "real");
        mem.add_dir("dst");
        let p = plan(OperationKind::Copy, &["s/l"], "dst", &r).await.unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].kind, Kind::Symlink);
        assert_eq!(p.items[0].link_target.as_deref(), Some(&b"real"[..]));
        assert_eq!(p.items[0].size, None);
    }

    #[tokio::test]
    async fn symlinks_are_followed_across_provider_kinds_or_without_capability() {
        let (mem, r) = setup();
        mem.add_file("s/real", b"12345", 1);
        mem.add_symlink("s/l", "real");
        mem.add_dir("dst");
        for opts in [
            PlanOptions {
                same_provider_kind: Some(false),
                ..PlanOptions::default()
            },
            PlanOptions {
                link_policy: LinkPolicy::FollowTargets,
                ..PlanOptions::default()
            },
        ] {
            let p = plan_with(OperationKind::Copy, &["s/l"], "dst", &r, &opts)
                .await
                .unwrap();
            assert_eq!(p.items[0].kind, Kind::File);
            assert_eq!(p.items[0].size, Some(5));
            assert_eq!(p.items[0].link_target, None);
            assert_eq!(p.items[0].dst, uri("m", "dst/l"));
            assert_eq!(p.items[0].src, uri("m", "s/l"));
        }
        let nolink = MemoryProvider::new(Capabilities::with(&[cap::WRITE]));
        nolink.add_file("s/real", b"12345", 1);
        nolink.add_symlink("s/l", "real");
        nolink.add_dir("dst");
        let r2 = StaticResolver::default().with("m", Arc::new(nolink));
        let p = plan(OperationKind::Copy, &["s/l"], "dst", &r2).await.unwrap();
        assert_eq!(p.items[0].kind, Kind::File);
        let forced = PlanOptions {
            link_policy: LinkPolicy::AsLinks,
            same_provider_kind: Some(false),
            ..PlanOptions::default()
        };
        let p = plan_with(OperationKind::Copy, &["s/l"], "dst", &r2, &forced)
            .await
            .unwrap();
        assert_eq!(p.items[0].kind, Kind::Symlink);
    }

    fn follow() -> PlanOptions {
        PlanOptions {
            link_policy: LinkPolicy::FollowTargets,
            follow_links_outside: true,
            ..PlanOptions::default()
        }
    }

    #[tokio::test]
    async fn followed_folder_links_are_copied_as_folders() {
        let (mem, r) = setup();
        mem.add_file("real/x", b"1", 1);
        mem.add_dir("s");
        mem.add_symlink("s/l", "/real");
        mem.add_dir("dst");
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(dsts(&p), vec!["dst/s", "dst/s/l", "dst/s/l/x"]);
        assert_eq!(p.items[1].kind, Kind::Dir);
        assert_eq!(p.items[2].src, uri("m", "s/l/x"));
    }

    fn link_to_file() -> (MemoryProvider, StaticResolver) {
        let (mem, r) = setup();
        mem.add_file("real/x", b"1", 1);
        mem.add_file("s/a", b"1", 1);
        mem.add_symlink("s/l", "/real/x");
        mem.add_dir("dst");
        (mem, r)
    }

    #[tokio::test]
    async fn a_link_that_vanishes_before_it_is_followed_is_skipped() {
        let (mem, r) = link_to_file();
        for _ in 0..2 {
            mem.fail_next("stat", "s/l", Error::kind(ErrorKind::NotFound));
        }
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(dsts(&p), vec!["dst/s", "dst/s/a"]);
    }

    #[tokio::test]
    async fn a_broken_link_is_a_failed_item_not_dropped() {
        let (mem, r) = setup();
        mem.add_file("s/d/a.txt", b"1", 1);
        mem.add_symlink("s/d/broken", "missing");
        mem.add_dir("dst");
        let p = plan_with(OperationKind::Copy, &["s/d"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("dst/d"),
                ok("dst/d/a.txt"),
                failed("dst/d/broken", ErrorKind::NotFound)
            ]
        );
    }

    #[tokio::test]
    async fn a_link_whose_target_is_missing_is_a_failed_item_not_dropped() {
        let (mem, r) = link_to_file();
        mem.fail_next("stat", "s/l", Error::kind(ErrorKind::NotFound));
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(
            rows(&p),
            vec![ok("dst/s"), ok("dst/s/a"), failed("dst/s/l", ErrorKind::NotFound)]
        );
    }

    #[tokio::test]
    async fn a_broken_link_in_a_phone_folder_is_a_failed_item_not_dropped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("s/d")).unwrap();
        std::fs::create_dir(d.path().join("dst")).unwrap();
        std::fs::write(d.path().join("s/d/a.txt"), b"1").unwrap();
        std::os::unix::fs::symlink("missing", d.path().join("s/d/broken")).unwrap();
        let local = crate::provider::local::LocalProvider::new(d.path().to_path_buf());
        let r = StaticResolver::default().with("m", Arc::new(local));
        let p = plan_with(OperationKind::Copy, &["s/d"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("dst/d"),
                ok("dst/d/a.txt"),
                failed("dst/d/broken", ErrorKind::NotFound)
            ]
        );
    }

    #[tokio::test]
    async fn connection_errors_while_following_a_link_fail_the_plan() {
        let (mem, r) = link_to_file();
        mem.fail_next("stat", "s/l", Error::kind(ErrorKind::ConnectionLost));
        let err = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
    }

    #[tokio::test]
    async fn a_link_whose_target_cannot_be_read_fails_alone() {
        let (mem, r) = link_to_file();
        mem.fail_next("stat", "s/l", Error::kind(ErrorKind::PermissionDenied));
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(dsts(&p), vec!["dst/s", "dst/s/a", "dst/s/l"]);
        assert_eq!(failures(&p), vec![("dst/s/l".into(), "PermissionDenied".into())]);
    }

    #[tokio::test]
    async fn a_link_that_cannot_be_read_fails_alone() {
        let (mem, r) = link_to_file();
        mem.fail_next("read_link", "s/l", Error::new(ErrorKind::Io, "bad block"));
        let p = plan(OperationKind::Copy, &["s"], "dst", &r).await.unwrap();
        assert_eq!(dsts(&p), vec!["dst/s", "dst/s/a", "dst/s/l"]);
        assert_eq!(p.items[2].failure.as_deref(), Some("Io: bad block"));
        assert_eq!(p.items[2].kind, Kind::Symlink);
    }

    #[tokio::test]
    async fn a_failing_destination_lookup_fails_the_plan() {
        let (mem, r) = setup();
        mem.add_file("s/a", b"1", 1);
        mem.add_dir("dst");
        mem.fail_next("stat", "dst/a", Error::kind(ErrorKind::PermissionDenied));
        let err = plan(OperationKind::Copy, &["s/a"], "dst", &r).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn a_link_back_to_a_folder_two_levels_up_is_skipped() {
        let src = MemoryProvider::default();
        src.add_symlink("a/b/up", "../../a");
        let dst = MemoryProvider::default();
        dst.add_dir("d");
        let r = StaticResolver::default()
            .with("s", Arc::new(src))
            .with("d", Arc::new(dst));
        let cancel = AtomicBool::new(false);
        let p = Planner::plan(
            OperationKind::Copy,
            vec![uri("s", "a")],
            uri("d", "d"),
            &r,
            &follow(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(dsts(&p), vec!["d/a", "d/a/b"]);
    }

    #[tokio::test]
    async fn link_loops_are_skipped() {
        let src = MemoryProvider::default();
        src.add_file("a/x", b"1", 1);
        src.add_symlink("a/loop", "..");
        src.add_symlink("a/self", "/a");
        let dst = MemoryProvider::default();
        dst.add_dir("d");
        let r = StaticResolver::default()
            .with("s", Arc::new(src))
            .with("d", Arc::new(dst));
        let cancel = AtomicBool::new(false);
        let p = Planner::plan(
            OperationKind::Copy,
            vec![uri("s", "a")],
            uri("d", "d"),
            &r,
            &follow(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(
            dsts(&p),
            vec![
                "d/a",
                "d/a/loop",
                "d/a/self",
                "d/a/self/loop",
                "d/a/self/loop/a",
                "d/a/self/loop/a/x",
                "d/a/self/x",
                "d/a/x"
            ]
        );
        assert_eq!(p.items[1].kind, Kind::Dir);
    }

    #[tokio::test]
    async fn links_that_climb_out_are_followed_through_the_link() {
        let mem = MemoryProvider::default().rooted_at("/home/alice");
        let r = StaticResolver::default().with("m", Arc::new(mem.clone()));
        mem.add_file("src/alpha/x", b"1", 1);
        mem.add_symlink("src/alpha/back", "../../../alice/src/alpha");
        mem.add_symlink("nas/Photos", "../../alice/src/alpha");
        mem.add_dir("dst");
        let p = plan_with(OperationKind::Copy, &["nas"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(
            dsts(&p),
            vec![
                "dst/nas",
                "dst/nas/Photos",
                "dst/nas/Photos/back",
                "dst/nas/Photos/back/x",
                "dst/nas/Photos/x"
            ]
        );
        assert_eq!(p.items[1].kind, Kind::Dir);
        assert_eq!(p.items[4].src, uri("m", "nas/Photos/x"));
    }

    #[tokio::test]
    async fn absolute_links_are_followed_through_the_link() {
        let mem = MemoryProvider::default().rooted_at("/home/alice");
        let r = StaticResolver::default().with("m", Arc::new(mem.clone()));
        mem.add_file("src/alpha/x", b"1", 1);
        mem.add_symlink("nas/Photos", "/home/alice/src/alpha");
        mem.add_dir("dst");
        let p = plan_with(OperationKind::Copy, &["nas"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(dsts(&p), vec!["dst/nas", "dst/nas/Photos", "dst/nas/Photos/x"]);
        assert_eq!(p.items[1].kind, Kind::Dir);
        assert_eq!(p.items[2].src, uri("m", "nas/Photos/x"));
    }

    #[tokio::test]
    async fn sibling_link_to_same_folder_is_copied_twice_not_a_loop() {
        let (mem, r) = setup();
        mem.add_file("real/x", b"1", 1);
        mem.add_dir("s");
        mem.add_symlink("s/l1", "/real");
        mem.add_symlink("s/l2", "/real");
        mem.add_dir("dst");
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap();
        assert_eq!(p.items.len(), 5);
    }

    #[tokio::test]
    async fn links_that_fan_out_keep_the_plan_bounded() {
        let (mem, r) = setup();
        mem.add_file("l0/f", b"1", 1);
        for k in 1..=16 {
            mem.add_dir(&format!("l{k}"));
            mem.add_symlink(&format!("l{k}/a"), &format!("/l{}", k - 1));
            mem.add_symlink(&format!("l{k}/b"), &format!("/l{}", k - 1));
        }
        mem.add_dir("s");
        mem.add_symlink("s/start", "/l16");
        mem.add_dir("dst");
        let opts = PlanOptions {
            max_linked_items: 1000,
            ..follow()
        };
        let Err(err) = plan_with(OperationKind::Copy, &["s"], "dst", &r, &opts).await else {
            panic!("planned past the budget for linked items");
        };
        assert_eq!(err.kind, ErrorKind::Unsupported, "{err:?}");
    }

    #[tokio::test]
    async fn only_items_reached_through_links_count_against_their_budget() {
        let (mem, r) = setup();
        for name in ["x", "y", "z"] {
            mem.add_file(&format!("l0/{name}"), b"1", 1);
        }
        for i in 0..10 {
            mem.add_file(&format!("s/plain{i}"), b"1", 1);
        }
        mem.add_symlink("s/start", "/l0");
        mem.add_dir("dst");
        let within = PlanOptions {
            max_linked_items: 4,
            ..follow()
        };
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &within)
            .await
            .unwrap();
        assert_eq!(p.items.len(), 15);
        let over = PlanOptions {
            max_linked_items: 3,
            ..follow()
        };
        plan_with(OperationKind::Copy, &["s"], "dst", &r, &over)
            .await
            .unwrap_err();
    }

    #[tokio::test]
    async fn long_link_chains_hit_the_depth_limit() {
        let (mem, r) = setup();
        mem.add_file("d0/leaf", b"1", 1);
        mem.add_dir("s");
        for i in 1..=45 {
            mem.add_dir(&format!("d{i}"));
            mem.add_symlink(&format!("d{i}/n"), &format!("/d{}", i - 1));
        }
        mem.add_symlink("s/start", "/d45");
        mem.add_dir("dst");
        let p = plan_with(OperationKind::Copy, &["s"], "dst", &r, &follow())
            .await
            .unwrap();
        let followed = p.items.iter().filter(|i| i.failure.is_none());
        let deepest = followed.map(|i| i.dst.path.depth()).max().unwrap();
        assert_eq!(deepest, 2 + MAX_LINK_DEPTH);
        assert!(!dsts(&p).iter().any(|d| d.ends_with("leaf")));
        let failed: Vec<_> = p.items.iter().filter_map(|i| i.failure.as_deref()).collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].starts_with("LinkLoop"), "{failed:?}");
    }

    #[test]
    fn link_targets_resolve_lexically() {
        let p = |s: &str| VPath::parse(s.as_bytes()).unwrap();
        assert_eq!(resolve_link(&p("a/b/l"), b"../c"), Some(p("a/c")));
        assert_eq!(resolve_link(&p("a/b/l"), b"c/./d"), Some(p("a/b/c/d")));
        assert_eq!(
            resolve_link(&p("a/b/l"), b"/x/y"),
            None,
            "absolute targets are the server's"
        );
        assert_eq!(resolve_link(&p("a/l"), b".."), Some(p("")));
        assert_eq!(resolve_link(&p("a/l"), b"../.."), None);
        assert_eq!(resolve_link(&p("l"), b"x"), Some(p("x")));
        assert_eq!(resolve_link(&p(""), b"x"), None);
        assert_eq!(resolve_link(&p("a/l"), b"x//y"), Some(p("a/x/y")));
    }

    #[tokio::test]
    async fn case_insensitive_destination_detects_name_collisions_in_plan() {
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::CASE_INSENSITIVE]));
        dst.add_dir("d");
        let src = MemoryProvider::default();
        src.add_file("a/Photo.jpg", b"1", 1);
        src.add_file("b/photo.JPG", b"1", 1);
        let r = StaticResolver::default()
            .with("s", Arc::new(src))
            .with("d", Arc::new(dst));
        let cancel = AtomicBool::new(false);
        let p = Planner::plan(
            OperationKind::Copy,
            vec![uri("s", "a/Photo.jpg"), uri("s", "b/photo.JPG")],
            uri("d", "d"),
            &r,
            &PlanOptions::default(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap();
        assert!(p.items[1].conflict.is_some());
    }

    #[tokio::test]
    async fn greek_sigma_forms_are_one_name_on_a_case_insensitive_destination() {
        let dst = MemoryProvider::new(Capabilities::with(&[cap::WRITE, cap::CASE_INSENSITIVE]));
        dst.add_dir("d");
        let src = MemoryProvider::default();
        for name in ["\u{3c3}.txt", "\u{3a3}.txt", "\u{3c2}.txt"] {
            src.add_file(&format!("n/{name}"), b"1", 1);
        }
        let r = StaticResolver::default()
            .with("s", Arc::new(src))
            .with("d", Arc::new(dst));
        let cancel = AtomicBool::new(false);
        let p = Planner::plan(
            OperationKind::Copy,
            vec![uri("s", "n")],
            uri("d", "d"),
            &r,
            &PlanOptions::default(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap();
        let asked = p.items.iter().filter(|i| i.conflict.is_some()).count();
        assert_eq!(asked, 2, "two of the three sigma names meet the first one");
    }

    #[tokio::test]
    async fn a_folder_moved_onto_another_mount_in_the_same_place_is_planned_item_by_item() {
        let mem = MemoryProvider::default().with_mount("card");
        mem.add_file("Documents/trip/a.jpg", b"1", 1);
        mem.add_file("Documents/trip/b.jpg", b"2", 1);
        mem.add_dir("card");
        let r = StaticResolver::default().with("m", Arc::new(mem.clone()));
        let p = plan(OperationKind::Move, &["Documents/trip"], "card", &r)
            .await
            .unwrap();
        assert_eq!(dsts(&p), vec!["card/trip", "card/trip/a.jpg", "card/trip/b.jpg"]);
        mem.add_dir("Documents/elsewhere");
        let p = plan(
            OperationKind::Move,
            &["Documents/trip"],
            "Documents/elsewhere",
            &r,
        )
        .await
        .unwrap();
        assert_eq!(
            dsts(&p),
            vec!["Documents/elsewhere/trip"],
            "same mount: one rename"
        );
    }
}

#[cfg(test)]
mod entry_failure_tests {
    use super::*;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::StaticResolver;
    use crate::transfer::{ItemState, Transfer, TransferOptions};

    fn uri(loc: &str, path: &str) -> Uri {
        Uri::new(loc, VPath::parse(path.as_bytes()).unwrap())
    }

    fn two(src: MemoryProvider) -> (MemoryProvider, StaticResolver) {
        let dst = MemoryProvider::default();
        dst.add_dir("d");
        let r = StaticResolver::default()
            .with("s", Arc::new(src))
            .with("d", Arc::new(dst.clone()));
        (dst, r)
    }

    async fn run(
        kind: OperationKind,
        srcs: &[&str],
        dest: Uri,
        r: &StaticResolver,
        opts: &PlanOptions,
    ) -> Result<Plan> {
        let cancel = AtomicBool::new(false);
        let sources = srcs.iter().map(|p| uri("s", p)).collect();
        Planner::plan(kind, sources, dest, r, opts, &cancel, &|_| {}).await
    }

    async fn copy(srcs: &[&str], r: &StaticResolver, opts: &PlanOptions) -> Result<Plan> {
        run(OperationKind::Copy, srcs, uri("d", "d"), r, opts).await
    }

    pub(super) fn rows(p: &Plan) -> Vec<(String, Option<String>)> {
        p.items
            .iter()
            .map(|i| {
                let path = if p.kind == OperationKind::Delete {
                    &i.src
                } else {
                    &i.dst
                };
                let failure = i
                    .failure
                    .as_deref()
                    .map(|f| f.split(':').next().unwrap_or(f).to_owned());
                (path.path.display(), failure)
            })
            .collect()
    }

    pub(super) fn ok(path: &str) -> (String, Option<String>) {
        (path.to_owned(), None)
    }

    pub(super) fn failed(path: &str, kind: ErrorKind) -> (String, Option<String>) {
        (path.to_owned(), Some(kind.name().to_owned()))
    }

    fn tree() -> MemoryProvider {
        let src = MemoryProvider::default();
        src.add_file("s/a/x", b"1", 1);
        src.add_file("s/b/y", b"1", 1);
        src.add_file("s/c", b"1", 1);
        src
    }

    #[tokio::test]
    async fn one_folder_the_server_cannot_list_fails_alone_and_the_rest_is_planned() {
        let src = tree();
        src.fail_next(
            "list",
            "s/a",
            Error::new(ErrorKind::InvalidName, "FTP cannot carry this name"),
        );
        let (_, r) = two(src);
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("d/s"),
                failed("d/s/a", ErrorKind::InvalidName),
                ok("d/s/b"),
                ok("d/s/b/y"),
                ok("d/s/c")
            ]
        );
        assert_eq!(
            p.items[1].failure.as_deref(),
            Some("InvalidName: FTP cannot carry this name")
        );
    }

    #[tokio::test]
    async fn a_lost_connection_while_listing_still_fails_the_whole_plan() {
        let src = tree();
        src.fail_next("list", "s/a", Error::kind(ErrorKind::ConnectionLost));
        let (_, r) = two(src);
        let err = copy(&["s"], &r, &PlanOptions::default()).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
        assert_eq!(err.subject, Some(uri("s", "s/a")));
    }

    #[tokio::test]
    async fn a_failed_folder_asks_no_question_even_when_its_name_is_taken() {
        let src = tree();
        src.fail_next("list", "s/a", Error::kind(ErrorKind::PermissionDenied));
        let (dst, r) = two(src);
        dst.add_dir("d/s/a");
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        let a = &p.items[1];
        assert_eq!(a.dst, uri("d", "d/s/a"));
        assert!(a.failure.is_some() && a.conflict.is_none());
        assert_eq!(p.totals.conflicts, 1, "only d/s itself");
    }

    #[tokio::test]
    async fn every_kind_of_error_about_one_entry_fails_only_that_entry() {
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::PermissionDenied,
            ErrorKind::InvalidName,
            ErrorKind::NotADirectory,
            ErrorKind::NotAFile,
            ErrorKind::Unsupported,
            ErrorKind::Io,
        ] {
            let src = tree();
            src.fail_next("list", "s/b", Error::kind(kind));
            let (_, r) = two(src);
            let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
            assert_eq!(p.items.len(), 5, "{kind}");
            assert_eq!(rows(&p)[3], failed("d/s/b", kind));
        }
        for kind in [
            ErrorKind::TimedOut,
            ErrorKind::BridgeUnavailable,
            ErrorKind::Canceled,
            ErrorKind::Internal,
        ] {
            let src = tree();
            src.fail_next("list", "s/b", Error::kind(kind));
            let (_, r) = two(src);
            assert_eq!(
                copy(&["s"], &r, &PlanOptions::default()).await.unwrap_err().kind,
                kind
            );
        }
    }

    fn looping_server() -> MemoryProvider {
        let src = MemoryProvider::default().hiding_links();
        src.add_file("s/a/x", b"1", 1);
        src.add_symlink("s/a/up", "..");
        src.add_symlink("s/a/me", ".");
        src.add_file("s/b", b"22", 2);
        src
    }

    #[tokio::test]
    async fn a_server_folder_that_lists_like_a_folder_above_it_is_a_loop_and_is_skipped() {
        let (_, r) = two(looping_server());
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("d/s"),
                ok("d/s/a"),
                failed("d/s/a/me", ErrorKind::LinkLoop),
                failed("d/s/a/up", ErrorKind::LinkLoop),
                ok("d/s/a/x"),
                ok("d/s/b")
            ]
        );
        assert_eq!(p.items[3].kind, Kind::Dir);
    }

    #[tokio::test]
    async fn links_that_do_not_tell_where_they_lead_are_copied_as_what_they_show() {
        let src = MemoryProvider::default().with_untold_links();
        src.add_file("s/own", b"1", 1);
        src.add_file("shared/x", b"22", 1);
        src.add_symlink("s/linked", "../shared");
        src.add_symlink("s/linked too", "../shared");
        src.add_symlink("s/note", "own");
        let (_, r) = two(src);
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("d/s"),
                ok("d/s/linked"),
                ok("d/s/linked/x"),
                ok("d/s/linked too"),
                ok("d/s/linked too/x"),
                ok("d/s/note"),
                ok("d/s/own")
            ]
        );
        assert_eq!((p.items[1].kind, p.items[5].kind), (Kind::Dir, Kind::File));
        assert!(p.items[2].keep_source, "a move leaves what the link leads to");
    }

    #[tokio::test]
    async fn a_link_back_up_that_does_not_tell_where_it_leads_is_a_loop() {
        let src = MemoryProvider::default().with_untold_links();
        src.add_file("s/a/x", b"1", 1);
        src.add_symlink("s/a/up", "..");
        src.add_symlink("s/a/top", "../..");
        src.add_file("s/b", b"22", 2);
        src.add_file("other", b"3", 3);
        for chosen in ["s", "s/a"] {
            let (_, r) = two(src.clone());
            let p = copy(&[chosen], &r, &PlanOptions::default()).await.unwrap();
            let is_loop = Some(Error::kind(ErrorKind::LinkLoop).to_string());
            let loops = p.items.iter().filter(|i| i.failure == is_loop).count();
            assert_eq!(loops, 2, "{chosen}: {:?}", rows(&p));
            assert!(p.items.len() <= 6, "{chosen}: {:?}", rows(&p));
        }
    }

    #[tokio::test]
    async fn the_same_listing_in_a_sibling_is_no_loop() {
        let src = MemoryProvider::default().hiding_links();
        for dir in ["s/one", "s/two", "s/one/again"] {
            src.add_file(&format!("{dir}/x"), b"1", 1);
            src.add_file(&format!("{dir}/y"), b"1", 1);
        }
        let (_, r) = two(src);
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        assert!(p.items.iter().all(|i| i.failure.is_none()));
        assert_eq!(p.items.len(), 10);
    }

    #[tokio::test]
    async fn listings_alike_are_no_loop_where_the_server_shows_links() {
        let src = MemoryProvider::default();
        for dir in ["s/a", "s/a/a"] {
            src.add_file(&format!("{dir}/x"), b"1", 1);
        }
        src.add_file("s/x", b"1", 1);
        src.set_mtime("s/a", 5);
        src.set_mtime("s/a/a", 5);
        let (_, r) = two(src.clone());
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        assert!(p.items.iter().all(|i| i.failure.is_none()));
        assert_eq!(p.items.len(), 6);
        let hidden = MemoryProvider::default().hiding_links();
        for dir in ["s/a", "s/a/a"] {
            hidden.add_file(&format!("{dir}/x"), b"1", 1);
        }
        hidden.add_file("s/x", b"1", 1);
        hidden.set_mtime("s/a", 5);
        hidden.set_mtime("s/a/a", 5);
        let (_, r) = two(hidden);
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        assert_eq!(
            rows(&p),
            vec![ok("d/s"), failed("d/s/a", ErrorKind::LinkLoop), ok("d/s/x")]
        );
    }

    #[tokio::test]
    async fn deleting_a_server_folder_never_walks_through_a_loop() {
        let (_, r) = two(looping_server());
        let p = run(
            OperationKind::Delete,
            &["s/a"],
            uri("s", "s"),
            &r,
            &PlanOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            rows(&p),
            vec![
                failed("s/a/me", ErrorKind::LinkLoop),
                failed("s/a/up", ErrorKind::LinkLoop),
                ok("s/a/x"),
                ok("s/a")
            ]
        );
    }

    #[tokio::test]
    async fn deleting_skips_a_folder_it_cannot_list_but_not_the_chosen_one() {
        let src = tree();
        src.fail_next("list", "s/a", Error::kind(ErrorKind::PermissionDenied));
        let (_, r) = two(src.clone());
        let p = run(
            OperationKind::Delete,
            &["s"],
            uri("s", ""),
            &r,
            &PlanOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            rows(&p),
            vec![
                failed("s/a", ErrorKind::PermissionDenied),
                ok("s/b/y"),
                ok("s/b"),
                ok("s/c"),
                ok("s")
            ]
        );
        src.fail_next("list", "s", Error::kind(ErrorKind::PermissionDenied));
        let err = run(
            OperationKind::Delete,
            &["s"],
            uri("s", ""),
            &r,
            &PlanOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);
    }

    fn links() -> MemoryProvider {
        let src = MemoryProvider::default().rooted_at("/home/u");
        src.add_file("Documents/links/inside.txt", b"in", 1);
        src.add_symlink("Documents/links/local-link.txt", "inside.txt");
        src.add_symlink("Documents/links/os-release.txt", "/etc/os-release");
        src.add_symlink("Documents/links/photos", "../../Pictures");
        src.add_symlink("Documents/links/home", "/home/u/Pictures");
        src.add_file("Pictures/me.jpg", b"private", 1);
        src
    }

    #[tokio::test]
    async fn links_leading_outside_the_chosen_folder_are_not_followed_to_a_server() {
        let (_, r) = two(links());
        let p = copy(&["Documents/links"], &r, &PlanOptions::default())
            .await
            .unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("d/links"),
                failed("d/links/home", ErrorKind::LinkOutside),
                ok("d/links/inside.txt"),
                ok("d/links/local-link.txt"),
                failed("d/links/os-release.txt", ErrorKind::LinkOutside),
                failed("d/links/photos", ErrorKind::LinkOutside)
            ]
        );
        assert!(p
            .items
            .iter()
            .all(|i| !i.src.path.display().contains("Pictures") || i.failure.is_some()));
        assert_eq!(p.items[3].kind, Kind::File);
        assert_eq!(p.items[3].src, uri("s", "Documents/links/local-link.txt"));
    }

    #[tokio::test]
    async fn links_leading_outside_are_followed_when_the_caller_allows_it() {
        let (_, r) = two(links());
        let opts = PlanOptions {
            follow_links_outside: true,
            ..PlanOptions::default()
        };
        let p = copy(&["Documents/links"], &r, &opts).await.unwrap();
        let names: Vec<String> = rows(&p).into_iter().map(|(d, _)| d).collect();
        assert!(names.contains(&"d/links/photos/me.jpg".to_owned()), "{names:?}");
        assert!(names.contains(&"d/links/home/me.jpg".to_owned()), "{names:?}");
        let failed: Vec<_> = p.items.iter().filter(|i| i.failure.is_some()).collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].dst.path.display(), "d/links/os-release.txt");
    }

    #[tokio::test]
    async fn a_move_leaves_the_source_of_everything_reached_through_a_link() {
        let src = MemoryProvider::default();
        src.add_file("s/own.txt", b"1", 1);
        src.add_file("s/real/x", b"1", 1);
        src.add_file("s/real/sub/y", b"1", 1);
        src.add_symlink("s/l", "real");
        let (_, r) = two(src);
        let p = run(
            OperationKind::Move,
            &["s"],
            uri("d", "d"),
            &r,
            &PlanOptions::default(),
        )
        .await
        .unwrap();
        let kept: Vec<(String, bool)> = p
            .items
            .iter()
            .map(|i| (i.dst.path.display(), i.keep_source))
            .collect();
        let expected: Vec<(String, bool)> = [
            ("d/s", false),
            ("d/s/l", false),
            ("d/s/l/sub", true),
            ("d/s/l/sub/y", true),
            ("d/s/l/x", true),
            ("d/s/own.txt", false),
            ("d/s/real", false),
            ("d/s/real/sub", false),
            ("d/s/real/sub/y", false),
            ("d/s/real/x", false),
        ]
        .into_iter()
        .map(|(d, k)| (d.to_owned(), k))
        .collect();
        assert_eq!(kept, expected);
    }

    #[tokio::test]
    async fn a_chosen_link_is_followed_and_links_inside_its_target_stay_in_bounds() {
        let src = links();
        src.add_symlink("Pictures/back", "../Documents");
        src.add_symlink("Pictures/self", "me.jpg");
        let (_, r) = two(src);
        let p = copy(&["Documents/links/photos"], &r, &PlanOptions::default())
            .await
            .unwrap();
        assert_eq!(
            rows(&p),
            vec![
                ok("d/photos"),
                failed("d/photos/back", ErrorKind::LinkOutside),
                ok("d/photos/me.jpg"),
                ok("d/photos/self")
            ]
        );
    }

    #[tokio::test]
    async fn planned_failures_start_failed_and_are_not_retried() {
        let src = tree();
        src.fail_next("list", "s/a", Error::kind(ErrorKind::InvalidName));
        let (_, r) = two(src);
        let p = copy(&["s"], &r, &PlanOptions::default()).await.unwrap();
        let t = Transfer::from_plan(1, p, "", TransferOptions::default(), 0);
        let states: Vec<ItemState> = t.items.iter().map(|i| i.state).collect();
        assert_eq!(
            states,
            vec![
                ItemState::Pending,
                ItemState::Failed,
                ItemState::Pending,
                ItemState::Pending,
                ItemState::Pending
            ]
        );
        assert_eq!(t.items[1].error.as_deref(), Some("InvalidName"));
        assert_eq!(t.items_failed, 1);
        assert_eq!(t.items[1].extra().failure.as_deref(), Some("InvalidName"));
    }
}

#[cfg(test)]
mod loop_above_tests {
    use super::*;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::StaticResolver;

    fn uri(path: &str) -> Uri {
        Uri::new("s", VPath::parse(path.as_bytes()).unwrap())
    }

    fn server() -> (MemoryProvider, StaticResolver) {
        let src = MemoryProvider::default().hiding_links();
        src.add_file("s/a/x", b"1", 1);
        src.add_symlink("s/a/up", "..");
        src.add_file("s/b/keep", b"22", 2);
        let dst = MemoryProvider::default();
        dst.add_dir("d");
        let r = StaticResolver::default()
            .with("s", Arc::new(src.clone()))
            .with("d", Arc::new(dst));
        (src, r)
    }

    async fn run(kind: OperationKind, dest: Uri, r: &StaticResolver) -> Plan {
        let cancel = AtomicBool::new(false);
        Planner::plan(
            kind,
            vec![uri("s/a")],
            dest,
            r,
            &PlanOptions::default(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap()
    }

    fn times_listed(server: &MemoryProvider, dir: &str) -> usize {
        let listed = format!("list {dir}");
        server.calls().iter().filter(|c| **c == listed).count()
    }

    #[tokio::test]
    async fn picked_files_need_no_look_at_the_folders_above_them_and_picked_folders_need_one() {
        for kind in [OperationKind::Delete, OperationKind::Copy, OperationKind::Move] {
            let (src, r) = server();
            for n in 0..5 {
                src.add_file(&format!("s/file{n}"), b"1", 1);
                src.add_file(&format!("s/dir{n}/x"), b"1", 1);
            }
            for (what, looks) in [("file", 0), ("dir", 1)] {
                src.clear_calls();
                let picked = (0..5).map(|n| uri(&format!("s/{what}{n}"))).collect();
                let cancel = AtomicBool::new(false);
                let dest = Uri::new("d", VPath::parse(b"d").unwrap());
                Planner::plan(kind, picked, dest, &r, &PlanOptions::default(), &cancel, &|_| {})
                    .await
                    .unwrap();
                assert_eq!(
                    times_listed(&src, "s"),
                    looks,
                    "{kind:?} {what} {:?}",
                    src.calls()
                );
                assert_eq!(times_listed(&src, ""), looks);
            }
            assert!(src.lanes().iter().all(|l| *l == Lane::Interactive), "{kind:?}");
        }
    }

    fn reaches_sibling(p: &Plan) -> bool {
        p.items
            .iter()
            .any(|i| i.src.path.display().contains("up/b") && i.failure.is_none())
    }

    #[tokio::test]
    async fn a_loop_to_a_folder_above_the_chosen_one_is_caught_before_a_delete_walks_through_it() {
        let (_, r) = server();
        let p = run(OperationKind::Delete, uri("s"), &r).await;
        assert!(!reaches_sibling(&p));
        let up = p.items.iter().find(|i| i.src == uri("s/a/up")).unwrap();
        assert_eq!(up.failure.as_deref(), Some("LinkLoop"));
        assert_eq!(p.items.len(), 3);
    }

    #[tokio::test]
    async fn a_loop_to_a_folder_above_the_chosen_one_is_caught_before_a_move_walks_through_it() {
        let (_, r) = server();
        let p = run(
            OperationKind::Move,
            Uri::new("d", VPath::parse(b"d").unwrap()),
            &r,
        )
        .await;
        assert!(!reaches_sibling(&p));
        assert_eq!(
            p.items
                .iter()
                .filter(|i| i.failure.as_deref() == Some("LinkLoop"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn deleting_on_a_server_that_hides_links_still_stops_at_an_unreadable_folder() {
        let (src, r) = server();
        src.fail_next("list", "s/a/up", Error::kind(ErrorKind::NotFound));
        let cancel = AtomicBool::new(false);
        let err = Planner::plan(
            OperationKind::Delete,
            vec![uri("s/a")],
            uri("s"),
            &r,
            &PlanOptions::default(),
            &cancel,
            &|_| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }
}
