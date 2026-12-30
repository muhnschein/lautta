// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::error::{Error, ErrorKind, Result};
use crate::org::recents::RecentKind;
use crate::panics::catch;
use crate::pdf_pages::{thumb_width, PageThumbs};
use crate::provider::{read_all, Lane, ReadHandle};
use crate::uri::Uri;
use lautta_pdf::{PdfDocument, RenderedPage, MAX_PDF_BYTES};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

pub use lautta_pdf::{Link, LinkTarget, OutlineItem, PageRect, PageSize, PdfError, TextHit};

const PAGE_RENDERS: usize = 2;
pub const MAX_SEARCH_HITS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfFailure {
    File(Error),
    Pdf(PdfError),
}

impl From<Error> for PdfFailure {
    fn from(e: Error) -> Self {
        Self::File(e)
    }
}

impl From<PdfError> for PdfFailure {
    fn from(e: PdfError) -> Self {
        Self::Pdf(e)
    }
}

#[must_use]
pub fn pdf_error_name(e: PdfError) -> &'static str {
    match e {
        PdfError::Invalid => "invalid",
        PdfError::Encrypted => "encrypted",
        PdfError::Empty => "empty",
        PdfError::NoSuchPage => "noSuchPage",
        PdfError::TooLarge => "tooLarge",
    }
}

#[derive(Debug, Clone)]
pub struct OpenedPdf {
    pub pages: Vec<PageSize>,
    pub size: Option<u64>,
    pub last_page: Option<usize>,
    pub outline: Vec<OutlineItem>,
    pub hold: Arc<PdfHold>,
}

#[derive(Debug)]
pub struct PdfHold {
    uri: Uri,
    doc: Arc<PdfDocument>,
}

impl Drop for PdfHold {
    fn drop(&mut self) {
        documents().retain(|(u, d, _)| !(u == &self.uri && Arc::ptr_eq(d, &self.doc)));
    }
}

type Kept = Vec<(Uri, Arc<PdfDocument>, Arc<str>)>;

static DOCUMENTS: OnceLock<Mutex<Kept>> = OnceLock::new();

fn documents() -> MutexGuard<'static, Kept> {
    let m = DOCUMENTS.get_or_init(Mutex::default);
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn keep(uri: &Uri, doc: &Arc<PdfDocument>, version: &str) -> PdfHold {
    documents().insert(0, (uri.clone(), Arc::clone(doc), Arc::from(version)));
    PdfHold {
        uri: uri.clone(),
        doc: Arc::clone(doc),
    }
}

fn kept_version(uri: &Uri) -> Option<(Arc<PdfDocument>, Arc<str>)> {
    documents()
        .iter()
        .find(|(u, ..)| u == uri)
        .map(|(_, d, v)| (Arc::clone(d), Arc::clone(v)))
}

fn page_gate() -> Arc<Semaphore> {
    static GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    Arc::clone(GATE.get_or_init(|| Arc::new(Semaphore::new(PAGE_RENDERS))))
}

fn page_thumbs() -> &'static PageThumbs {
    static THUMBS: OnceLock<PageThumbs> = OnceLock::new();
    THUMBS.get_or_init(PageThumbs::default)
}

