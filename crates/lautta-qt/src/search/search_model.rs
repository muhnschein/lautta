// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::json::{from_json, to_json};
use crate::runtime::queued_callback;
use crate::runtime::{core, handle};
use lautta_core::app::Core;
use lautta_core::app_search::{
    section_label, ScopeEvent, SearchGroup, SearchRequest, SearchScope, LOCATION_SCOPE_PREFIX,
};
use lautta_core::departures::Departure;
use lautta_core::fuzzy::Scratch;
use lautta_core::locations::LocationKind;
use lautta_core::mime::{self, category_of_name};
use lautta_core::num::At as _;
use lautta_core::num::Num;
use lautta_core::search::{MatchMode, NameMatcher, Relevance, SearchHit, SearchSummary};
use lautta_core::settings::Settings;
use lautta_core::Uri;
use qmetaobject::prelude::*;
use qmetaobject::{QPointer, QVariantList, USER_ROLE};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct Row {
    group: usize,
    group_key: String,
    place: String,
    uri: String,
    folder_uri: String,
    name: String,
    lossy: bool,
    is_dir: bool,
    size: i64,
    modified: i64,
    category: &'static str,
    rank: Rank,
    ranges: String,
    mime_type: String,
    thumbnail_source: String,
    text_thumb: bool,
    text_mono: bool,
    type_icon: &'static str,
}

#[derive(Serialize)]
struct ScopeChoice {
    value: String,
    label: String,
    kind: &'static str,
    icon: &'static str,
}

#[derive(Serialize, Clone)]
struct GroupState {
    key: String,
    name: String,
    kind: &'static str,
    state: &'static str,
    folders: u64,
    hits: u64,
    errors: u64,
    limited: bool,
    rows: usize,
    #[serde(rename = "errorKind")]
    error_kind: String,
}

type Rank = (Relevance, Reverse<i64>, String);

const EXACT_RUNS: usize = 256;
const DEPARTURES_EVERY: Duration = Duration::from_millis(100);

struct Finished {
    scope: SearchScope,
    root: Option<Uri>,
    request: SearchRequest,
    groups: Vec<SearchGroup>,
    states: Vec<GroupState>,
    hits: Vec<(usize, usize, SearchHit)>,
}

enum Event {
    Rows(usize, Vec<Row>, Vec<(usize, usize, SearchHit)>),
    Progress(usize, u64),
    GroupDone(usize, Result<SearchSummary, (String, String)>),
    Gone(usize, Vec<String>),
    Finished,
}

const ROLES: [&str; 18] = [
    "uri",
    "name",
    "nameIsLossy",
    "folderUri",
    "isDir",
    "size",
    "modified",
    "category",
    "matchRanges",
    "group",
    "place",
    "mimeType",
    "thumbnailSource",
    "textThumb",
    "textMono",
    "typeIcon",
    "groupIndex",
    "selected",
];

#[derive(QObject, Default)]
pub struct SearchModel {
    base: qt_base_class!(trait QAbstractListModel),

    rootUri: qt_property!(QString; NOTIFY rootUriChanged WRITE set_root_uri),
    rootUriChanged: qt_signal!(),
    rootName: qt_property!(QString; NOTIFY rootUriChanged),
    scope: qt_property!(QString; NOTIFY scopeChanged WRITE set_scope),
    scopeChanged: qt_signal!(),
    query: qt_property!(QString; NOTIFY filtersChanged),
    types: qt_property!(QString; NOTIFY filtersChanged),
    sizePreset: qt_property!(QString; NOTIFY filtersChanged),
    datePreset: qt_property!(QString; NOTIFY filtersChanged),
    includeHidden: qt_property!(bool; NOTIFY filtersChanged),
    filtersChanged: qt_signal!(),

    running: qt_property!(bool; NOTIFY runningChanged),
    runningChanged: qt_signal!(),
    hitCount: qt_property!(i32; NOTIFY progressChanged),
    folderCount: qt_property!(i32; NOTIFY progressChanged),
    errorCount: qt_property!(i32; NOTIFY progressChanged),
    errorKind: qt_property!(QString; NOTIFY progressChanged),
    errorMessage: qt_property!(QString; NOTIFY progressChanged),
    groupsJson: qt_property!(QString; NOTIFY progressChanged),
    progressChanged: qt_signal!(),
    depthLimit: qt_property!(i32; NOTIFY progressChanged),
    recentSearchesJson: qt_property!(QString; NOTIFY recentChanged),
    recentChanged: qt_signal!(),

    start: qt_method!(fn(&mut self) -> bool),
    forgetFailed: qt_method!(fn(&mut self)),
    cancel: qt_method!(fn(&mut self)),
    clear: qt_method!(fn(&mut self)),
    refreshRecent: qt_method!(fn(&mut self)),
    clearRecent: qt_method!(fn(&mut self)),
    rememberSearch: qt_method!(fn(&mut self)),
    canSearch: qt_method!(fn(&self) -> bool),
    hasOtherPlaces: qt_method!(fn(&self) -> bool),
    scopeLocationsJson: qt_method!(fn(&self) -> QString),

    selectedCount: qt_property!(i32; NOTIFY selectionChanged),
    selectedFolders: qt_property!(i32; NOTIFY selectionChanged),
    selectionChanged: qt_signal!(),
    toggle: qt_method!(fn(&mut self, uri: QString)),
    selectAll: qt_method!(fn(&mut self)),
    clearSelection: qt_method!(fn(&mut self)),
    selectedUris: qt_method!(fn(&self) -> QVariantList),
    kindOf: qt_method!(fn(&self, uri: QString) -> QString),
    uriAt: qt_method!(fn(&self, index: i32) -> QString),
    shareType: qt_method!(fn(&self, uris_json: QString) -> QString),
    forget: qt_method!(fn(&mut self, uris_json: QString)),
    replaceUri: qt_method!(fn(&mut self, old_uri: QString, new_uri: QString)),

    rows: Vec<Row>,
    rest: std::vec::IntoIter<Row>,
    selected: HashSet<String>,
    edited: bool,
    group_sizes: Vec<usize>,
    groups: Vec<GroupState>,
    generation: u64,
    cancel_flag: Option<Arc<AtomicBool>>,
    running_search: Option<(SearchScope, Option<Uri>, SearchRequest, Vec<SearchGroup>)>,
    collected: Vec<(usize, usize, SearchHit)>,
    finished: Option<Finished>,
    following: Option<tokio::task::AbortHandle>,
}

impl Drop for SearchModel {
    fn drop(&mut self) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(following) = &self.following {
            following.abort();
        }
    }
}

