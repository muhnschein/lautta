// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::json::{from_json, to_json};
use crate::runtime::{core, handle};
use lautta_core::app::Core;
use lautta_core::app_search::{
    highlight_span, ScopeEvent, SearchGroup, SearchRequest, SearchScope, LOCATION_SCOPE_PREFIX,
};
use lautta_core::locations::LocationKind;
use lautta_core::mime::{self, category_of_name};
use lautta_core::search::{MatchMode, SearchHit, SearchSummary};
use lautta_core::settings::Settings;
use lautta_core::Uri;
use qmetaobject::prelude::*;
use qmetaobject::{queued_callback, QPointer, QVariantList, USER_ROLE};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
    hl_start: i32,
    hl_len: i32,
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

const ROLES: [&str; 20] = [
    "section",
    "uri",
    "name",
    "nameIsLossy",
    "folderUri",
    "isDir",
    "size",
    "modified",
    "category",
    "matchStart",
    "matchLength",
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
    cancel: qt_method!(fn(&mut self)),
    clear: qt_method!(fn(&mut self)),
    refreshRecent: qt_method!(fn(&mut self)),
    clearRecent: qt_method!(fn(&mut self)),
    rememberSearch: qt_method!(fn(&mut self)),
    canSearch: qt_method!(fn(&self) -> bool),
    hasOtherPlaces: qt_method!(fn(&self) -> bool),
    scopeLocationsJson: qt_method!(fn(&self) -> QString),

    selectedCount: qt_property!(i32; NOTIFY selectionChanged),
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
    selected: HashSet<String>,
    edited: bool,
    group_sizes: Vec<usize>,
    groups: Vec<GroupState>,
    generation: u64,
    cancel_flag: Option<Arc<AtomicBool>>,
    running_search: Option<(SearchScope, Option<Uri>, SearchRequest, Vec<SearchGroup>)>,
    collected: Vec<(usize, usize, SearchHit)>,
    finished: Option<Finished>,
}

impl Drop for SearchModel {
    fn drop(&mut self) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl QAbstractListModel for SearchModel {
    fn row_count(&self) -> i32 {
        self.rows.len() as i32
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let Some(r) = usize::try_from(index.row()).ok().and_then(|i| self.rows.get(i)) else {
            return QVariant::default();
        };
        let text = |s: &str| QVariant::from(QString::from(s));
        match role - USER_ROLE {
            0 => text(if self.scope() == SearchScope::Folder {
                &r.place
            } else {
                &r.group_key
            }),
            1 => text(&r.uri),
            2 => text(&r.name),
            3 => QVariant::from(r.lossy),
            4 => text(&r.folder_uri),
            5 => QVariant::from(r.is_dir),
            6 => QVariant::from(r.size),
            7 => QVariant::from(r.modified),
            8 => text(r.category),
            9 => QVariant::from(r.hl_start),
            10 => QVariant::from(r.hl_len),
            11 => text(&r.group_key),
            12 => text(&r.place),
            13 => text(&r.mime_type),
            14 => text(&r.thumbnail_source),
            15 => QVariant::from(r.text_thumb),
            16 => QVariant::from(r.text_mono),
            17 => text(r.type_icon),
            18 => QVariant::from(r.group as i32),
            19 => QVariant::from(self.selected.contains(&r.uri)),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        ROLES
            .iter()
            .enumerate()
            .map(|(i, n)| (USER_ROLE + i as i32, QByteArray::from(*n)))
            .collect()
    }
}

struct RowMaker {
    groups: Vec<SearchGroup>,
    text: String,
    mode: MatchMode,
    settings: Settings,
}

impl RowMaker {
    fn row(&self, core: &Core, group: usize, root: usize, hit: &SearchHit) -> Option<Row> {
        let spec = self.groups.get(group)?;
        let root = spec.roots.get(root)?;
        let e = &hit.entry;
        let name = e.display_name();
        let span = highlight_span(&name, &self.text, self.mode);
        let look = core.item_look(&hit.uri, e.is_dir(), &self.settings);
        Some(Row {
            group,
            group_key: spec.key.clone(),
            place: spec.place(root, &hit.folder_uri),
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
            hl_start: span.map_or(0, |s| s.0 as i32),
            hl_len: span.map_or(0, |s| s.1 as i32),
            mime_type: look.mime_type,
            thumbnail_source: look.thumbnail_source,
            text_thumb: look.text_thumb,
            text_mono: look.text_mono,
            type_icon: look.type_icon,
            name,
        })
    }
}

fn insert_at(group_sizes: &[usize], group: usize) -> usize {
    group_sizes.iter().take(group + 1).sum()
}

fn place_order(place: &str, name: &str) -> (Vec<String>, String, String) {
    (
        place.split(" \u{203a} ").map(str::to_lowercase).collect(),
        place.to_owned(),
        name.to_lowercase(),
    )
}

fn row_place_order(row: &Row) -> (Vec<String>, String, String) {
    place_order(&row.place, &row.name)
}

fn merge_points<T, K: Ord>(existing: &[T], incoming: &[K], key: impl Fn(&T) -> K) -> Vec<usize> {
    incoming
        .iter()
        .map(|k| existing.partition_point(|e| key(e) <= *k))
        .collect()
}

fn merge_runs<T>(start: usize, points: &[usize], items: Vec<T>) -> Vec<(usize, Vec<T>)> {
    let mut runs: Vec<(usize, Vec<T>)> = Vec::new();
    let mut last = None;
    for (item, &at) in items.into_iter().zip(points) {
        match runs.last_mut() {
            Some((_, run)) if last == Some(at) => run.push(item),
            _ => runs.push((at, vec![item])),
        }
        last = Some(at);
    }
    let mut shift = start;
    for (at, run) in &mut runs {
        *at += shift;
        shift += run.len();
    }
    runs
}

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
        SearchRequest {
            mode: MatchMode::for_text(&text),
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
            let _ = core.recent_searches.remember(&key, &text);
        }
        self.refreshRecent();
    }