fn version_of(uri: &Uri, entry: &crate::entry::Entry) -> String {
    let modified = entry
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    format!("{uri}|{:?}|{modified:?}", entry.size)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageHits {
    pub page: usize,
    pub hits: Vec<TextHit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HitArea {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub current: bool,
}

#[derive(Debug, Default)]
pub struct PdfSearchResults {
    pages: BTreeMap<usize, Vec<TextHit>>,
    searched: usize,
    total: usize,
    current: Option<(usize, usize)>,
}

impl PdfSearchResults {
    pub fn add(&mut self, page: PageHits) {
        self.searched = self.searched.saturating_add(1);
        if page.hits.is_empty() {
            return;
        }
        self.total = self.total.saturating_add(page.hits.len());
        self.current.get_or_insert((page.page, 0));
        self.pages.insert(page.page, page.hits);
    }

    #[must_use]
    pub fn searched_pages(&self) -> usize {
        self.searched
    }

    #[must_use]
    pub fn hit_count(&self) -> usize {
        self.total
    }

    #[must_use]
    pub fn current(&self) -> Option<(usize, usize)> {
        let (page, index) = self.current?;
        let before: usize = self.pages.range(..page).map(|(_, h)| h.len()).sum();
        Some((before.saturating_add(index), page))
    }

    #[must_use]
    pub fn areas_on(&self, page: usize) -> Vec<HitArea> {
        let Some(hits) = self.pages.get(&page) else {
            return Vec::new();
        };
        let current = self.current.filter(|(p, _)| *p == page).map(|(_, i)| i);
        hits.iter()
            .enumerate()
            .flat_map(|(i, hit)| {
                hit.areas.iter().map(move |a| HitArea {
                    x: a.x,
                    y: a.y,
                    width: a.width,
                    height: a.height,
                    current: current == Some(i),
                })
            })
            .collect()
    }

    pub fn step(&mut self, forward: bool) {
        if let Some((page, index)) = self.current {
            self.current = if forward {
                self.after(page, index)
            } else {
                self.before(page, index)
            };
        }
    }

    fn after(&self, page: usize, index: usize) -> Option<(usize, usize)> {
        if self
            .pages
            .get(&page)
            .is_some_and(|h| index.saturating_add(1) < h.len())
        {
            return Some((page, index.saturating_add(1)));
        }
        let mut later = self.pages.range(page.saturating_add(1)..);
        let (next, _) = later.next().or_else(|| self.pages.iter().next())?;
        Some((*next, 0))
    }

    fn before(&self, page: usize, index: usize) -> Option<(usize, usize)> {
        if index > 0 {
            return Some((page, index.saturating_sub(1)));
        }
        let mut earlier = self.pages.range(..page);
        let (prev, hits) = earlier.next_back().or_else(|| self.pages.iter().next_back())?;
        Some((*prev, hits.len().saturating_sub(1)))
    }
}

fn search_pages(
    doc: &PdfDocument,
    query: &str,
    from: usize,
    limit: usize,
    cancel: &AtomicBool,
    mut send: impl FnMut(PageHits) -> bool,
) {
    let count = doc.page_count();
    let mut left = limit;
    for page in (0..count).map(|k| {
        from.checked_rem(count)
            .unwrap_or(0)
            .saturating_add(k)
            .checked_rem(count)
            .unwrap_or(0)
    }) {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let mut hits = doc.search_page(page, query).unwrap_or_default();
        hits.truncate(left);
        left = left.saturating_sub(hits.len());
        if !send(PageHits { page, hits }) || left == 0 {
            return;
        }
    }
}

#[must_use]
pub fn parse_page_id(id: &str) -> Option<(Uri, usize)> {
    let (uri_part, query) = id.rsplit_once('?')?;
    let page = query.strip_prefix("page=")?.parse().ok()?;
    Some((crate::app_viewers::parse_image_uri(uri_part)?, page))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))
}

fn caught<T>(work: impl FnOnce() -> std::result::Result<T, PdfError>) -> std::result::Result<T, PdfError> {
    catch(work).unwrap_or(Err(PdfError::Invalid))
}

async fn run_on<T: Send + 'static>(
    doc: Arc<PdfDocument>,
    work: impl FnOnce(&PdfDocument) -> std::result::Result<T, PdfError> + Send + 'static,
) -> std::result::Result<T, PdfFailure> {
    Ok(blocking(move || caught(|| work(&doc))).await??)
}

struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

async fn run_holding<T: Send + 'static>(
    turn: OwnedSemaphorePermit,
    doc: Arc<PdfDocument>,
    work: impl FnOnce(&PdfDocument) -> std::result::Result<T, PdfError> + Send + 'static,
) -> std::result::Result<T, PdfFailure> {
    let gone = Arc::new(AtomicBool::new(false));
    let _asker = Dropped(Arc::clone(&gone));
    let done = blocking(move || {
        let _turn = turn;
        (!gone.load(Ordering::Relaxed)).then(|| caught(|| work(&doc)))
    })
    .await?;
    Ok(done.ok_or_else(|| Error::kind(ErrorKind::Canceled))??)
}

async fn turn(gate: Arc<Semaphore>) -> Result<OwnedSemaphorePermit> {
    gate.acquire_owned()
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))
}