impl QAbstractListModel for SearchModel {
    fn row_count(&self) -> i32 {
        self.rows.len().saturating_add(self.rest.len()).to_i32()
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let Some(r) = usize::try_from(index.row())
            .ok()
            .and_then(|i| shown(&self.rows, &self.rest, i))
        else {
            return QVariant::default();
        };
        let text = |s: &str| QVariant::from(QString::from(s));
        match role.saturating_sub(USER_ROLE) {
            0 => text(&r.uri),
            1 => text(&r.name),
            2 => QVariant::from(r.lossy),
            3 => text(&r.folder_uri),
            4 => QVariant::from(r.is_dir),
            5 => QVariant::from(r.size),
            6 => QVariant::from(r.modified),
            7 => text(r.category),
            8 => text(&r.ranges),
            9 => text(&r.group_key),
            10 => text(&r.place),
            11 => text(&r.mime_type),
            12 => text(&r.thumbnail_source),
            13 => QVariant::from(r.text_thumb),
            14 => QVariant::from(r.text_mono),
            15 => text(r.type_icon),
            16 => QVariant::from(r.group.to_i32()),
            17 => QVariant::from(self.selected.contains(&r.uri)),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        ROLES
            .iter()
            .enumerate()
            .map(|(i, n)| (USER_ROLE.saturating_add(i.to_i32()), QByteArray::from(*n)))
            .collect()
    }
}

struct RowMaker {
    groups: Vec<SearchGroup>,
    names: Option<NameMatcher>,
    scratch: Scratch,
    settings: Settings,
}

impl RowMaker {
    fn new(groups: Vec<SearchGroup>, request: &SearchRequest, settings: Settings) -> Self {
        Self {
            groups,
            names: NameMatcher::new(request.text.trim(), request.mode).ok(),
            scratch: Scratch::default(),
            settings,
        }
    }

    fn row(&mut self, core: &Core, group: usize, root: usize, hit: &SearchHit) -> Option<Row> {
        let spec = self.groups.get(group)?;
        let root = spec.roots.get(root)?;
        let e = &hit.entry;
        let name = e.display_name();
        let (relevance, ranges) = self
            .names
            .as_ref()
            .and_then(|names| names.locate(&name, &mut self.scratch))
            .unwrap_or_default();
        let look = core.entry_look(&hit.uri, e, &self.settings);
        Some(Row {
            group,
            group_key: spec.key.clone(),
            place: section_label(&root.uri, &root.name, &hit.folder_uri),
            uri: hit.uri.to_string(),
            folder_uri: hit.folder_uri.to_string(),
            lossy: e.name_is_lossy(),
            is_dir: e.is_dir(),
            size: e.size.map_or(-1, |s| i64::try_from(s).unwrap_or(i64::MAX)),
            modified: e.modified_ms().unwrap_or(-1),
            category: if e.is_dir() {
                "folder"
            } else {
                category_of_name(&e.name).icon_name()
            },
            rank: (
                relevance,
                Reverse(e.modified_ms().unwrap_or(i64::MIN)),
                name.to_lowercase(),
            ),
            ranges: to_json(&ranges),
            mime_type: look.mime_type,
            thumbnail_source: look.thumbnail_source,
            text_thumb: look.text_thumb,
            text_mono: look.text_mono,
            type_icon: look.type_icon,
            name,
        })
    }
}

#[allow(clippy::unused_self)]
impl SearchModel {
    fn set_root_uri(&mut self, uri: QString) {
        self.rootUri = uri;
        self.rootName = QString::from(self.root_name().as_str());
        self.rootUriChanged();
        self.refreshRecent();
    }

    fn set_scope(&mut self, scope: QString) {
        if scope == self.scope {
            return;
        }
        self.scope = scope;
        self.scopeChanged();
        self.refreshRecent();
    }

    fn scope(&self) -> SearchScope {
        SearchScope::parse(&self.scope.to_string()).unwrap_or(SearchScope::Folder)
    }

    fn root(&self) -> Option<Uri> {
        Uri::parse(&self.rootUri.to_string()).ok()
    }

    fn root_name(&self) -> String {
        let Some(root) = self.root() else {
            return String::new();
        };
        match root.name() {
            Some(n) => String::from_utf8_lossy(n).into_owned(),
            None => core()
                .and_then(|c| c.location(&root.location))
                .map(|l| l.name)
                .unwrap_or_default(),
        }
    }

    fn recents_key(&self) -> String {
        self.scope().recents_key(self.root().as_ref())
    }

    fn request(&self) -> SearchRequest {
        let none = |s: &QString| {
            let s = s.to_string();
            if s.is_empty() {
                "any".to_owned()
            } else {
                s
            }
        };
        let text = self.query.to_string();
        let fuzzy = core().is_none_or(|c| c.settings().search_fuzzy);
        SearchRequest {
            mode: MatchMode::for_text(&text, fuzzy),
            text,
            types: from_json::<Vec<String>>(&self.types.to_string())
                .unwrap_or_default()
                .into_iter()
                .collect(),
            size_preset: none(&self.sizePreset),
            date_preset: none(&self.datePreset),
            include_hidden: self.includeHidden,
        }
    }

    fn canSearch(&self) -> bool {
        self.request().is_restricted()
    }

    fn hasOtherPlaces(&self) -> bool {
        core().is_some_and(|c| {
            c.locations
                .locations()
                .iter()
                .any(|l| matches!(l.kind, LocationKind::Server { .. } | LocationKind::Volume))
        })
    }

    fn scopeLocationsJson(&self) -> QString {
        let list: Vec<ScopeChoice> = core()
            .map(|c| c.scope_locations())
            .unwrap_or_default()
            .into_iter()
            .map(|l| ScopeChoice {
                value: format!("{LOCATION_SCOPE_PREFIX}{}", l.id),
                label: l.name,
                kind: l.kind.name(),
                icon: l.icon,
            })
            .collect();
        QString::from(to_json(&list).as_str())
    }

    fn refreshRecent(&mut self) {
        let key = self.recents_key();
        let list = match core() {
            Some(core) if !key.is_empty() => core.recent_searches.list(&key).unwrap_or_default(),
            _ => Vec::new(),
        };
        self.recentSearchesJson = QString::from(to_json(&list).as_str());
        self.recentChanged();
    }

    fn rememberSearch(&mut self) {
        let key = self.recents_key();
        let text = self.query.to_string();
        if let (Some(core), false) = (core(), key.is_empty()) {
            core.recent_searches.remember(&key, &text).ok();
        }
        self.refreshRecent();
    }

    fn clearRecent(&mut self) {
        let key = self.recents_key();
        if let (Some(core), false) = (core(), key.is_empty()) {
            core.recent_searches.clear(&key).ok();
        }
        self.refreshRecent();
    }

    fn publish_groups(&mut self) {
        self.groupsJson = QString::from(to_json(&self.groups).as_str());
        self.progressChanged();
    }

    fn clear(&mut self) {
        self.cancel();
        self.begin_reset_model();
        self.rows.clear();
        self.end_reset_model();
        self.selected.clear();
        self.publish_selection();
        self.group_sizes.clear();
        self.groups.clear();
        self.hitCount = 0;
        self.folderCount = 0;
        self.errorCount = 0;
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.publish_groups();
    }

    fn cancel(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.generation = self.generation.saturating_add(1);
        let mut changed = false;
        for g in &mut self.groups {
            if g.state == "searching" {
                g.state = "stopped";
                changed = true;
            }
        }
        if changed {
            self.publish_groups();
        }
        if self.running {
            self.running = false;
            self.runningChanged();
        }
    }