    fn clearRecent(&mut self) {
        let key = self.recents_key();
        if let (Some(core), false) = (core(), key.is_empty()) {
            let _ = core.recent_searches.clear(&key);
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
        self.generation += 1;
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
            (SearchScope::Folder, Some(r)) => core.search_depth(r).map_or(-1, |d| d as i32),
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
        self.cancel_flag = Some(cancel.clone());
        let generation = self.generation;
        let me = QPointer::from(&*self);
        let post = queued_callback(move |event: Event| {
            if let Some(model) = me.as_pinned() {
                model.borrow_mut().apply(generation, event);
            }
        });
        let maker = RowMaker {
            groups: groups.clone(),
            text: request.text.clone(),
            mode: request.mode,
            settings: core.settings(),
        };
        handle().spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let search_core = core.clone();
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
                        post(Event::Gone(group, uris.iter().map(ToString::to_string).collect()))
                    }
                    ScopeEvent::Done { group, result } => post(Event::GroupDone(
                        group,
                        result.map_err(|e| (e.kind.name().to_owned(), e.message)),
                    )),
                }
            }
            let _ = search.await;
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
                self.folderCount = self.groups.iter().map(|g| g.folders).sum::<u64>() as i32;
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
                            g.error_kind = kind.clone();
                            if self.groups.len() == 1 {
                                self.errorKind = QString::from(kind.as_str());
                                self.errorMessage = QString::from(message.as_str());
                            }
                        }
                    }
                }
                self.folderCount = self.groups.iter().map(|g| g.folders).sum::<u64>() as i32;
                self.errorCount = self.groups.iter().map(|g| g.errors).sum::<u64>() as i32;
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
        let maker = RowMaker {
            groups: prior.groups.clone(),
            text: request.text.clone(),
            mode: request.mode,
            settings: core.settings(),
        };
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
            if let Some(row) = maker.row(core, *group, *root, hit) {
                by_group[*group].push(row);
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
        self.folderCount = self.groups.iter().map(|g| g.folders).sum::<u64>() as i32;
        self.errorCount = self.groups.iter().map(|g| g.errors).sum::<u64>() as i32;
        self.publish_groups();
    }

    fn remove_rows(&mut self, group: usize, uris: &[String]) {
        let gone: std::collections::HashSet<&str> = uris.iter().map(String::as_str).collect();
        self.collected
            .retain(|(g, _, hit)| *g != group || !gone.contains(hit.uri.to_string().as_str()));
        let mut i = self.rows.len();
        while i > 0 {
            i -= 1;
            if self.rows[i].group == group && gone.contains(self.rows[i].uri.as_str()) {
                self.begin_remove_rows(i as i32, i as i32);
                let row = self.rows.remove(i);
                self.end_remove_rows();
                self.selected.remove(&row.uri);
                if let Some(n) = self.group_sizes.get_mut(group) {
                    *n = n.saturating_sub(1);
                }
            }
        }
        if let Some(g) = self.groups.get_mut(group) {
            g.rows = self.group_sizes.get(group).copied().unwrap_or(0);
        }
        self.hitCount = self.rows.len() as i32;
        self.publish_groups();
        self.publish_selection();
    }

    fn add_rows(&mut self, group: usize, mut rows: Vec<Row>) {
        if rows.is_empty() || group >= self.group_sizes.len() {
            return;
        }
        let end = insert_at(&self.group_sizes, group);
        let n = rows.len();
        if self.scope() == SearchScope::Folder {
            rows.sort_by_cached_key(row_place_order);
            let start = end - self.group_sizes[group];
            let keys: Vec<_> = rows.iter().map(row_place_order).collect();
            let points = merge_points(&self.rows[start..end], &keys, row_place_order);
            for (at, run) in merge_runs(start, &points, rows) {
                self.insert_run(at, run);
            }
        } else {
            self.insert_run(end, rows);
        }
        self.group_sizes[group] += n;
        if let Some(g) = self.groups.get_mut(group) {
            g.rows = self.group_sizes[group];
        }
        self.hitCount = self.rows.len() as i32;
        self.publish_groups();
    }
}