async fn read_pdf(handle: &dyn ReadHandle, max: u64) -> std::result::Result<Vec<u8>, PdfFailure> {
    let bytes = read_all(handle, max.saturating_add(1)).await?;
    if bytes.len() as u64 > max {
        return Err(PdfError::TooLarge.into());
    }
    Ok(bytes)
}

impl Core {
    pub async fn open_pdf(
        &self,
        uri: &Uri,
        password: Option<&str>,
    ) -> std::result::Result<OpenedPdf, PdfFailure> {
        let provider = self.provider(&uri.location)?;
        let entry = provider.stat(&uri.path, true, Lane::Interactive).await?;
        if entry.is_dir() {
            return Err(Error::kind(ErrorKind::IsADirectory).into());
        }
        if entry.size.is_some_and(|s| s > MAX_PDF_BYTES) {
            return Err(PdfError::TooLarge.into());
        }
        let handle = provider.open_read(&uri.path, Lane::Interactive).await?;
        let bytes = read_pdf(handle.as_ref(), MAX_PDF_BYTES).await?;
        let password = password.map(str::to_owned);
        let (doc, outline) = blocking(move || {
            let parse = || {
                match password {
                    Some(password) => PdfDocument::open_with_password(bytes, &password),
                    None => PdfDocument::open(bytes),
                }
                .map(|d| {
                    let outline = d.outline();
                    (Arc::new(d), outline)
                })
            };
            caught(parse)
        })
        .await??;
        let hold = Arc::new(keep(uri, &doc, &version_of(uri, &entry)));
        self.note_viewed(uri, RecentKind::Previewed);
        let last_page = self
            .recents
            .page(uri)
            .unwrap_or_else(|e| {
                log::debug!("reading position not read: {e}");
                None
            })
            .and_then(|p| usize::try_from(p).ok())
            .filter(|p| *p < doc.page_count());
        Ok(OpenedPdf {
            pages: doc.page_sizes().to_vec(),
            size: entry.size,
            last_page,
            outline,
            hold,
        })
    }

    pub fn remember_pdf_page(&self, uri: &Uri, page: usize) {
        if self
            .provider(&uri.location)
            .is_ok_and(|p| p.opened_with_password())
        {
            return;
        }
        let page = u32::try_from(page).unwrap_or(u32::MAX);
        if let Err(e) = self.recents.set_page(uri, page) {
            log::debug!("reading position not saved: {e}");
        }
    }

    pub async fn pdf_page(
        &self,
        uri: &Uri,
        page: usize,
        width: u32,
    ) -> std::result::Result<RenderedPage, PdfFailure> {
        let turn = turn(page_gate()).await?;
        run_holding(turn, pdf_document_version(uri)?.0, move |d| d.render(page, width)).await
    }

    pub async fn pdf_page_thumb(
        &self,
        uri: &Uri,
        page: usize,
        width: u32,
    ) -> std::result::Result<Arc<RenderedPage>, PdfFailure> {
        let (width, version) = {
            let (doc, version) = pdf_document_version(uri)?;
            let size = *doc.page_sizes().get(page).ok_or(PdfError::NoSuchPage)?;
            (thumb_width(size, width), version)
        };
        let uri = uri.clone();
        page_thumbs()
            .make(version, page, width, move |turn| async move {
                let (doc, _) = pdf_document_version(&uri)?;
                run_holding(turn, doc, move |d| d.render(page, width)).await
            })
            .await
    }

    pub async fn search_pdf(
        &self,
        uri: &Uri,
        query: &str,
        from: usize,
        cancel: Arc<AtomicBool>,
        out: mpsc::Sender<PageHits>,
    ) -> std::result::Result<(), PdfFailure> {
        if query.trim().is_empty() {
            return Ok(());
        }
        let query = query.to_owned();
        self.on_document(uri, move |doc| {
            search_pages(doc, &query, from, MAX_SEARCH_HITS, &cancel, |p| {
                out.blocking_send(p).is_ok()
            });
            Ok(())
        })
        .await
    }