    fn follow_departures(&mut self, core: &Core) {
        if self.following.is_some() {
            return;
        }
        let me = QPointer::from(&*self);
        let post = queued_callback(move |left: Vec<Departure>| {
            if let Some(model) = me.as_pinned() {
                model.borrow_mut().drop_departed(&left);
            }
        });
        let mut departures = core.departures.follow();
        let following = handle().spawn(async move {
            while let Some(first) = departures.recv().await {
                tokio::time::sleep(DEPARTURES_EVERY).await;
                let mut left = vec![first];
                while let Ok(more) = departures.try_recv() {
                    left.push(more);
                }
                post(left);
            }
        });
        self.following = Some(following.abort_handle());
    }

    fn drop_departed(&mut self, left: &[Departure]) {
        for departure in left {
            if let Some(to) = departure.renamed_to() {
                let (from, to) = (departure.from.to_string(), to.to_string());
                self.replaceUri(from.as_str().into(), to.as_str().into());
                self.finished = None;
            }
        }
        let gone: HashSet<String> = left.iter().map(|d| d.from.to_string()).collect();
        let departed = |uri: &str| {
            gone.contains(uri)
                || uri
                    .rmatch_indices('/')
                    .any(|(end, _)| gone.contains(uri.get(..end).unwrap_or_default()))
        };
        self.edited |= self.running;
        if let Some(finished) = &mut self.finished {
            finished
                .hits
                .retain(|(_, _, hit)| !departed(&hit.uri.to_string()));
        }
        self.remove_matching(|_, uri| departed(uri));
    }

    fn forgetFailed(&mut self) {
        self.finished = self.finished.take().filter(|f| !f.has_failures());
    }

    fn start(&mut self) -> bool {
        let Some(core) = core() else {
            return false;
        };
        let scope = self.scope();
        let root = self.root();
        let request = self.request();
        if !request.is_restricted() || (scope == SearchScope::Folder && root.is_none()) {
            return false;
        }
        self.follow_departures(&core);
        let settings = core.settings();
        if let Some(prior) = self.finished.take() {
            let narrows = prior.narrowed_by(&scope, root.as_ref(), &request);
            if narrows {
                self.show_narrowed(&core, &prior, &request);
            }
            self.finished = Some(prior);
            if narrows {
                return true;
            }
        }
        let groups = core.search_groups(&scope, root.as_ref());
        if groups.is_empty() {
            return false;
        }
        self.clear();
        self.collected.clear();
        self.edited = false;
        self.running_search = Some((scope.clone(), root.clone(), request.clone(), groups.clone()));
        self.depthLimit = match (&scope, &root) {
            (SearchScope::Folder, Some(r)) => core.search_depth(r).map_or(-1, Num::to_i32),
            _ => -1,
        };
        self.group_sizes = vec![0; groups.len()];
        self.groups = groups
            .iter()
            .map(|g| GroupState {
                key: g.key.clone(),
                name: g.name.clone(),
                kind: g.kind.name(),
                state: "searching",
                folders: 0,
                hits: 0,
                errors: 0,
                limited: false,
                rows: 0,
                error_kind: String::new(),
            })
            .collect();
        self.running = true;
        self.runningChanged();
        self.publish_groups();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&cancel));
        let generation = self.generation;
        let me = QPointer::from(&*self);
        let post = queued_callback(move |event: Event| {
            if let Some(model) = me.as_pinned() {
                model.borrow_mut().apply(generation, event);
            }
        });
        let mut maker = RowMaker::new(groups.clone(), &request, settings);
        handle().spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let search_core = Arc::clone(&core);
            let search = tokio::spawn(async move {
                search_core.search_scope(&groups, &request, cancel, tx).await;
            });
            while let Some(event) = rx.recv().await {
                match event {
                    ScopeEvent::Hits { group, root, hits } => {
                        let mut rows: Vec<Row> = hits
                            .iter()
                            .filter_map(|h| maker.row(&core, group, root, h))
                            .collect();
                        rows.sort_by_key(|a| a.name.to_lowercase());
                        let raw = hits.into_iter().map(|h| (group, root, h)).collect();
                        post(Event::Rows(group, rows, raw));
                    }
                    ScopeEvent::Progress { group, folders } => post(Event::Progress(group, folders)),
                    ScopeEvent::Gone { group, uris } => {
                        post(Event::Gone(group, uris.iter().map(ToString::to_string).collect()));
                    }
                    ScopeEvent::Done { group, result } => post(Event::GroupDone(
                        group,
                        result.map_err(|e| (e.kind.name().to_owned(), e.message)),
                    )),
                }
            }
            search.await.ok();
            post(Event::Finished);
        });
        true
    }

    fn apply(&mut self, generation: u64, event: Event) {
        if generation != self.generation {
            return;
        }
        match event {
            Event::Gone(group, uris) => self.remove_rows(group, &uris),
            Event::Rows(group, rows, raw) => {
                self.collected.extend(raw);
                self.add_rows(group, rows);
            }
            Event::Progress(group, folders) => {
                if let Some(g) = self.groups.get_mut(group) {
                    g.folders = g.folders.max(folders);
                }
                self.folderCount = self.groups.iter().map(|g| g.folders).sum::<u64>().to_i32();
                self.publish_groups();
            }
            Event::GroupDone(group, result) => {
                if let Some(g) = self.groups.get_mut(group) {
                    match result {
                        Ok(summary) => {
                            g.state = "done";
                            g.folders = summary.folders;
                            g.hits = summary.hits;
                            g.errors = summary.errors;
                            g.limited = summary.limited;
                        }
                        Err((kind, message)) => {
                            g.state = "failed";
                            g.error_kind.clone_from(&kind);
                            if self.groups.len() == 1 {
                                self.errorKind = QString::from(kind.as_str());
                                self.errorMessage = QString::from(message.as_str());
                            }
                        }
                    }
                }
                self.folderCount = self.groups.iter().map(|g| g.folders).sum::<u64>().to_i32();
                self.errorCount = self.groups.iter().map(|g| g.errors).sum::<u64>().to_i32();
                self.publish_groups();
            }
            Event::Finished => {
                if let Some((scope, root, request, groups)) =
                    self.running_search.take().filter(|_| !self.edited)
                {
                    self.finished = Some(Finished {
                        scope,
                        root,
                        request,
                        groups,
                        states: self.groups.clone(),
                        hits: std::mem::take(&mut self.collected),
                    });
                }
                self.running = false;
                self.cancel_flag = None;
                self.runningChanged();
            }
        }
    }

    fn show_narrowed(&mut self, core: &Core, prior: &Finished, request: &SearchRequest) {
        let Ok(kept) = request.narrow(prior.hits.iter().collect::<Vec<_>>(), |(_, _, h)| h) else {
            return;
        };
        self.clear();
        let mut maker = RowMaker::new(prior.groups.clone(), request, core.settings());
        self.group_sizes = vec![0; prior.groups.len()];
        self.groups = prior
            .states
            .iter()
            .map(|g| GroupState {
                hits: 0,
                rows: 0,
                ..g.clone()
            })
            .collect();
        let mut by_group: Vec<Vec<Row>> = (0..prior.groups.len()).map(|_| Vec::new()).collect();
        for (group, root, hit) in kept {
            if let (Some(row), Some(rows)) = (maker.row(core, *group, *root, hit), by_group.get_mut(*group)) {
                rows.push(row);
            }
        }
        for (group, mut rows) in by_group.into_iter().enumerate() {
            rows.sort_by_key(|a| a.name.to_lowercase());
            if let Some(g) = self.groups.get_mut(group) {
                g.hits = rows.len() as u64;
            }
            self.add_rows(group, rows);
        }
        if let [only] = self.groups.as_slice() {
            if only.state == "failed" {
                self.errorKind = QString::from(only.error_kind.as_str());
            }
        }
        self.folderCount = self.groups.iter().map(|g| g.folders).sum::<u64>().to_i32();
        self.errorCount = self.groups.iter().map(|g| g.errors).sum::<u64>().to_i32();
        self.publish_groups();
    }

    fn remove_rows(&mut self, group: usize, uris: &[String]) {
        let gone: HashSet<&str> = uris.iter().map(String::as_str).collect();
        self.remove_matching(|g, uri| g == group && gone.contains(uri));
    }

    fn remove_matching(&mut self, gone: impl Fn(usize, &str) -> bool) {
        self.collected
            .retain(|(g, _, hit)| !gone(*g, &hit.uri.to_string()));
        let before = self.rows.len();
        let mut i = before;
        while i > 0 {
            i = i.saturating_sub(1);
            if self.rows.get(i).is_some_and(|row| gone(row.group, &row.uri)) {
                self.begin_remove_rows(i.to_i32(), i.to_i32());
                let row = self.rows.remove(i);
                self.end_remove_rows();
                self.selected.remove(&row.uri);
                if let Some(n) = self.group_sizes.get_mut(row.group) {
                    *n = n.saturating_sub(1);
                }
                if let Some(g) = self.groups.get_mut(row.group) {
                    g.rows = g.rows.saturating_sub(1);
                    g.hits = g.hits.saturating_sub(1);
                }
            }
        }
        if self.rows.len() == before {
            return;
        }
        self.hitCount = self.rows.len().to_i32();
        self.publish_groups();
        self.publish_selection();
    }

    fn add_rows(&mut self, group: usize, rows: Vec<Row>) {
        if rows.is_empty() || group >= self.group_sizes.len() {
            return;
        }
        let n = rows.len();
        merge_ranked(self, rows, EXACT_RUNS);
        if let Some(size) = self.group_sizes.get_mut(group) {
            *size = size.saturating_add(n);
        }
        if let Some(g) = self.groups.get_mut(group) {
            g.rows = self.group_sizes.at(group);
        }
        self.hitCount = self.rows.len().to_i32();
        self.publish_groups();
    }
}

