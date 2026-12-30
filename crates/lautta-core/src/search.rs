// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::db::Db;
use crate::entry::{Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::filter::fold_text;
use crate::fuzzy::{utf16_ranges, Pattern, Scratch};
use crate::mime::{category_of, FileCategory};
use crate::num::At as _;
use crate::num::Num as _;
use crate::provider::{list_all, Lane, Provider, ProviderResolver};
use crate::uri::Uri;
use crate::vpath::VPath;
use async_trait::async_trait;
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::mpsc;

const WALK_CONCURRENCY: usize = 2;
pub const RECENT_SEARCHES_PER_LOCATION: usize = 10;
pub const SERVER_SEARCH_DEPTH: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    #[default]
    Substring,
    Glob,
    Fuzzy,
}

impl MatchMode {
    #[must_use]
    pub fn for_text(text: &str, fuzzy: bool) -> Self {
        if text.contains(['*', '?', '[']) {
            Self::Glob
        } else if fuzzy {
            Self::Fuzzy
        } else {
            Self::Substring
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    pub text: String,
    pub mode: MatchMode,
    pub types: BTreeSet<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub modified_after: Option<SystemTime>,
    pub modified_before: Option<SystemTime>,
    pub include_hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub uri: Uri,
    pub entry: Entry,
    pub folder_uri: Uri,
}

#[derive(Debug, Clone)]
pub struct FolderListing {
    pub folder: Uri,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone)]
pub struct WalkOptions {
    pub depth_limit: Option<u32>,
    pub include_hidden: bool,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WalkStats {
    pub folders: u64,
    pub errors: u64,
}

#[async_trait]
pub trait TreeWalker: Send + Sync {
    async fn walk(
        &self,
        root: &Uri,
        opts: &WalkOptions,
        out: mpsc::Sender<FolderListing>,
    ) -> Result<WalkStats>;
}

pub struct ListWalker<'a> {
    resolver: &'a dyn ProviderResolver,
}

crate::opaque_debug!(ListWalker<'_>);

impl<'a> ListWalker<'a> {
    pub fn new(resolver: &'a dyn ProviderResolver) -> Self {
        ListWalker { resolver }
    }
}

type Listed = (VPath, u32, Result<Vec<Entry>>);

async fn list_dir(provider: Arc<dyn Provider>, dir: VPath, depth: u32) -> Listed {
    let res = list_all(provider.as_ref(), &dir, Lane::Interactive).await;
    (dir, depth, res)
}

fn descend(entry: &Entry, opts: &WalkOptions) -> bool {
    entry.kind == Kind::Dir && (opts.include_hidden || !entry.is_hidden())
}

#[async_trait]
impl TreeWalker for ListWalker<'_> {
    async fn walk(
        &self,
        root: &Uri,
        opts: &WalkOptions,
        out: mpsc::Sender<FolderListing>,
    ) -> Result<WalkStats> {
        let provider = self.resolver.provider(&root.location)?;
        let mut stats = WalkStats::default();
        let mut queue: VecDeque<(VPath, u32)> = VecDeque::from([(root.path.clone(), 0)]);
        let mut seen: HashSet<VPath> = HashSet::from([root.path.clone()]);
        let mut running = FuturesUnordered::new();
        loop {
            while running.len() < WALK_CONCURRENCY && !opts.cancel.load(Ordering::Relaxed) {
                let Some((dir, depth)) = queue.pop_front() else {
                    break;
                };
                running.push(list_dir(Arc::clone(&provider), dir, depth));
            }
            let Some((dir, depth, res)) = running.next().await else {
                return Ok(stats);
            };
            if opts.cancel.load(Ordering::Relaxed) {
                return Ok(stats);
            }
            let entries = match res {
                Ok(entries) => entries,
                Err(e) if dir == root.path => return Err(e),
                Err(_) => {
                    stats.errors = stats.errors.saturating_add(1);
                    continue;
                }
            };
            stats.folders = stats.folders.saturating_add(1);
            enqueue_children(&dir, depth, &entries, opts, &mut seen, &mut queue);
            let folder = Uri::new(root.location.clone(), dir);
            if out.send(FolderListing { folder, entries }).await.is_err() {
                return Ok(stats);
            }
        }
    }
}

fn enqueue_children(
    dir: &VPath,
    depth: u32,
    entries: &[Entry],
    opts: &WalkOptions,
    seen: &mut HashSet<VPath>,
    queue: &mut VecDeque<(VPath, u32)>,
) {
    if opts.depth_limit.is_some_and(|limit| depth >= limit) {
        return;
    }
    for entry in entries.iter().filter(|e| descend(e, opts)) {
        if let Ok(child) = dir.join(&entry.name) {
            if seen.insert(child.clone()) {
                queue.push_back((child, depth.saturating_add(1)));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Relevance {
    score: Reverse<u32>,
    length: u32,
}

fn lower_chars(s: &str) -> Vec<char> {
    s.chars()
        .map(|c| fold_text(&c.to_string()).chars().next().unwrap_or(c))
        .collect()
}

fn longest_glob_literal(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut best: &[char] = &[];
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        let next = match chars.at(i) {
            '*' | '?' => i.saturating_add(1),
            '[' => glob_class_end(&chars, i.saturating_add(1)),
            _ => {
                i = i.saturating_add(1);
                continue;
            }
        };
        if i.saturating_sub(start) > best.len() {
            best = chars.get(start..i).unwrap_or_default();
        }
        i = next;
        start = next;
    }
    if chars.len().saturating_sub(start) > best.len() {
        best = chars.get(start..).unwrap_or_default();
    }
    best.iter().collect()
}

fn glob_class_end(chars: &[char], mut i: usize) -> usize {
    if chars.get(i) == Some(&'!') {
        i = i.saturating_add(1);
    }
    if chars.get(i) == Some(&']') {
        i = i.saturating_add(1);
    }
    while i < chars.len() && chars.at(i) != ']' {
        i = i.saturating_add(1);
    }
    i.saturating_add(1)
}

fn literal_ranges(name: &str, literal: &[char]) -> Vec<(u32, u32)> {
    if literal.is_empty() {
        return Vec::new();
    }
    let hay = lower_chars(name);
    let mut marked = Vec::new();
    let mut at = 0_usize;
    while at.saturating_add(literal.len()) <= hay.len() {
        if hay.get(at..at.saturating_add(literal.len())) == Some(literal) {
            marked.extend(at.to_u32()..at.saturating_add(literal.len()).to_u32());
            at = at.saturating_add(literal.len());
        } else {
            at = at.saturating_add(1);
        }
    }
    utf16_ranges(name, &marked)
}

pub struct NameMatcher {
    mode: MatchMode,
    glob: Option<glob::Pattern>,
    pattern: Pattern,
    literal: String,
    marked: Vec<char>,
}

crate::opaque_debug!(NameMatcher);

impl NameMatcher {
    pub fn new(text: &str, mode: MatchMode) -> Result<Self> {
        let glob = match mode {
            MatchMode::Glob if !text.is_empty() => Some(
                glob::Pattern::new(&fold_text(text))
                    .map_err(|_cause| Error::new(ErrorKind::InvalidArgument, "invalid search pattern"))?,
            ),
            _ => None,
        };
        let pattern = match mode {
            MatchMode::Fuzzy => Pattern::parse(text),
            MatchMode::Substring => Pattern::literal(text),
            MatchMode::Glob => Pattern::default(),
        };
        let literal = match mode {
            MatchMode::Fuzzy => pattern.literal_part().to_owned(),
            MatchMode::Substring => text.to_owned(),
            MatchMode::Glob => longest_glob_literal(text),
        };
        let marked = match mode {
            MatchMode::Fuzzy => Vec::new(),
            _ => lower_chars(&literal),
        };
        Ok(Self {
            mode,
            glob,
            pattern,
            literal,
            marked,
        })
    }

    #[must_use]
    pub fn literal(&self) -> &str {
        &self.literal
    }

    #[must_use]
    pub fn asked_of_servers(&self) -> &str {
        match self.mode {
            MatchMode::Fuzzy => self.pattern.longest_word(),
            _ => &self.literal,
        }
    }

    fn rank(&self, score: u32, length: usize) -> Relevance {
        Relevance {
            score: Reverse(score),
            length: if self.pattern.is_empty() {
                0
            } else {
                length.to_u32()
            },
        }
    }

    pub fn relevance(&self, name: &[u8], scratch: &mut Scratch) -> Option<Relevance> {
        if let Some(glob) = &self.glob {
            return glob
                .matches(&fold_text(&String::from_utf8_lossy(name)))
                .then(Relevance::default);
        }
        let score = self.pattern.score(name, scratch)?;
        let length = if name.is_ascii() {
            name.len()
        } else {
            String::from_utf8_lossy(name).chars().count()
        };
        Some(self.rank(score, length))
    }

    pub fn locate(&self, name: &str, scratch: &mut Scratch) -> Option<(Relevance, Vec<(u32, u32)>)> {
        if self.mode == MatchMode::Fuzzy {
            let found = self.pattern.locate(name, scratch)?;
            return Some((self.rank(found.score, name.chars().count()), found.ranges));
        }
        let relevance = self.relevance(name.as_bytes(), scratch)?;
        Some((relevance, literal_ranges(name, &self.marked)))
    }
}

pub struct Matcher<'q> {
    query: &'q SearchQuery,
    name: NameMatcher,
}

crate::opaque_debug!(Matcher<'_>);

impl<'q> Matcher<'q> {
    pub fn new(query: &'q SearchQuery) -> Result<Self> {
        Ok(Matcher {
            query,
            name: NameMatcher::new(&query.text, query.mode)?,
        })
    }

    #[must_use]
    pub fn name(&self) -> &NameMatcher {
        &self.name
    }

    fn attributes_match(&self, entry: &Entry) -> bool {
        let q = self.query;
        let size_ok = match entry.size {
            _ if q.min_size.is_none() && q.max_size.is_none() => true,
            Some(s) => q.min_size.is_none_or(|m| s >= m) && q.max_size.is_none_or(|m| s <= m),
            None => false,
        };
        size_ok && self.dates_match(entry)
    }

    fn dates_match(&self, entry: &Entry) -> bool {
        let q = self.query;
        if q.modified_after.is_none() && q.modified_before.is_none() {
            return true;
        }
        let Some(t) = entry.modified else {
            return false;
        };
        q.modified_after.is_none_or(|a| t >= a) && q.modified_before.is_none_or(|b| t <= b)
    }

    pub fn accepts(&self, entry: &Entry, classify: &(dyn Fn(&Entry) -> String + Send + Sync)) -> bool {
        (self.query.include_hidden || !entry.is_hidden())
            && self.attributes_match(entry)
            && (self.query.types.is_empty() || self.query.types.contains(&classify(entry)))
    }

    pub fn relevance(
        &self,
        entry: &Entry,
        classify: &(dyn Fn(&Entry) -> String + Send + Sync),
        scratch: &mut Scratch,
    ) -> Option<Relevance> {
        if !self.accepts(entry, classify) {
            return None;
        }
        self.name.relevance(&entry.name, scratch)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchSummary {
    pub folders: u64,
    pub hits: u64,
    pub errors: u64,
    pub canceled: bool,
    pub limited: bool,
}

pub type FolderProgress = Arc<dyn Fn(u64) + Send + Sync>;

#[derive(Clone)]
pub struct SearchOptions {
    pub depth_limit: Option<u32>,
    pub cancel: Arc<AtomicBool>,
    pub walker: Option<Arc<dyn TreeWalker>>,
    pub progress: Option<FolderProgress>,
}

crate::opaque_debug!(SearchOptions);

impl SearchOptions {
    pub fn new(depth_limit: Option<u32>, cancel: Arc<AtomicBool>) -> Self {
        Self {
            depth_limit,
            cancel,
            walker: None,
            progress: None,
        }
    }

    #[must_use]
    pub fn with_progress(mut self, progress: FolderProgress) -> Self {
        self.progress = Some(progress);
        self
    }
}

pub async fn search(
    resolver: &dyn ProviderResolver,
    root: Uri,
    query: &SearchQuery,
    options: SearchOptions,
    classify: &(dyn Fn(&Entry) -> String + Send + Sync),
    out: mpsc::Sender<Vec<SearchHit>>,
) -> Result<SearchSummary> {
    let matcher = Matcher::new(query)?;
    let walk_opts = WalkOptions {
        depth_limit: options.depth_limit,
        include_hidden: query.include_hidden,
        cancel: Arc::clone(&options.cancel),
    };
    let (tx, mut rx) = mpsc::channel::<FolderListing>(4);
    let list_walker = ListWalker::new(resolver);
    let walker_ref: &dyn TreeWalker = match &options.walker {
        Some(w) => w.as_ref(),
        None => &list_walker,
    };
    let (matcher_ref, out_ref, cancel_ref) = (&matcher, &out, &options.cancel);
    let progress = options.progress.clone();
    let consume = async move {
        let mut hits = 0u64;
        let mut folders = 0u64;
        let mut scratch = Scratch::default();
        while let Some(listing) = rx.recv().await {
            folders = folders.saturating_add(1);
            if let Some(report) = &progress {
                report(folders);
            }
            let batch = hits_in(matcher_ref, classify, &listing, &mut scratch);
            if batch.is_empty() {
                continue;
            }
            hits = hits.saturating_add(batch.len() as u64);
            if out_ref.send(batch).await.is_err() {
                cancel_ref.store(true, Ordering::Relaxed);
                break;
            }
        }
        hits
    };
    let (walked, hits) = tokio::join!(walker_ref.walk(&root, &walk_opts, tx), consume);
    let stats = walked?;
    Ok(SearchSummary {
        folders: stats.folders,
        hits,
        errors: stats.errors,
        canceled: options.cancel.load(Ordering::Relaxed),
        limited: false,
    })
}

fn hits_in(
    matcher: &Matcher<'_>,
    classify: &(dyn Fn(&Entry) -> String + Send + Sync),
    listing: &FolderListing,
    scratch: &mut Scratch,
) -> Vec<SearchHit> {
    listing
        .entries
        .iter()
        .filter(|e| matcher.relevance(e, classify, scratch).is_some())
        .filter_map(|e| {
            Some(SearchHit {
                uri: listing.folder.join(&e.name).ok()?,
                entry: e.clone(),
                folder_uri: listing.folder.clone(),
            })
        })
        .collect()
}

pub fn filter_hits<T>(
    items: Vec<T>,
    hit: impl Fn(&T) -> &SearchHit,
    query: &SearchQuery,
    classify: &(dyn Fn(&Entry) -> String + Send + Sync),
) -> Result<Vec<T>> {
    let matcher = Matcher::new(query)?;
    let mut scratch = Scratch::default();
    Ok(items
        .into_iter()
        .filter(|item| {
            matcher
                .relevance(&hit(item).entry, classify, &mut scratch)
                .is_some()
        })
        .collect())
}

#[must_use]
pub fn filter_type(entry: &Entry) -> String {
    let filter = match category_of(entry) {
        FileCategory::Folder => "folder",
        FileCategory::Image => "image",
        FileCategory::Video => "video",
        FileCategory::Audio => "audio",
        FileCategory::Document
        | FileCategory::Pdf
        | FileCategory::Spreadsheet
        | FileCategory::Presentation => "document",
        FileCategory::Archive => "archive",
        FileCategory::Text | FileCategory::Markdown | FileCategory::Code => "text",
        _ => "other",
    };
    filter.to_owned()
}

#[derive(Clone)]
pub struct RecentSearches {
    db: Db,
}

crate::opaque_debug!(RecentSearches);

impl RecentSearches {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    pub fn add(&self, location: &str, query: &str) -> Result<()> {
        self.add_at(location, query, crate::org::now_ms())
    }

    pub fn add_at(&self, location: &str, query: &str, at_ms: i64) -> Result<()> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(());
        }
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO recent_searches(location_id, query, at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(location_id, query) DO UPDATE SET at_ms = excluded.at_ms",
            (location, query, at_ms),
        )?;
        conn.execute(
            "DELETE FROM recent_searches WHERE location_id = ?1 AND id NOT IN
             (SELECT id FROM recent_searches WHERE location_id = ?1
              ORDER BY at_ms DESC, id DESC LIMIT ?2)",
            (location, RECENT_SEARCHES_PER_LOCATION.to_i64()),
        )?;
        drop(conn);
        Ok(())
    }

    pub fn remember(&self, location: &str, query: &str) -> Result<()> {
        self.remember_at(location, query, crate::org::now_ms())
    }

    pub fn remember_at(&self, location: &str, query: &str, at_ms: i64) -> Result<()> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(());
        }
        if let Some(latest) = self.list(location)?.into_iter().next() {
            let grew = latest.len() < query.len() && query.to_lowercase().starts_with(&latest.to_lowercase());
            if grew {
                self.db.lock().execute(
                    "DELETE FROM recent_searches WHERE location_id = ?1 AND query = ?2",
                    (location, &latest),
                )?;
            }
        }
        self.add_at(location, query, at_ms)
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn list(&self, location: &str) -> Result<Vec<String>> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(
            "SELECT query FROM recent_searches WHERE location_id = ?1 ORDER BY at_ms DESC, id DESC",
        )?;
        let rows = stmt
            .query_map([location], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn clear(&self, location: &str) -> Result<usize> {
        let n = self
            .db
            .lock()
            .execute("DELETE FROM recent_searches WHERE location_id = ?1", [location])?;
        Ok(n)
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn progress_counts_every_folder_walked() {
        let (m, res) = fixture();
        m.add_file("a/x.txt", b"", 0);
        m.add_file("a/b/y.txt", b"", 0);
        m.add_file("c/z.txt", b"", 0);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let options = SearchOptions::new(None, Arc::new(AtomicBool::new(false)))
            .with_progress(Arc::new(move |n| record.lock().unwrap().push(n)));
        let (tx, mut rx) = mpsc::channel(64);
        let query = SearchQuery {
            text: "x".into(),
            ..Default::default()
        };
        let summary = search(
            &res,
            Uri::parse("lautta://l/").unwrap(),
            &query,
            options,
            &filter_type,
            tx,
        )
        .await
        .unwrap();
        while rx.recv().await.is_some() {}
        assert_eq!(summary.folders, 4);
        assert_eq!(*seen.lock().unwrap(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn wildcards_make_a_pattern_and_plain_text_a_substring() {
        for text in ["*.pdf", "IMG_20??", "[ab]c", "a*"] {
            assert_eq!(MatchMode::for_text(text, false), MatchMode::Glob, "{text}");
            assert_eq!(MatchMode::for_text(text, true), MatchMode::Glob, "{text}");
        }
        for text in ["thesis", "", "budget 2026", "a.b-c_(1)"] {
            assert_eq!(MatchMode::for_text(text, false), MatchMode::Substring, "{text}");
            assert_eq!(MatchMode::for_text(text, true), MatchMode::Fuzzy, "{text}");
        }
    }

    fn glob_literal(glob: &str) -> String {
        NameMatcher::new(glob, MatchMode::Glob)
            .unwrap()
            .literal()
            .to_owned()
    }

    #[test]
    fn a_glob_needle_is_part_of_every_name_the_glob_matches() {
        for (glob, name) in [
            ("*.[jp][pn]g", "photo.jpg"),
            ("*[0-9]*", "report2.txt"),
            ("[!.]*", "readme"),
            ("[]x]ab*", "]abc"),
            ("[!]]tail", "atail"),
        ] {
            let needle = glob_literal(glob);
            assert!(
                name.contains(&needle),
                "{glob}: needle {needle:?} is not in {name}"
            );
        }
    }

    #[test]
    fn a_glob_needle_is_the_longest_literal_outside_classes() {
        for (glob, needle) in [
            ("*.[jp][pn]g", "."),
            ("*[0-9]*", ""),
            ("holiday*[0-9].jp?", "holiday"),
            ("a*[abcdefgh]*report", "report"),
            ("[ab]", ""),
            ("ab]cd*e", "ab]cd"),
        ] {
            assert_eq!(glob_literal(glob), needle, "{glob}");
        }
    }

    fn marks(name: &str, text: &str, mode: MatchMode) -> Option<Vec<(u32, u32)>> {
        NameMatcher::new(text, mode)
            .unwrap()
            .locate(name, &mut Scratch::default())
            .map(|(_, ranges)| ranges)
    }

    #[test]
    fn highlight_marks_every_place_the_literal_part_is_found() {
        let sub = MatchMode::Substring;
        let glob = MatchMode::Glob;
        assert_eq!(marks("My Thesis_final.pdf", "thesis", sub), Some(vec![(3, 6)]));
        assert_eq!(
            marks("Thesis notes thesis", "THESIS", sub),
            Some(vec![(0, 6), (13, 6)])
        );
        assert_eq!(marks("aaaa", "aa", sub), Some(vec![(0, 4)]));
        assert_eq!(marks("thesis_final.pdf", "thesis*", glob), Some(vec![(0, 6)]));
        assert_eq!(marks("IMG_2026.raw", "*.raw", glob), Some(vec![(8, 4)]));
        assert_eq!(marks("a_long_name.txt", "a*long?*", glob), Some(vec![(2, 4)]));
        assert_eq!(marks("abc", "", sub), Some(vec![]));
        assert_eq!(marks("abc", "*", glob), Some(vec![]));
        assert_eq!(marks("abc", "xyz", sub), None);
        assert_eq!(marks("abc.txt", "*.pdf", glob), None);
        assert_eq!(
            marks("\u{1f600} Caf\u{e9}.txt", "cafe", sub),
            Some(vec![(3, 4)]),
            "ranges count UTF-16 units, as QML strings do"
        );
    }

    fn rank(name: &str, text: &str, mode: MatchMode) -> Option<Relevance> {
        NameMatcher::new(text, mode)
            .unwrap()
            .relevance(name.as_bytes(), &mut Scratch::default())
    }

    #[test]
    fn the_better_match_ranks_first_and_among_equals_the_shorter_name() {
        for mode in [MatchMode::Fuzzy, MatchMode::Substring] {
            let best_first = [
                "report",
                "report.pdf",
                "Report final.pdf",
                "an annual report.pdf",
                "annualReport.pdf",
                "myreport.pdf",
            ];
            let ranks: Vec<Relevance> = best_first
                .iter()
                .map(|name| rank(name, "report", mode).unwrap())
                .collect();
            assert!(
                ranks.windows(2).all(|pair| pair[0] < pair[1]),
                "{mode:?}: {ranks:?}"
            );
            assert!(
                rank("report with a much longer name.pdf", "report", mode) < rank("a report", "report", mode),
                "the score counts before the length"
            );
            assert_eq!(rank("notes.txt", "report", mode), None);
        }
        assert_eq!(
            rank("r\u{e9}port", "report", MatchMode::Fuzzy),
            rank("report", "report", MatchMode::Fuzzy),
            "length counts letters, not bytes"
        );
        assert!(
            rank("r\u{e9}port", "report", MatchMode::Fuzzy) < rank("reports", "report", MatchMode::Fuzzy)
        );
    }

    #[test]
    fn without_text_and_with_a_pattern_all_matches_rank_alike() {
        for (text, mode) in [
            ("", MatchMode::Fuzzy),
            ("", MatchMode::Substring),
            ("*.pdf", MatchMode::Glob),
        ] {
            assert_eq!(
                rank("a.pdf", text, mode),
                rank("a much longer name.pdf", text, mode),
                "{text:?}"
            );
            assert_eq!(rank("a.pdf", text, mode).map(|r| r.score.0), Some(0), "{text:?}");
        }
        assert_eq!(rank("a.pdf", "", MatchMode::Fuzzy), Some(Relevance::default()));
        assert_eq!(
            rank("A.PDF", "*.pdf", MatchMode::Glob),
            Some(Relevance::default())
        );
        assert_eq!(rank("a.txt", "*.pdf", MatchMode::Glob), None);
    }

    #[test]
    fn a_located_name_ranks_as_it_does_unlocated() {
        let mut scratch = Scratch::default();
        let mut ranked = 0;
        for (text, mode) in [
            ("report", MatchMode::Fuzzy),
            ("an rep", MatchMode::Fuzzy),
            ("'port' | ^an", MatchMode::Fuzzy),
            ("report", MatchMode::Substring),
            ("*rep*", MatchMode::Glob),
            ("", MatchMode::Fuzzy),
        ] {
            let names = NameMatcher::new(text, mode).unwrap();
            for name in [
                "report",
                "Annual R\u{e9}port.pdf",
                "a port",
                "\u{1f600} annual report",
                "notes",
            ] {
                let plain = names.relevance(name.as_bytes(), &mut scratch);
                let located = names.locate(name, &mut scratch).map(|(relevance, _)| relevance);
                assert_eq!(plain, located, "{text:?} on {name:?}");
                ranked += usize::from(plain.is_some());
            }
        }
        assert!(ranked >= 15, "{ranked}");
    }

    #[test]
    fn fuzzy_marks_come_from_the_matched_letters() {
        assert_eq!(
            marks("Annual - Report 2025.pdf", "anrep", MatchMode::Fuzzy),
            Some(vec![(0, 2), (9, 3)])
        );
        assert_eq!(
            marks("report report", "report", MatchMode::Fuzzy),
            Some(vec![(0, 6)])
        );
        assert_eq!(marks("notes", "report", MatchMode::Fuzzy), None);
    }

    #[test]
    fn the_part_asked_of_an_index_is_text_every_match_holds() {
        let literal = |text: &str, mode| NameMatcher::new(text, mode).unwrap().literal().to_owned();
        assert_eq!(literal("annual report", MatchMode::Substring), "annual report");
        assert_eq!(literal("annual report", MatchMode::Fuzzy), "");
        assert_eq!(literal("annual 'report", MatchMode::Fuzzy), "report");
        assert_eq!(literal("holiday*.jp?", MatchMode::Glob), "holiday");
    }

    #[test]
    fn a_server_is_asked_for_the_longest_word_of_a_fuzzy_search() {
        let asked = |text: &str, mode| {
            NameMatcher::new(text, mode)
                .unwrap()
                .asked_of_servers()
                .to_owned()
        };
        assert_eq!(asked("annual report", MatchMode::Substring), "annual report");
        assert_eq!(asked("rep annual 'an", MatchMode::Fuzzy), "annual");
        assert_eq!(asked("!annual", MatchMode::Fuzzy), "");
        assert_eq!(asked("holiday*.jp?", MatchMode::Glob), "holiday");
    }

    use crate::provider::memory::MemoryProvider;
    use crate::provider::StaticResolver;
    use std::time::Duration;

    fn fixture() -> (MemoryProvider, StaticResolver) {
        let m = MemoryProvider::default();
        let res = StaticResolver::default().with("l", Arc::new(m.clone()));
        (m, res)
    }

    fn at(s: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(s)
    }

    async fn run(
        res: &StaticResolver,
        root: &str,
        query: &SearchQuery,
        depth: Option<u32>,
    ) -> (Vec<Vec<SearchHit>>, SearchSummary) {
        run_with(res, root, query, depth, Arc::new(AtomicBool::new(false)), None).await
    }

    async fn run_with(
        res: &StaticResolver,
        root: &str,
        query: &SearchQuery,
        depth: Option<u32>,
        cancel: Arc<AtomicBool>,
        walker: Option<Arc<dyn TreeWalker>>,
    ) -> (Vec<Vec<SearchHit>>, SearchSummary) {
        let (tx, mut rx) = mpsc::channel(64);
        let uri = Uri::parse(&format!("lautta://l/{root}")).unwrap();
        let mut options = SearchOptions::new(depth, cancel);
        options.walker = walker;
        let summary = search(res, uri, query, options, &filter_type, tx).await.unwrap();
        let mut batches = Vec::new();
        while let Some(b) = rx.recv().await {
            batches.push(b);
        }
        (batches, summary)
    }

    fn names(batches: &[Vec<SearchHit>]) -> Vec<String> {
        let mut v: Vec<String> = batches.iter().flatten().map(|h| h.uri.path.display()).collect();
        v.sort();
        v
    }

    fn q(text: &str) -> SearchQuery {
        SearchQuery {
            text: text.to_owned(),
            ..SearchQuery::default()
        }
    }

    #[tokio::test]
    async fn substring_is_case_insensitive_and_results_group_by_folder() {
        let (m, res) = fixture();
        m.add_file("Report.pdf", b"x", 0);
        m.add_file("a/report-2.txt", b"x", 0);
        m.add_file("a/b/REPORT.md", b"x", 0);
        m.add_file("a/other", b"x", 0);
        let (batches, summary) = run(&res, "", &q("report"), None).await;
        assert_eq!(names(&batches), ["Report.pdf", "a/b/REPORT.md", "a/report-2.txt"]);
        assert_eq!(batches.len(), 3, "one batch per folder with hits");
        for batch in &batches {
            let folders: HashSet<_> = batch.iter().map(|h| h.folder_uri.clone()).collect();
            assert_eq!(folders.len(), 1);
        }
        assert_eq!(summary.hits, 3);
        assert_eq!(summary.folders, 3);
        assert!(!summary.canceled);
    }

    #[tokio::test]
    async fn glob_matches_the_whole_name() {
        let (m, res) = fixture();
        m.add_file("a.jpg", b"x", 0);
        m.add_file("a.jpg.bak", b"x", 0);
        m.add_file("d/B.JPG", b"x", 0);
        let query = SearchQuery {
            text: "*.jpg".into(),
            mode: MatchMode::Glob,
            ..SearchQuery::default()
        };
        let (batches, _) = run(&res, "", &query, None).await;
        assert_eq!(names(&batches), ["a.jpg", "d/B.JPG"]);
        let bad = SearchQuery {
            text: "[".into(),
            mode: MatchMode::Glob,
            ..SearchQuery::default()
        };
        let (tx, _rx) = mpsc::channel(1);
        let err = search(
            &res,
            Uri::root("l"),
            &bad,
            SearchOptions::new(None, Arc::new(AtomicBool::new(false))),
            &filter_type,
            tx,
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidArgument);
    }

    #[tokio::test]
    async fn empty_text_with_filters_lists_everything_that_passes() {
        let (m, res) = fixture();
        m.add_file("small", b"1", 0);
        m.add_file("big", &[0u8; 100], 0);
        m.add_file("d/mid", &[0u8; 50], 0);
        let query = SearchQuery {
            min_size: Some(50),
            max_size: Some(100),
            ..SearchQuery::default()
        };
        let (batches, _) = run(&res, "", &query, None).await;
        assert_eq!(names(&batches), ["big", "d/mid"]);
        let query = SearchQuery {
            min_size: Some(51),
            ..SearchQuery::default()
        };
        let (batches, _) = run(&res, "", &query, None).await;
        assert_eq!(names(&batches), ["big"]);
    }

    #[tokio::test]
    async fn date_filters_are_inclusive() {
        let (m, res) = fixture();
        m.add_file("old", b"x", 1_000_000);
        m.add_file("mid", b"x", 2_000_000);
        m.add_file("new", b"x", 3_000_000);
        let query = SearchQuery {
            modified_after: Some(at(2_000)),
            modified_before: Some(at(3_000)),
            ..SearchQuery::default()
        };
        let (batches, _) = run(&res, "", &query, None).await;
        assert_eq!(names(&batches), ["mid", "new"]);
    }

    #[tokio::test]
    async fn date_filters_exclude_entries_without_a_date() {
        let (_m, res) = fixture();
        let walker: Arc<dyn TreeWalker> = Arc::new(FixedWalker);
        let query = SearchQuery {
            modified_after: Some(at(1)),
            ..SearchQuery::default()
        };
        let (batches, _) = run_with(
            &res,
            "",
            &query,
            Some(8),
            Arc::new(AtomicBool::new(false)),
            Some(walker),
        )
        .await;
        assert_eq!(names(&batches), ["dated"]);
    }

    #[tokio::test]
    async fn type_filter_uses_the_classifier() {
        let (m, res) = fixture();
        m.add_file("a.png", b"x", 0);
        m.add_file("b.txt", b"x", 0);
        m.add_file("c.zip", b"x", 0);
        m.add_dir("pics");
        let query = SearchQuery {
            types: ["image".to_owned(), "folder".to_owned()].into_iter().collect(),
            ..SearchQuery::default()
        };
        let (batches, _) = run(&res, "", &query, None).await;
        assert_eq!(names(&batches), ["a.png", "pics"]);
    }

    #[test]
    fn a_type_filter_finds_every_file_lautta_shows_as_that_type() {
        for (names, filter) in [
            ("a.jpg a.HEIC a.tif a.dng", "image"),
            ("a.mkv a.m4v a.mpg a.wmv a.mts", "video"),
            ("a.mp3 a.wma", "audio"),
            ("a.pdf a.odt a.xlsx a.odp a.epub a.rtf", "document"),
            ("x.TAR a.tgz", "archive"),
            ("a.txt a.md a.csv a.json a.py", "text"),
            ("noext a.xyz", "other"),
        ] {
            for name in names.split(' ') {
                assert_eq!(
                    filter_type(&Entry::new(name.as_bytes(), Kind::File)),
                    filter,
                    "{name}"
                );
            }
        }
        assert_eq!(filter_type(&Entry::new(b"a.jpg", Kind::Dir)), "folder");
    }

    #[tokio::test]
    async fn hidden_entries_and_folders_need_include_hidden() {
        let (m, res) = fixture();
        m.add_file(".secret", b"x", 0);
        m.add_file(".git/config-note", b"x", 0);
        m.add_file("note", b"x", 0);
        let (batches, _) = run(&res, "", &q("o"), None).await;
        assert_eq!(names(&batches), ["note"]);
        let query = SearchQuery {
            text: "o".into(),
            include_hidden: true,
            ..SearchQuery::default()
        };
        let (batches, _) = run(&res, "", &query, None).await;
        assert_eq!(names(&batches), [".git/config-note", "note"]);
    }

    #[tokio::test]
    async fn depth_limit_counts_folder_levels_below_the_root() {
        let (m, res) = fixture();
        m.add_file("hit0", b"x", 0);
        m.add_file("a/hit1", b"x", 0);
        m.add_file("a/b/hit2", b"x", 0);
        m.add_file("a/b/c/hit3", b"x", 0);
        for (limit, expect) in [
            (Some(0), vec!["hit0"]),
            (Some(1), vec!["a/hit1", "hit0"]),
            (Some(2), vec!["a/b/hit2", "a/hit1", "hit0"]),
            (None, vec!["a/b/c/hit3", "a/b/hit2", "a/hit1", "hit0"]),
        ] {
            let (batches, _) = run(&res, "", &q("hit"), limit).await;
            assert_eq!(names(&batches), expect, "limit {limit:?}");
        }
    }

    #[tokio::test]
    async fn searches_below_a_sub_root_only() {
        let (m, res) = fixture();
        m.add_file("a/hit", b"x", 0);
        m.add_file("b/hit", b"x", 0);
        let (batches, _) = run(&res, "a", &q("hit"), None).await;
        assert_eq!(names(&batches), ["a/hit"]);
    }

    #[tokio::test]
    async fn symlinked_folders_are_not_followed() {
        let (m, res) = fixture();
        m.add_file("real/hit", b"x", 0);
        m.add_symlink("loop", "/");
        m.add_symlink("alias", "real");
        let (batches, summary) = run(&res, "", &q("hit"), None).await;
        assert_eq!(names(&batches), ["real/hit"]);
        assert_eq!(summary.folders, 2);
    }

    #[tokio::test]
    async fn unreadable_subfolders_are_counted_not_fatal_but_a_bad_root_is() {
        let (m, res) = fixture();
        m.add_file("ok/hit", b"x", 0);
        m.add_file("bad/hit", b"x", 0);
        m.fail_next("list", "bad", Error::kind(ErrorKind::PermissionDenied));
        let (batches, summary) = run(&res, "", &q("hit"), None).await;
        assert_eq!(names(&batches), ["ok/hit"]);
        assert_eq!(summary.errors, 1);
        m.fail_next("list", "", Error::kind(ErrorKind::ConnectionLost));
        let (tx, _rx) = mpsc::channel(1);
        let err = search(
            &res,
            Uri::root("l"),
            &q("x"),
            SearchOptions::new(None, Arc::new(AtomicBool::new(false))),
            &filter_type,
            tx,
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
    }

    #[tokio::test]
    async fn cancel_flag_stops_the_walk_without_error() {
        let (m, res) = fixture();
        m.add_file("a/hit", b"x", 0);
        let cancel = Arc::new(AtomicBool::new(true));
        let (batches, summary) = run_with(&res, "", &q("hit"), None, cancel, None).await;
        assert!(batches.is_empty());
        assert!(summary.canceled);
    }

    #[tokio::test]
    async fn dropping_the_receiver_cancels() {
        let (m, res) = fixture();
        for i in 0..20 {
            m.add_file(&format!("d{i}/hit"), b"x", 0);
        }
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let summary = search(
            &res,
            Uri::root("l"),
            &q("hit"),
            SearchOptions::new(None, Arc::new(AtomicBool::new(false))),
            &filter_type,
            tx,
        )
        .await
        .unwrap();
        assert!(summary.canceled);
        assert!(summary.folders < 21);
    }

    #[tokio::test]
    async fn each_folder_is_listed_exactly_once() {
        let (m, res) = fixture();
        for i in 0..10 {
            m.add_file(&format!("d{i}/hit"), b"x", 0);
        }
        let (batches, summary) = run(&res, "", &q("hit"), None).await;
        assert_eq!(batches.len(), 10);
        assert_eq!(summary.folders, 11);
        let lists = m.calls().iter().filter(|c| c.starts_with("list")).count();
        assert_eq!(lists, 11);
        assert!(m.lanes().iter().all(|l| *l == Lane::Interactive));
    }

    struct FixedWalker;

    #[async_trait]
    impl TreeWalker for FixedWalker {
        async fn walk(
            &self,
            root: &Uri,
            opts: &WalkOptions,
            out: mpsc::Sender<FolderListing>,
        ) -> Result<WalkStats> {
            assert_eq!(opts.depth_limit, Some(8));
            let mut dated = Entry::new(b"dated", Kind::File);
            dated.modified = Some(at(5_000));
            let entries = vec![
                Entry::new(b"server-hit", Kind::File),
                Entry::new(b"miss", Kind::File),
                dated,
            ];
            out.send(FolderListing {
                folder: root.clone(),
                entries,
            })
            .await
            .ok();
            Ok(WalkStats {
                folders: 1,
                errors: 0,
            })
        }
    }

    #[tokio::test]
    async fn a_provider_walker_replaces_generic_listing() {
        let (m, res) = fixture();
        m.add_file("local-hit", b"x", 0);
        let walker: Arc<dyn TreeWalker> = Arc::new(FixedWalker);
        let (batches, summary) = run_with(
            &res,
            "",
            &q("hit"),
            Some(8),
            Arc::new(AtomicBool::new(false)),
            Some(walker),
        )
        .await;
        assert_eq!(names(&batches), ["server-hit"]);
        assert_eq!(summary.folders, 1);
        assert!(m.calls().is_empty());
    }

    #[test]
    fn recent_searches_are_per_location_capped_deduped_and_clearable() {
        let rs = RecentSearches::new(Db::open_in_memory().unwrap());
        for i in 0..12 {
            rs.add_at("nas", &format!("q{i}"), i).unwrap();
        }
        rs.add_at("nas", "  q5 ", 100).unwrap();
        rs.add_at("nas", "   ", 101).unwrap();
        rs.add_at("sd", "other", 1).unwrap();
        let list = rs.list("nas").unwrap();
        assert_eq!(list.len(), RECENT_SEARCHES_PER_LOCATION);
        assert_eq!(&list[..3], ["q5", "q11", "q10"]);
        assert!(!list.contains(&"q0".to_owned()) && !list.contains(&"q1".to_owned()));
        assert_eq!(rs.list("sd").unwrap(), ["other"]);
        assert_eq!(rs.clear("nas").unwrap(), 10);
        assert!(rs.list("nas").unwrap().is_empty());
        assert_eq!(rs.list("sd").unwrap().len(), 1);
    }

    #[test]
    fn a_remembered_search_is_listed() {
        let rs = RecentSearches::new(Db::open_in_memory().unwrap());
        rs.remember("nas", "report").unwrap();
        assert_eq!(rs.list("nas").unwrap(), ["report"]);
    }

    #[tokio::test]
    async fn a_walk_canceled_before_it_starts_lists_nothing() {
        let (m, res) = fixture();
        m.add_file("a/x.txt", b"", 0);
        let opts = WalkOptions {
            depth_limit: None,
            include_hidden: false,
            cancel: Arc::new(AtomicBool::new(true)),
        };
        let (tx, _rx) = mpsc::channel(8);
        let root = Uri::parse("lautta://l/").unwrap();
        let stats = ListWalker::new(&res).walk(&root, &opts, tx).await.unwrap();
        assert_eq!(stats, WalkStats::default());
        assert!(m.calls().is_empty(), "{:?}", m.calls());
    }

    #[test]
    fn a_remembered_search_replaces_the_latest_one_it_grew_from() {
        let rs = RecentSearches::new(Db::open_in_memory().unwrap());
        rs.remember_at("nas", "tes", 1).unwrap();
        rs.remember_at("nas", "test", 2).unwrap();
        assert_eq!(rs.list("nas").unwrap(), ["test"]);
        rs.remember_at("nas", "Report", 3).unwrap();
        rs.remember_at("nas", "report 2026", 4).unwrap();
        assert_eq!(
            rs.list("nas").unwrap(),
            ["report 2026", "test"],
            "case does not matter"
        );
        rs.remember_at("nas", "test again", 5).unwrap();
        assert_eq!(
            rs.list("nas").unwrap(),
            ["test again", "report 2026", "test"],
            "only the latest search is replaced"
        );
        rs.remember_at("nas", "test", 6).unwrap();
        assert_eq!(
            rs.list("nas").unwrap(),
            ["test", "test again", "report 2026"],
            "a shorter search replaces nothing"
        );
        rs.remember_at("nas", " test ", 7).unwrap();
        rs.remember_at("nas", "  ", 8).unwrap();
        assert_eq!(
            rs.list("nas").unwrap().len(),
            3,
            "the same search again moves up, blanks are skipped"
        );
        rs.remember_at("sd", "testing", 9).unwrap();
        assert_eq!(rs.list("nas").unwrap()[0], "test", "other places keep theirs");
    }
}