    pub async fn pdf_links(&self, uri: &Uri, page: usize) -> std::result::Result<Vec<Link>, PdfFailure> {
        self.on_document(uri, move |doc| doc.links(page)).await
    }

    async fn on_document<T: Send + 'static>(
        &self,
        uri: &Uri,
        work: impl FnOnce(&PdfDocument) -> std::result::Result<T, PdfError> + Send + 'static,
    ) -> std::result::Result<T, PdfFailure> {
        run_on(pdf_document_version(uri)?.0, work).await
    }
}

fn pdf_document_version(uri: &Uri) -> std::result::Result<(Arc<PdfDocument>, Arc<str>), PdfFailure> {
    kept_version(uri).ok_or_else(|| PdfFailure::File(Error::kind(ErrorKind::Canceled)))
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::float_cmp)]
mod tests {
    use super::{
        caught, keep, kept_version, page_gate, parse_page_id, pdf_error_name, read_pdf, run_holding, run_on,
        search_pages, HitArea, PageHits, PageRect, PdfDocument, PdfError, PdfFailure, PdfSearchResults,
        TextHit, PAGE_RENDERS,
    };
    use crate::error::Result as FileResult;
    use crate::provider::ReadHandle;
    use crate::uri::Uri;
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn kept(uri: &Uri) -> Option<Arc<PdfDocument>> {
        kept_version(uri).map(|(d, _)| d)
    }

    static KEPT_LIST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn parse(width: u32) -> Arc<PdfDocument> {
        use lautta_pdf::sample::{build, page};
        Arc::new(PdfDocument::open(build(&[page(width, 10, "")])).unwrap())
    }

    #[test]
    fn page_ids_parse() {
        let (u, p) = parse_page_id("lautta://nv-a/d/a%20b.pdf?page=3").unwrap();
        assert_eq!(u.to_string(), "lautta://nv-a/d/a%20b.pdf");
        assert_eq!(p, 3);
        let (u, p) = parse_page_id("lautta%3A%2F%2Fnv-a%2Fx.pdf?page=0").unwrap();
        assert_eq!((u.to_string().as_str(), p), ("lautta://nv-a/x.pdf", 0));
        assert!(parse_page_id("lautta://nv-a/x.pdf").is_none());
        assert!(parse_page_id("lautta://nv-a/x.pdf?size=3").is_none());
        assert!(parse_page_id("lautta://nv-a/x.pdf?page=-1").is_none());
        assert!(parse_page_id("nonsense?page=1").is_none());
    }

    #[test]
    fn problems_have_stable_names() {
        for (e, name) in [
            (PdfError::Invalid, "invalid"),
            (PdfError::Encrypted, "encrypted"),
            (PdfError::Empty, "empty"),
            (PdfError::NoSuchPage, "noSuchPage"),
            (PdfError::TooLarge, "tooLarge"),
        ] {
            assert_eq!(pdf_error_name(e), name);
        }
    }

    fn hit(xs: &[f32]) -> TextHit {
        TextHit {
            areas: xs
                .iter()
                .map(|&x| PageRect {
                    x,
                    y: 0.5,
                    width: 0.1,
                    height: 0.2,
                })
                .collect(),
        }
    }

    fn page_hits(page: usize, xs: &[f32]) -> PageHits {
        PageHits {
            page,
            hits: xs.iter().map(|x| hit(&[*x])).collect(),
        }
    }

    fn results() -> PdfSearchResults {
        let mut r = PdfSearchResults::default();
        r.add(page_hits(2, &[0.1, 0.2]));
        r.add(page_hits(3, &[]));
        r.add(page_hits(0, &[0.3]));
        r.add(page_hits(1, &[]));
        r
    }

    fn current_xs(r: &PdfSearchResults, page: usize) -> Vec<f32> {
        r.areas_on(page)
            .iter()
            .filter(|a| a.current)
            .map(|a| a.x)
            .collect()
    }

    #[test]
    fn results_count_pages_and_hits() {
        let r = results();
        assert_eq!((r.searched_pages(), r.hit_count()), (4, 3));
        assert_eq!(PdfSearchResults::default().current(), None);
    }