#[allow(clippy::needless_pass_by_value)]
impl SearchModel {
    fn index_of(&self, uri: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.uri == uri)
    }

    fn row_changed(&mut self, i: usize) {
        let at = self.row_index(i.to_i32());
        self.data_changed(at, at);
    }

    fn publish_selection(&mut self) {
        let count = self.selected.len().to_i32();
        let folders = self
            .rows
            .iter()
            .filter(|r| r.is_dir && self.selected.contains(&r.uri))
            .count()
            .to_i32();
        if count != self.selectedCount || folders != self.selectedFolders {
            self.selectedCount = count;
            self.selectedFolders = folders;
            self.selectionChanged();
        }
    }

    fn toggle(&mut self, uri: QString) {
        let uri = uri.to_string();
        let Some(i) = self.index_of(&uri) else {
            return;
        };
        if !self.selected.remove(&uri) {
            self.selected.insert(uri);
        }
        self.row_changed(i);
        self.publish_selection();
    }

    fn selectAll(&mut self) {
        if self.rows.is_empty() {
            return;
        }
        self.selected = self.rows.iter().map(|r| r.uri.clone()).collect();
        let (first, last) = (
            self.row_index(0),
            self.row_index(self.rows.len().to_i32().saturating_sub(1)),
        );
        self.data_changed(first, last);
        self.publish_selection();
    }

    fn clearSelection(&mut self) {
        let shown: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| self.selected.contains(&row.uri))
            .map(|(i, _)| i)
            .collect();
        self.selected.clear();
        for i in shown {
            self.row_changed(i);
        }
        self.publish_selection();
    }

    fn selectedUris(&self) -> QVariantList {
        let mut out = QVariantList::default();
        for r in self.rows.iter().filter(|r| self.selected.contains(&r.uri)) {
            out.push(QVariant::from(QString::from(r.uri.as_str())));
        }
        out
    }

    fn kindOf(&self, uri: QString) -> QString {
        let kind = match self
            .index_of(&uri.to_string())
            .and_then(|i| self.rows.get(i))
            .map(|row| row.is_dir)
        {
            Some(true) => "folder",
            Some(false) => "file",
            None => "",
        };
        QString::from(kind)
    }

    fn uriAt(&self, index: i32) -> QString {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.rows.get(i))
            .map_or_else(QString::default, |r| QString::from(r.uri.as_str()))
    }

    fn shareType(&self, uris_json: QString) -> QString {
        let uris: Vec<String> = from_json(&uris_json.to_string()).unwrap_or_default();
        let types = uris.iter().map(|u| {
            let r = self.index_of(u).and_then(|i| self.rows.get(i))?;
            match (r.is_dir, r.mime_type.as_str()) {
                (true, _) => Some("inode/directory"),
                (false, "") => None,
                (false, mime) => Some(mime),
            }
        });
        QString::from(mime::share_type(types).as_str())
    }

    fn forget(&mut self, uris_json: QString) {
        let uris: Vec<String> = from_json(&uris_json.to_string()).unwrap_or_default();
        if uris.is_empty() {
            return;
        }
        self.finished = None;
        self.edited = true;
        for group in 0..self.group_sizes.len() {
            self.remove_rows(group, &uris);
        }
    }

    fn replaceUri(&mut self, old_uri: QString, new_uri: QString) {
        let (old, new) = (old_uri.to_string(), new_uri.to_string());
        let (Some(i), Some(core), Ok(uri)) = (self.index_of(&old), core(), Uri::parse(&new)) else {
            return;
        };
        self.finished = None;
        self.edited = true;
        let settings = core.settings();
        let Some(row) = self.rows.get_mut(i) else {
            return;
        };
        let name = uri.name().unwrap_or_default();
        let look = core.item_look(&uri, row.is_dir, &settings);
        row.name = String::from_utf8_lossy(name).into_owned();
        row.lossy = std::str::from_utf8(name).is_err();
        if !row.is_dir {
            row.category = category_of_name(name).icon_name();
        }
        row.ranges = to_json(&Vec::<(u32, u32)>::new());
        row.mime_type = look.mime_type;
        row.thumbnail_source = look.thumbnail_source;
        row.text_thumb = look.text_thumb;
        row.text_mono = look.text_mono;
        row.type_icon = look.type_icon;
        row.uri.clone_from(&new);
        if self.selected.remove(&old) {
            self.selected.insert(new);
        }
        self.row_changed(i);
    }
}

impl Ranked for SearchModel {
    fn parts(&mut self) -> (&mut Vec<Row>, &mut std::vec::IntoIter<Row>) {
        (&mut self.rows, &mut self.rest)
    }