impl SearchModel {
    fn insert_run(&mut self, at: usize, run: Vec<Row>) {
        let n = run.len();
        self.begin_insert_rows(at as i32, (at + n) as i32 - 1);
        self.rows.splice(at..at, run);
        self.end_insert_rows();
    }

    fn index_of(&self, uri: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.uri == uri)
    }

    fn row_changed(&mut self, i: usize) {
        let at = self.row_index(i as i32);
        self.data_changed(at, at);
    }

    fn publish_selection(&mut self) {
        let count = self.selected.len() as i32;
        if count != self.selectedCount {
            self.selectedCount = count;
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
        let (first, last) = (self.row_index(0), self.row_index(self.rows.len() as i32 - 1));
        self.data_changed(first, last);
        self.publish_selection();
    }

    fn clearSelection(&mut self) {
        let shown: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.selected.contains(&self.rows[i].uri))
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
        let kind = match self.index_of(&uri.to_string()).map(|i| self.rows[i].is_dir) {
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
            let r = self.index_of(u).map(|i| &self.rows[i])?;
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
        let row = &mut self.rows[i];
        let name = uri.name().unwrap_or_default();
        let look = core.item_look(&uri, row.is_dir, &settings);
        row.name = String::from_utf8_lossy(name).into_owned();
        row.lossy = std::str::from_utf8(name).is_err();
        if !row.is_dir {
            row.category = category_of_name(name).icon_name();
        }
        row.hl_start = 0;
        row.hl_len = 0;
        row.mime_type = look.mime_type;
        row.thumbnail_source = look.thumbnail_source;
        row.text_thumb = look.text_thumb;
        row.text_mono = look.text_mono;
        row.type_icon = look.type_icon;
        row.uri = new.clone();
        if self.selected.remove(&old) {
            self.selected.insert(new);
        }
        self.row_changed(i);
    }
}

impl Finished {
    fn narrowed_by(&self, scope: &SearchScope, root: Option<&Uri>, request: &SearchRequest) -> bool {
        self.scope == *scope
            && self.root.as_ref() == root
            && !self.states.iter().any(|g| g.limited)
            && request.narrows(&self.request)
    }
}

#[cfg(test)]
mod tests {
    use super::{insert_at, merge_points, merge_runs, place_order, Finished, GroupState};
    use lautta_core::app_search::{SearchRequest, SearchScope};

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
        let longer = SearchRequest {
            text: "notes".into(),
            ..Default::default()
        };
        assert!(longer.narrows(&finished(false).request));
        assert!(finished(false).narrowed_by(&SearchScope::Device, None, &longer));
        assert!(!finished(true).narrowed_by(&SearchScope::Device, None, &longer));
        assert!(!finished(false).narrowed_by(&SearchScope::Everywhere, None, &longer));
    }

    #[test]
    fn rows_of_a_group_go_after_its_own_and_before_later_groups() {
        let sizes = [2, 0, 3];
        assert_eq!(insert_at(&sizes, 0), 2);
        assert_eq!(insert_at(&sizes, 1), 2);
        assert_eq!(insert_at(&sizes, 2), 5);
        assert_eq!(insert_at(&[], 0), 0);
    }

    #[test]
    fn folder_results_keep_each_folder_together_in_tree_order() {
        let mut rows = vec![
            ("Docs \u{203a} a", "memo_one"),
            ("Docs \u{203a} b", "memo_three"),
            ("Docs \u{203a} a", "memo_two"),
            ("Docs", "memo_root"),
            ("Docs \u{203a} a b", "memo_space"),
            ("Docs \u{203a} a \u{203a} deep", "memo_deep"),
            ("Docs \u{203a} A", "memo_upper"),
        ];
        rows.sort_by_key(|(place, name)| place_order(place, name));
        let names: Vec<&str> = rows.iter().map(|(_, name)| *name).collect();
        assert_eq!(
            names,
            [
                "memo_root",
                "memo_upper",
                "memo_one",
                "memo_two",
                "memo_deep",
                "memo_space",
                "memo_three"
            ]
        );
    }

    #[test]
    fn later_hits_land_inside_their_folder() {
        let shown = [("a", "memo_one"), ("a", "memo_two"), ("b", "memo_three")];
        let key = |r: &(&str, &str)| place_order(r.0, r.1);
        let incoming = [
            key(&("a", "memo_four")),
            key(&("a", "memo_zed")),
            key(&("c", "memo")),
        ];
        assert_eq!(merge_points(&shown, &incoming, key), [1, 2, 3]);
        assert_eq!(merge_points(&shown, &[key(&("a", "memo_two"))], key), [2]);
        assert_eq!(merge_points(&[], &[key(&("a", "x"))], key), [0]);
    }

    #[test]
    fn merged_runs_shift_by_the_rows_put_in_before_them() {
        assert_eq!(
            merge_runs(2, &[0, 0, 1, 3], vec!['a', 'b', 'c', 'd']),
            [(2, vec!['a', 'b']), (5, vec!['c']), (8, vec!['d'])]
        );
        assert_eq!(merge_runs(0, &[1, 1], vec!['x', 'y']), [(1, vec!['x', 'y'])]);
        assert!(merge_runs::<char>(4, &[], Vec::new()).is_empty());
    }
}