    #[test]
    fn the_first_hit_to_arrive_is_current_and_numbered_in_page_order() {
        let mut r = results();
        assert_eq!(r.current(), Some((1, 2)), "page 0's hit comes first");
        r.add(page_hits(5, &[0.9]));
        assert_eq!(r.current(), Some((1, 2)), "a later hit changes nothing");
        assert_eq!(current_xs(&r, 2), [0.1]);
        assert!(current_xs(&r, 0).is_empty());
    }

    #[test]
    fn stepping_goes_round() {
        let mut r = results();
        let mut seen = Vec::new();
        for _ in 0..4 {
            r.step(true);
            seen.push(r.current().unwrap());
        }
        assert_eq!(seen, [(2, 2), (0, 0), (1, 2), (2, 2)]);
        seen.clear();
        for _ in 0..4 {
            r.step(false);
            seen.push(r.current().unwrap());
        }
        assert_eq!(seen, [(1, 2), (0, 0), (2, 2), (1, 2)]);
        let mut none = PdfSearchResults::default();
        none.step(true);
        none.step(false);
        assert_eq!(none.current(), None);
    }

    #[test]
    fn stepping_crosses_pages_at_both_ends_of_a_page() {
        let mut r = PdfSearchResults::default();
        r.add(page_hits(1, &[0.1, 0.2, 0.3]));
        r.add(page_hits(4, &[0.4, 0.5]));
        r.add(page_hits(7, &[0.6]));
        for _ in 0..3 {
            r.step(true);
        }
        assert_eq!(current_xs(&r, 4), [0.4], "past the last hit of page 1");
        r.step(false);
        assert_eq!(current_xs(&r, 1), [0.3], "back to the last hit of page 1");
        for _ in 0..3 {
            r.step(true);
        }
        assert_eq!(current_xs(&r, 7), [0.6]);
        r.step(false);
        assert_eq!(current_xs(&r, 4), [0.5], "the last of the page before");
    }

    #[test]
    fn every_area_of_a_hit_is_listed_with_the_current_one_marked() {
        let mut r = PdfSearchResults::default();
        r.add(PageHits {
            page: 0,
            hits: vec![hit(&[0.1, 0.2]), hit(&[0.3])],
        });
        let areas = r.areas_on(0);
        assert_eq!(
            areas[0],
            HitArea {
                x: 0.1,
                y: 0.5,
                width: 0.1,
                height: 0.2,
                current: true
            }
        );
        let flags: Vec<(f32, bool)> = areas.iter().map(|a| (a.x, a.current)).collect();
        assert_eq!(flags, [(0.1, true), (0.2, true), (0.3, false)]);
        r.step(true);
        assert_eq!(current_xs(&r, 0), [0.3]);
        assert!(r.areas_on(1).is_empty());
    }

    fn fruit() -> PdfDocument {
        use lautta_pdf::sample::{build, page, text};
        let shown = |s: &str| page(200, 100, &text(10, 50, s));
        PdfDocument::open(build(&[
            shown("apple and apple"),
            shown("pear"),
            shown("Apple"),
            shown("plum"),
            shown("apple pie"),
        ]))
        .unwrap()
    }

    fn searched(from: usize, limit: usize, listen: usize) -> Vec<(usize, usize)> {
        let mut sent = Vec::new();
        search_pages(&fruit(), "apple", from, limit, &AtomicBool::new(false), |p| {
            sent.push((p.page, p.hits.len()));
            sent.len() < listen
        });
        sent
    }

    #[test]
    fn the_search_starts_at_the_page_being_read_and_goes_round() {
        assert_eq!(searched(0, 100, 99), [(0, 2), (1, 0), (2, 1), (3, 0), (4, 1)]);
        assert_eq!(searched(3, 100, 99), [(3, 0), (4, 1), (0, 2), (1, 0), (2, 1)]);
        assert_eq!(searched(7, 100, 99)[0], (2, 1), "past the end counts round");
        assert_eq!(searched(usize::MAX, 100, 1), [(0, 2)], "without overflowing");
    }

    #[test]
    fn the_search_stops_at_the_limit_or_when_nobody_listens() {
        assert_eq!(searched(0, 3, 99), [(0, 2), (1, 0), (2, 1)]);
        assert_eq!(searched(0, 1, 99), [(0, 1)], "a page's hits are cut");
        assert_eq!(searched(1, 100, 2), [(1, 0), (2, 1)]);
    }