    fn inserting(&mut self, at: usize, count: usize) {
        self.begin_insert_rows(at.to_i32(), at.saturating_add(count).to_i32().saturating_sub(1));
    }

    fn inserted(&mut self) {
        self.end_insert_rows();
    }

    fn removing(&mut self, at: usize, count: usize) {
        self.begin_remove_rows(at.to_i32(), at.saturating_add(count).to_i32().saturating_sub(1));
    }

    fn removed(&mut self) {
        self.end_remove_rows();
    }
}

trait Ranked {
    fn parts(&mut self) -> (&mut Vec<Row>, &mut std::vec::IntoIter<Row>);
    fn inserting(&mut self, at: usize, count: usize);
    fn inserted(&mut self);
    fn removing(&mut self, at: usize, count: usize);
    fn removed(&mut self);
}

fn shown<'a>(rows: &'a [Row], rest: &'a std::vec::IntoIter<Row>, at: usize) -> Option<&'a Row> {
    match at.checked_sub(rows.len()) {
        None => rows.get(at),
        Some(behind) => rest.as_slice().get(behind),
    }
}

fn merge_ranked(list: &mut impl Ranked, mut new: Vec<Row>, exact: usize) {
    new.sort_by(|a, b| a.rank.cmp(&b.rank));
    let (rows, rest) = list.parts();
    let (runs, late) = runs(rows, new, exact);
    *rest = std::mem::take(rows).into_iter();
    let mut taken = 0;
    for (before, run) in runs {
        let (rows, rest) = list.parts();
        rows.extend(rest.by_ref().take(before.saturating_sub(taken)));
        taken = before;
        let at = rows.len();
        list.inserting(at, run.len());
        list.parts().0.extend(run);
        list.inserted();
    }
    if let Some(first) = late.first() {
        let (rows, rest) = list.parts();
        let kept = rest.as_slice().partition_point(|r| r.rank <= first.rank);
        rows.extend(rest.by_ref().take(kept));
        let (at, replaced) = (rows.len(), rest.len());
        let mut tail = late;
        if replaced > 0 {
            list.removing(at, replaced);
            let old: Vec<Row> = list.parts().1.by_ref().collect();
            list.removed();
            tail = merged(old, tail);
        }
        list.inserting(at, tail.len());
        list.parts().0.extend(tail);
        list.inserted();
    }
    let (rows, rest) = list.parts();
    rows.extend(rest.by_ref());
}

fn runs(old: &[Row], new: Vec<Row>, exact: usize) -> (Vec<(usize, Vec<Row>)>, Vec<Row>) {
    let mut out: Vec<(usize, Vec<Row>)> = Vec::new();
    let mut late = Vec::new();
    let mut from = 0_usize;
    let mut new = new.into_iter();
    for row in new.by_ref() {
        from = from.saturating_add(
            old.get(from..)
                .unwrap_or_default()
                .partition_point(|r| r.rank <= row.rank),
        );
        let full = out.len() == exact;
        match out.last_mut() {
            Some((before, run)) if *before == from => run.push(row),
            _ if full => {
                late.push(row);
                break;
            }
            _ => out.push((from, vec![row])),
        }
    }
    late.extend(new);
    (out, late)
}

fn merged(old: Vec<Row>, new: Vec<Row>) -> Vec<Row> {
    let mut out = Vec::with_capacity(old.len().saturating_add(new.len()));
    let mut new = new.into_iter().peekable();
    for row in old {
        while let Some(first) = new.next_if(|n| n.rank < row.rank) {
            out.push(first);
        }
        out.push(row);
    }
    out.extend(new);
    out
}

impl Finished {
    fn has_failures(&self) -> bool {
        self.states.iter().any(|g| g.state == "failed" || g.errors > 0)
    }

    fn narrowed_by(&self, scope: &SearchScope, root: Option<&Uri>, request: &SearchRequest) -> bool {
        self.scope == *scope
            && self.root.as_ref() == root
            && !self.states.iter().any(|g| g.limited)
            && request.narrows(&self.request)
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::{
        category_of_name, merge_ranked, merged, runs, shown, Event, Finished, GroupState, Ranked, Row,
        RowMaker, SearchModel, ROLES,
    };
    use lautta_core::app_search::{GroupKind, SearchGroup, SearchRoot};
    use lautta_core::app_search::{SearchRequest, SearchScope};
    use lautta_core::departures::Departure;
    use lautta_core::entry::{Entry, Kind};
    use lautta_core::fuzzy::Scratch;
    use lautta_core::locations::{Location, LocationKind};
    use lautta_core::num::Num;
    use lautta_core::provider::memory::MemoryProvider;
    use lautta_core::search::SearchHit;
    use lautta_core::search::{MatchMode, NameMatcher};
    use lautta_core::Uri;
    use qmetaobject::prelude::*;
    use qmetaobject::QAbstractListModel;
    use qmetaobject::USER_ROLE;
    use std::cmp::Reverse;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn finished(limited: bool) -> Finished {
        Finished {
            scope: SearchScope::Device,
            root: None,
            request: SearchRequest {
                text: "note".into(),
                ..Default::default()
            },
            groups: Vec::new(),
            states: vec![GroupState {
                key: "@device".into(),
                name: String::new(),
                kind: "device",
                state: "done",
                folders: 0,
                hits: 2000,
                errors: 0,
                limited,
                rows: 2000,
                error_kind: String::new(),
            }],
            hits: Vec::new(),
        }
    }

    #[test]
    fn a_cut_result_is_searched_again_instead_of_narrowed() {
        own_process!();
        let longer = SearchRequest {
            text: "notes".into(),
            ..Default::default()
        };
        assert!(longer.narrows(&finished(false).request));
        assert!(finished(false).narrowed_by(&SearchScope::Device, None, &longer));
        assert!(!finished(true).narrowed_by(&SearchScope::Device, None, &longer));
        assert!(!finished(false).narrowed_by(&SearchScope::Everywhere, None, &longer));
    }

    fn row(name: &str, modified: i64, uri: &str) -> Row {
        let relevance = NameMatcher::new("report", MatchMode::Fuzzy)
            .unwrap()
            .relevance(name.as_bytes(), &mut Scratch::default())
            .unwrap();
        Row {
            name: name.to_owned(),
            uri: uri.to_owned(),
            rank: (relevance, Reverse(modified), name.to_lowercase()),
            ..Row::default()
        }
    }

    fn uris(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.uri.as_str()).collect()
    }

    #[test]
    fn ranked_rows_order_by_match_then_length_then_newest_then_name() {
        own_process!();
        let mut rows = vec![
            row("myreport.txt", 9, "weak"),
            row("Report B.txt", 5, "b"),
            row("report a.txt", 5, "a"),
            row("report c.txt", 7, "newer"),
            row("report.txt", 1, "short"),
            row("a report.txt", 9, "word"),
        ];
        rows.sort_by(|a, b| a.rank.cmp(&b.rank));
        assert_eq!(uris(&rows), ["short", "newer", "a", "b", "word", "weak"]);
    }