    #[test]
    fn a_cancelled_search_stops_before_the_next_page() {
        let cancel = AtomicBool::new(false);
        let mut sent = Vec::new();
        search_pages(&fruit(), "apple", 0, 100, &cancel, |p| {
            sent.push(p.page);
            cancel.store(true, Ordering::Relaxed);
            true
        });
        assert_eq!(sent, [0]);
    }

    #[test]
    fn a_document_is_kept_while_held_and_the_newest_open_wins() {
        let _turn = KEPT_LIST.blocking_lock();
        let (a, b) = (
            Uri::parse("lautta://kept-test/a.pdf").unwrap(),
            Uri::parse("lautta://kept-test/b.pdf").unwrap(),
        );
        let first = keep(&a, &parse(1), "a1");
        let other = keep(&b, &parse(2), "b2");
        let second = keep(&a, &parse(3), "a3");
        assert_eq!(kept(&a).unwrap().page_sizes()[0].width, 3.0, "the newest open");
        assert_eq!(&*kept_version(&a).unwrap().1, "a3", "the version comes with it");
        drop(second);
        assert_eq!(
            kept(&a).unwrap().page_sizes()[0].width,
            1.0,
            "an older open still held is used again"
        );
        drop(first);
        assert!(kept(&a).is_none(), "nothing held, nothing kept");
        assert!(kept(&b).is_some(), "other documents stay");
        drop(other);
        assert!(kept(&b).is_none());
    }

    #[test]
    fn letting_go_of_an_older_open_leaves_the_newer_one() {
        let _turn = KEPT_LIST.blocking_lock();
        let a = Uri::parse("lautta://kept-test/older.pdf").unwrap();
        let old = keep(&a, &parse(1), "v");
        let newer = parse(2);
        let _new = keep(&a, &newer, "v");
        drop(old);
        assert!(kept(&a).is_some_and(|d| Arc::ptr_eq(&d, &newer)));
    }

    #[test]
    fn a_panic_is_a_pdf_that_cannot_be_read() {
        assert_eq!(
            caught(|| -> Result<u8, PdfError> { panic!("hayro tripped") }),
            Err(PdfError::Invalid)
        );
        assert_eq!(caught(|| Ok(7)), Ok(7));
        assert_eq!(
            caught(|| Err::<u8, _>(PdfError::NoSuchPage)),
            Err(PdfError::NoSuchPage),
            "the work's own error is kept"
        );
    }

    #[tokio::test]
    async fn a_panic_on_a_kept_document_is_an_error_and_the_document_stays() {
        let _turn = KEPT_LIST.lock().await;
        let u = Uri::parse("lautta://forget-test/c.pdf").unwrap();
        let doc = parse(5);
        let _held = keep(&u, &doc, "v");
        let res = run_on(Arc::clone(&doc), |_| -> Result<(), PdfError> {
            panic!("hayro tripped")
        })
        .await;
        assert_eq!(
            res,
            Err(PdfFailure::Pdf(PdfError::Invalid)),
            "what the viewer shows as unreadable"
        );
        assert!(
            kept(&u).is_some_and(|d| Arc::ptr_eq(&d, &doc)),
            "no reopen, no lost password"
        );
        assert_eq!(run_on(Arc::clone(&doc), |d| Ok(d.page_count())).await, Ok(1));
    }

    #[tokio::test]
    #[allow(clippy::significant_drop_tightening)]
    async fn a_dropped_render_keeps_its_turn_until_it_ends() {
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let turn = Arc::clone(&gate).acquire_owned().await.unwrap();
        let (started, has_started) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let render = tokio::spawn(run_holding(turn, parse(1), move |_| {
            started.send(()).ok();
            released.recv().ok();
            Ok(())
        }));
        has_started.await.unwrap();
        render.abort();
        assert!(render.await.unwrap_err().is_cancelled());
        assert_eq!(gate.available_permits(), 0, "the render still runs");
        release.send(()).unwrap();
        let back = tokio::time::timeout(std::time::Duration::from_secs(10), gate.acquire()).await;
        assert!(back.is_ok(), "the turn comes back once the render ends");
    }

    #[test]
    #[allow(clippy::significant_drop_tightening)]
    fn a_render_dropped_before_it_starts_never_runs() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let gate = Arc::new(tokio::sync::Semaphore::new(1));
            let (release, released) = std::sync::mpsc::channel::<()>();
            let busy = tokio::task::spawn_blocking(move || {
                released.recv().ok();
            });
            let ran = Arc::new(AtomicBool::new(false));
            let turn = Arc::clone(&gate).acquire_owned().await.unwrap();
            let mut render = Box::pin(run_holding(turn, parse(1), {
                let ran = Arc::clone(&ran);
                move |_| {
                    ran.store(true, Ordering::SeqCst);
                    Ok(())
                }
            }));
            let first = std::future::poll_fn(|cx| std::task::Poll::Ready(render.as_mut().poll(cx))).await;
            assert!(first.is_pending(), "queued behind the busy thread");
            drop(render);
            release.send(()).unwrap();
            busy.await.unwrap();
            let back = tokio::time::timeout(std::time::Duration::from_secs(10), gate.acquire()).await;
            assert!(back.is_ok(), "the turn comes back");
            drop(back);
            assert!(
                !ran.load(Ordering::SeqCst),
                "dropped while waiting, so never drawn"
            );
        });
    }

    #[tokio::test]
    #[allow(clippy::significant_drop_tightening)]
    async fn a_panic_while_drawing_is_an_unreadable_page_and_gives_the_turn_back() {
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let turn = Arc::clone(&gate).acquire_owned().await.unwrap();
        let res = run_holding(turn, parse(1), |_| -> Result<(), PdfError> {
            panic!("hayro tripped")
        })
        .await;
        assert_eq!(res, Err(PdfFailure::Pdf(PdfError::Invalid)));
        assert_eq!(gate.available_permits(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nothing_draws_while_every_page_turn_is_taken() {
        use lautta_pdf::sample::{build, page};
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Documents")).unwrap();
        std::fs::write(
            dir.path().join("Documents/gate.pdf"),
            build(&[page(100, 200, "")]),
        )
        .unwrap();
        let paths = crate::paths::AppPaths::new(dir.path());
        let registry =
            crate::locations::LocationRegistry::with_media_root(paths.clone(), dir.path().join("media"));
        let core = crate::app::Core::open_with(paths, registry).await.unwrap();
        let u = Uri::parse("lautta://user-documents/gate.pdf").unwrap();
        let _open = core.open_pdf(&u, None).await.unwrap();
        let taken = page_gate()
            .acquire_many_owned(u32::try_from(PAGE_RENDERS).unwrap())
            .await
            .unwrap();
        let mut drawing = Box::pin(core.pdf_page(&u, 0, 10));
        let waited = tokio::time::timeout(std::time::Duration::from_millis(300), drawing.as_mut()).await;
        assert!(waited.is_err(), "drawn without a turn");
        drop(taken);
        let drawn = tokio::time::timeout(std::time::Duration::from_secs(10), drawing).await;
        assert!(drawn.is_ok_and(|p| p.is_ok()), "drawn once a turn is free");
    }

    struct Bytes(Vec<u8>, Option<u64>);

    #[async_trait::async_trait]
    impl ReadHandle for Bytes {
        fn size(&self) -> Option<u64> {
            self.1
        }

        async fn read_at(&self, offset: u64, max: usize) -> FileResult<Vec<u8>> {
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            Ok(self.0[start..(start + max).min(self.0.len())].to_vec())
        }
    }

    #[tokio::test]
    async fn a_pdf_longer_than_the_limit_is_too_large_whatever_its_size_said() {
        for said in [None, Some(5), Some(11)] {
            assert_eq!(
                read_pdf(&Bytes(vec![b' '; 11], said), 10).await,
                Err(PdfFailure::Pdf(PdfError::TooLarge)),
                "{said:?}"
            );
        }
        assert_eq!(
            read_pdf(&Bytes(vec![b' '; 10], None), 10).await.unwrap().len(),
            10
        );
        assert!(matches!(
            read_pdf(&Bytes(Vec::new(), None), 10).await,
            Ok(b) if b.is_empty()
        ));
    }
}