    fn placed(old: &[Row], new: Vec<Row>) -> Vec<(usize, Vec<String>)> {
        let (exact, late) = runs(old, new, usize::MAX);
        assert!(late.is_empty());
        exact
            .into_iter()
            .map(|(before, run)| (before, run.into_iter().map(|r| r.uri).collect()))
            .collect()
    }

    fn texts(runs: &[(usize, &[&str])]) -> Vec<(usize, Vec<String>)> {
        runs.iter()
            .map(|(before, run)| (*before, run.iter().map(|uri| (*uri).to_owned()).collect()))
            .collect()
    }

    #[test]
    fn a_batch_goes_in_as_one_run_per_gap_behind_rows_that_rank_the_same() {
        own_process!();
        let old = vec![
            row("report.txt", 1, "first"),
            row("report.txt", 1, "second"),
            row("myreport.txt", 1, "weak"),
        ];
        let new = vec![
            row("report", 1, "top-a"),
            row("report", 1, "top-b"),
            row("report.txt", 1, "same"),
            row("a report.txt", 1, "word"),
            row("myreport.txt", 0, "older"),
            row("myreports.txt", 0, "last"),
        ];
        assert_eq!(
            placed(&old, new),
            texts(&[
                (0, &["top-a", "top-b"]),
                (2, &["same", "word"]),
                (3, &["older", "last"])
            ])
        );
        assert_eq!(
            placed(&old, vec![row("report.txt", 2, "newer")]),
            texts(&[(0, &["newer"])])
        );
        assert_eq!(
            placed(&old, vec![row("a report.txt", 1, "word")]),
            texts(&[(2, &["word"])])
        );
        assert_eq!(
            placed(&[], vec![row("report", 1, "a"), row("myreport", 1, "b")]),
            texts(&[(0, &["a", "b"])])
        );
        assert!(placed(&old, Vec::new()).is_empty());
    }

    #[test]
    fn rows_past_the_exact_runs_are_left_for_the_tail() {
        own_process!();
        let old = vec![
            row("report.txt", 1, "o1"),
            row("a report.txt", 1, "o2"),
            row("myreport.txt", 1, "o3"),
        ];
        let new = || {
            vec![
                row("report", 1, "n1"),
                row("report.txt", 0, "n2"),
                row("report.txt", 0, "n3"),
                row("b report.txt", 1, "n4"),
                row("myreports.txt", 1, "n5"),
            ]
        };
        let (exact, late) = runs(&old, new(), 2);
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].0, 0);
        assert_eq!(uris(&exact[0].1), ["n1"]);
        assert_eq!(exact[1].0, 1);
        assert_eq!(uris(&exact[1].1), ["n2", "n3"]);
        assert_eq!(uris(&late), ["n4", "n5"]);
        let (exact, late) = runs(&old, new(), 0);
        assert!(exact.is_empty());
        assert_eq!(uris(&late), ["n1", "n2", "n3", "n4", "n5"]);
        let (exact, late) = runs(&old, new(), 4);
        assert_eq!(exact.len(), 4);
        assert!(late.is_empty());
    }

    #[derive(Default)]
    struct Watched {
        rows: Vec<Row>,
        rest: std::vec::IntoIter<Row>,
        seen: Vec<String>,
        change: Option<(usize, usize)>,
        inserts: usize,
        removes: usize,
        dropped: Vec<(usize, usize)>,
    }

    impl Watched {
        fn holding(rows: Vec<Row>) -> Self {
            Self {
                seen: rows.iter().map(|r| r.uri.clone()).collect(),
                rows,
                ..Self::default()
            }
        }

        fn listed(&self) -> Vec<String> {
            let count = self.rows.len() + self.rest.len();
            (0..count)
                .map(|at| shown(&self.rows, &self.rest, at).unwrap().uri.clone())
                .collect()
        }

        fn begin(&mut self, at: usize, count: usize) {
            assert!(self.change.is_none());
            assert!(count > 0);
            assert_eq!(self.seen, self.listed());
            self.change = Some((at, count));
        }
    }

    impl Ranked for Watched {
        fn parts(&mut self) -> (&mut Vec<Row>, &mut std::vec::IntoIter<Row>) {
            (&mut self.rows, &mut self.rest)
        }

        fn inserting(&mut self, at: usize, count: usize) {
            self.begin(at, count);
        }

        fn inserted(&mut self) {
            let (at, count) = self.change.take().unwrap();
            let listed = self.listed();
            self.seen.splice(at..at, listed[at..at + count].iter().cloned());
            assert_eq!(self.seen, listed);
            self.inserts += 1;
        }

        fn removing(&mut self, at: usize, count: usize) {
            self.begin(at, count);
        }

        fn removed(&mut self) {
            let (at, count) = self.change.take().unwrap();
            self.seen.drain(at..at + count);
            assert_eq!(self.seen, self.listed());
            self.removes += 1;
            self.dropped.push((at, count));
        }
    }

    fn old_rows() -> Vec<Row> {
        vec![
            row("report.txt", 1, "o1"),
            row("a report.txt", 1, "o2"),
            row("annualReport.txt", 1, "o3"),
            row("myreport.txt", 1, "o4"),
        ]
    }

    fn new_rows() -> Vec<Row> {
        vec![
            row("myreports.txt", 1, "n6"),
            row("report", 1, "n1"),
            row("annualReport.txt", 0, "n5"),
            row("report.txt", 1, "n2"),
            row("annualReport.txt", 5, "n4"),
            row("b report.txt", 3, "n3"),
        ]
    }

    const MERGED: [&str; 10] = ["n1", "o1", "n2", "n3", "o2", "n4", "o3", "n5", "o4", "n6"];

    #[test]
    fn a_batch_slides_into_the_ranked_rows_one_insert_per_gap() {
        own_process!();
        let mut list = Watched::holding(old_rows());
        merge_ranked(&mut list, new_rows(), 8);
        assert_eq!(uris(&list.rows), MERGED);
        assert_eq!(list.seen, MERGED);
        assert_eq!(list.rest.len(), 0);
        assert_eq!((list.inserts, list.removes), (5, 0));
    }

    #[test]
    fn past_the_exact_runs_the_rows_below_are_replaced_in_one_go() {
        own_process!();
        for exact in 0..4 {
            let mut list = Watched::holding(old_rows());
            merge_ranked(&mut list, new_rows(), exact);
            assert_eq!(uris(&list.rows), MERGED, "exact {exact}");
            assert_eq!(list.seen, MERGED, "exact {exact}");
            assert_eq!(list.rest.len(), 0);
            assert_eq!((list.inserts, list.removes), (exact + 1, 1), "exact {exact}");
        }
        let mut list = Watched::holding(old_rows());
        merge_ranked(&mut list, new_rows(), 4);
        assert_eq!(uris(&list.rows), MERGED);
        assert_eq!((list.inserts, list.removes), (5, 0));
    }

    #[test]
    fn a_first_batch_is_one_insert_and_an_empty_one_is_none() {
        own_process!();
        let mut list = Watched::default();
        merge_ranked(&mut list, new_rows(), 8);
        assert_eq!(uris(&list.rows), ["n1", "n2", "n3", "n4", "n5", "n6"]);
        assert_eq!((list.inserts, list.removes), (1, 0));
        merge_ranked(&mut list, Vec::new(), 8);
        assert_eq!(list.seen, ["n1", "n2", "n3", "n4", "n5", "n6"]);
        assert_eq!((list.inserts, list.removes), (1, 0));
        let mut list = Watched::default();
        merge_ranked(&mut list, new_rows(), 0);
        assert_eq!(list.seen, ["n1", "n2", "n3", "n4", "n5", "n6"]);
        assert_eq!((list.inserts, list.removes), (1, 0));
    }

    #[test]
    fn old_rows_that_rank_like_the_first_late_row_stay_in_place() {
        own_process!();
        let mut list = Watched::holding(old_rows());
        merge_ranked(&mut list, vec![row("a report.txt", 1, "like-o2")], 0);
        assert_eq!(list.seen, ["o1", "o2", "like-o2", "o3", "o4"]);
        assert_eq!(list.dropped, [(2, 2)]);
    }

    #[test]
    fn late_rows_that_all_rank_last_go_in_without_a_removal() {
        own_process!();
        let mut list = Watched::holding(old_rows());
        let new = vec![
            row("report", 1, "top"),
            row("myreports.txt", 1, "end-a"),
            row("myreports2.txt", 1, "end-b"),
        ];
        merge_ranked(&mut list, new, 1);
        assert_eq!(list.seen, ["top", "o1", "o2", "o3", "o4", "end-a", "end-b"]);
        assert_eq!((list.inserts, list.removes), (2, 0));
    }

    #[test]
    fn rows_a_merge_has_not_reached_yet_still_count_and_show() {
        own_process!();
        let mut model = SearchModel::default();
        model.rows = vec![row("report", 1, "moved")];
        model.rest = vec![row("report.txt", 1, "next"), row("myreport.txt", 1, "last")].into_iter();
        assert_eq!(model.row_count(), 3);
        let at = |i| shown(&model.rows, &model.rest, i).map(|r| r.uri.as_str());
        assert_eq!(
            [at(0), at(1), at(2), at(3)],
            [Some("moved"), Some("next"), Some("last"), None]
        );
    }

    #[test]
    fn merged_rows_keep_old_rows_first_among_equals() {
        own_process!();
        let old = vec![
            row("report.txt", 1, "old-best"),
            row("a report.txt", 1, "old-word"),
            row("myreport.txt", 1, "old-weak"),
        ];
        let new = vec![
            row("report", 1, "new-top"),
            row("report.txt", 1, "new-best"),
            row("b report.txt", 1, "new-word"),
            row("myreport.txt", 1, "new-weak"),
            row("myreports.txt", 1, "new-last"),
        ];
        assert_eq!(
            uris(&merged(old, new)),
            ["new-top", "old-best", "new-best", "old-word", "new-word", "old-weak", "new-weak", "new-last"]
        );
        assert_eq!(
            uris(&merged(Vec::new(), vec![row("report", 1, "only")])),
            ["only"]
        );
        assert_eq!(
            uris(&merged(vec![row("report", 1, "only")], Vec::new())),
            ["only"]
        );
    }

    fn group(state: &'static str, error_kind: &str) -> GroupState {
        GroupState {
            key: "g".into(),
            name: String::new(),
            kind: "folder",
            state,
            folders: 0,
            hits: 0,
            errors: 0,
            limited: false,
            rows: 0,
            error_kind: error_kind.into(),
        }
    }

    fn with_core() -> (tempfile::TempDir, Arc<lautta_core::app::Core>) {
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents", "Downloads", "Pictures"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        (home, core)
    }

    fn hit(uri: &str, entry: Entry) -> SearchHit {
        let uri = Uri::parse(uri).unwrap();
        SearchHit {
            folder_uri: uri.parent().unwrap(),
            uri,
            entry,
        }
    }

    #[test]
    fn a_dropped_model_stops_its_search() {
        own_process!();
        let flag = Arc::new(AtomicBool::new(false));
        let mut model = SearchModel::default();
        model.cancel_flag = Some(Arc::clone(&flag));
        drop(model);
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn rows_show_each_field_through_its_role() {
        own_process!();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.rows.push(Row {
            group: 3,
            group_key: "@device".into(),
            place: "Documents".into(),
            uri: "lautta://user-documents/a.txt".into(),
            folder_uri: "lautta://user-documents/".into(),
            name: "a.txt".into(),
            lossy: true,
            is_dir: true,
            size: 5,
            modified: 7,
            category: "text",
            ranges: "[[0,1]]".into(),
            mime_type: "text/plain".into(),
            thumbnail_source: "image://thumb/a".into(),
            text_thumb: true,
            text_mono: true,
            type_icon: "icon-txt",
            ..Row::default()
        });
        model.selected.insert("lautta://user-documents/a.txt".into());
        let at = model.row_index(0);
        let shown: Vec<String> = (0..=ROLES.len().to_i32())
            .map(|k| model.data(at, USER_ROLE + k).to_qstring().to_string())
            .collect();
        assert_eq!(
            shown,
            [
                "lautta://user-documents/a.txt",
                "a.txt",
                "true",
                "lautta://user-documents/",
                "true",
                "5",
                "7",
                "text",
                "[[0,1]]",
                "@device",
                "Documents",
                "text/plain",
                "image://thumb/a",
                "true",
                "true",
                "icon-txt",
                "3",
                "true",
                "",
            ]
        );
    }

    #[test]
    fn a_hit_without_size_or_date_shows_none_and_an_odd_name_shows_lossy() {
        own_process!();
        let (_home, core) = with_core();
        let root = Uri::parse("lautta://user-documents/").unwrap();
        let groups = vec![SearchGroup {
            key: "@folder".into(),
            name: "Documents".into(),
            kind: GroupKind::Folder,
            roots: vec![SearchRoot {
                uri: root,
                name: "Documents".into(),
            }],
        }];
        let request = SearchRequest {
            text: "note".into(),
            ..Default::default()
        };
        let mut maker = RowMaker::new(groups, &request, core.settings());
        let bare = maker
            .row(
                &core,
                0,
                0,
                &hit(
                    "lautta://user-documents/note.txt",
                    Entry::new(b"note.txt", Kind::File),
                ),
            )
            .unwrap();
        assert_eq!((bare.size, bare.modified, bare.lossy), (-1, -1, false));
        let mut known = Entry::new(b"note\xff.txt", Kind::File);
        known.size = Some(9);
        known.modified = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(2));
        let odd = maker
            .row(&core, 0, 0, &hit("lautta://user-documents/note%FF.txt", known))
            .unwrap();
        assert_eq!((odd.size, odd.modified, odd.lossy), (9, 2000, true));
        assert!(maker
            .row(
                &core,
                1,
                0,
                &hit("lautta://user-documents/note.txt", Entry::default())
            )
            .is_none());
    }

    #[test]
    fn stopping_marks_running_groups_stopped_and_drops_their_late_events() {
        own_process!();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.groups = vec![group("searching", ""), group("done", "")];
        model.group_sizes = vec![0, 0];
        model.running = true;
        let before = model.generation;
        model.cancel();
        let states: Vec<&str> = model.groups.iter().map(|g| g.state).collect();
        assert_eq!(states, ["stopped", "done"]);
        assert!(!model.running);
        model.apply(before, Event::Progress(0, 5));
        assert_eq!(model.folderCount, 0);
        let now = model.generation;
        model.apply(now, Event::Progress(0, 5));
        assert_eq!(model.folderCount, 5);
    }

    #[test]
    fn rows_for_an_unknown_group_are_dropped() {
        own_process!();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.groups = vec![group("searching", "")];
        model.group_sizes = vec![0];
        let now = model.generation;
        model.apply(now, Event::Rows(4, vec![row("report", 1, "a")], Vec::new()));
        assert_eq!((model.row_count(), model.hitCount), (0, 0));
        model.apply(now, Event::Rows(0, vec![row("report", 1, "a")], Vec::new()));
        assert_eq!(
            (model.row_count(), model.hitCount, model.groups[0].rows),
            (1, 1, 1)
        );
    }

    #[test]
    fn a_gone_file_leaves_only_its_own_group() {
        own_process!();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.groups = vec![group("searching", ""), group("searching", "")];
        model.group_sizes = vec![0, 0];
        let gone = "lautta://user-documents/gone.txt";
        let kept = "lautta://user-documents/kept.txt";
        let file = |u| hit(u, Entry::new(b"x", Kind::File));
        model.collected = vec![(0, 0, file(gone)), (0, 0, file(kept)), (1, 0, file(gone))];
        let now = model.generation;
        model.apply(now, Event::Gone(0, vec![gone.into()]));
        let left: Vec<(usize, String)> = model
            .collected
            .iter()
            .map(|(g, _, h)| (*g, h.uri.to_string()))
            .collect();
        assert_eq!(left, [(0, kept.to_owned()), (1, gone.to_owned())]);
    }

    #[test]
    fn files_that_leave_elsewhere_change_nothing_on_screen() {
        own_process!();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.rows = vec![row("report.txt", 0, "lautta://user-documents/a.txt")];
        model.groups = vec![group("done", "")];
        model.group_sizes = vec![1];
        let left = |uri: &str| Departure {
            from: Uri::parse(uri).unwrap(),
            to: None,
        };
        model.drop_departed(&[left("lautta://user-documents/b.txt")]);
        assert_eq!(model.groupsJson.to_string(), "");
        model.drop_departed(&[left("lautta://user-documents/a.txt")]);
        assert_ne!(model.groupsJson.to_string(), "");
        assert!(model.rows.is_empty());
    }

    #[test]
    fn files_that_leave_mark_a_running_search_edited_until_it_ends() {
        own_process!();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        let left = [Departure {
            from: Uri::parse("lautta://user-documents/b.txt").unwrap(),
            to: None,
        }];
        model.drop_departed(&left);
        assert!(!model.edited, "nothing runs");
        model.running = true;
        model.drop_departed(&left);
        assert!(model.edited);
        model.drop_departed(&left);
        assert!(model.edited, "a second departure leaves it edited");
    }

    #[test]
    fn a_narrowed_result_keeps_the_error_of_its_only_failed_place() {
        own_process!();
        let (_home, core) = with_core();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        let request = SearchRequest {
            text: "notes".into(),
            ..Default::default()
        };
        let mut prior = finished(false);
        prior.states = vec![group("done", "")];
        model.show_narrowed(&core, &prior, &request);
        assert_eq!(model.errorKind.to_string(), "");
        prior.states = vec![group("failed", "permission_denied")];
        model.show_narrowed(&core, &prior, &request);
        assert_eq!(model.errorKind.to_string(), "permission_denied");
    }

    #[test]
    fn asking_again_drops_only_a_result_with_failures() {
        own_process!();
        let mut model = SearchModel::default();
        let mut some_folders = finished(false);
        some_folders.states[0].errors = 1;
        let mut whole_place = finished(false);
        whole_place.states.push(group("failed", "disconnected"));
        for (result, kept) in [
            (finished(false), true),
            (some_folders, false),
            (whole_place, false),
        ] {
            model.finished = Some(result);
            model.forgetFailed();
            assert_eq!(model.finished.is_some(), kept);
        }
    }

    #[test]
    fn a_device_search_needs_no_folder_and_a_folder_search_does() {
        own_process!();
        let (_home, _core) = with_core();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.query = QString::from("notes");
        model.scope = QString::from("folder");
        assert!(!model.start());
        model.scope = QString::from("device");
        assert!(model.start());
        assert!(model.running);
        assert_eq!(model.depthLimit, -1);
        model.cancel();
    }

    #[test]
    fn a_server_folder_search_says_how_deep_it_looks() {
        own_process!();
        let (_home, core) = with_core();
        core.locations.register(
            Location::remote(
                "nv-qt-search",
                LocationKind::Server {
                    provider: "sftp".into(),
                },
                "NAS",
                None,
            ),
            Arc::new(MemoryProvider::default()),
        );
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        assert!(model.hasOtherPlaces());
        let scopes: Vec<serde_json::Value> =
            serde_json::from_str(&model.scopeLocationsJson().to_string()).unwrap();
        let nas: Vec<&serde_json::Value> = scopes.iter().filter(|s| s["label"] == "NAS").collect();
        assert_eq!(nas.len(), 1, "{scopes:?}");
        assert_eq!(
            (&nas[0]["value"], &nas[0]["kind"]),
            (&"location:nv-qt-search".into(), &"server".into())
        );
        model.query = QString::from("notes");
        model.scope = QString::from("folder");
        model.rootUri = QString::from("lautta://nv-qt-search/");
        assert!(model.start());
        assert_eq!(
            model.depthLimit,
            lautta_core::search::SERVER_SEARCH_DEPTH.to_i32()
        );
        model.cancel();
    }

    #[test]
    fn only_the_device_has_no_other_places() {
        own_process!();
        let (_home, _core) = with_core();
        assert!(!SearchModel::default().hasOtherPlaces());
    }

    #[test]
    fn a_renamed_file_takes_the_look_of_its_new_name_and_a_folder_stays_a_folder() {
        own_process!();
        let (_home, _core) = with_core();
        let boxed = QObjectBox::new(SearchModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        model.rows = vec![
            Row {
                uri: "lautta://user-documents/a.txt".into(),
                category: category_of_name(b"a.txt").icon_name(),
                ..Row::default()
            },
            Row {
                uri: "lautta://user-documents/d".into(),
                is_dir: true,
                category: "folder",
                ..Row::default()
            },
        ];
        model.replaceUri(
            "lautta://user-documents/a.txt".into(),
            "lautta://user-documents/b.png".into(),
        );
        model.replaceUri(
            "lautta://user-documents/d".into(),
            "lautta://user-documents/e.png".into(),
        );
        assert_ne!(
            category_of_name(b"a.txt").icon_name(),
            category_of_name(b"b.png").icon_name()
        );
        assert_eq!(model.rows[0].category, category_of_name(b"b.png").icon_name());
        assert_eq!(
            (model.rows[1].category, model.rows[1].name.as_str()),
            ("folder", "e.png")
        );
    }
}
