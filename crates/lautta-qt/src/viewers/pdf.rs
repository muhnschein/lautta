// SPDX-License-Identifier: LGPL-2.1-or-later

use super::images::{finished, spawn_cancellable, Reply};
use super::{parse_uri, qstr, run_then};
use crate::json::to_json;
use crate::runtime::queued_callback;
use crate::runtime::{core, handle};
use lautta_core::app::Core;
use lautta_core::app_pdf::{
    parse_page_id, pdf_error_name, Link, LinkTarget, OpenedPdf, OutlineItem, PageHits, PageSize, PdfError,
    PdfFailure, PdfHold, PdfSearchResults,
};
use lautta_core::num::Num;
use lautta_core::pdf_pages::{sheet_ratio, MAX_PAGE_THUMB_WIDTH};
use qmetaobject::prelude::*;
use qmetaobject::{qml_register_type, QPointer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::task::AbortHandle;

pub fn register() {
    qml_register_type::<PdfDocument>(&crate::qml_uri(), 1, 0, &crate::cstr("PdfDocument"));
}

pub const DEFAULT_PAGE_WIDTH: u32 = 1080;

#[derive(QObject, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct PdfDocument {
    base: qt_base_class!(trait QObject),
    uri: qt_property!(QString; WRITE setUri NOTIFY uriChanged),
    uriChanged: qt_signal!(),
    loading: qt_property!(bool; NOTIFY stateChanged),
    loaded: qt_property!(bool; NOTIFY stateChanged),
    pageCount: qt_property!(i32; NOTIFY stateChanged),
    sheetRatio: qt_property!(f64; NOTIFY stateChanged),
    size: qt_property!(f64; NOTIFY stateChanged),
    errorKind: qt_property!(QString; NOTIFY stateChanged),
    errorMessage: qt_property!(QString; NOTIFY stateChanged),
    problem: qt_property!(QString; NOTIFY stateChanged),
    wrongPassword: qt_property!(bool; NOTIFY stateChanged),
    lastPage: qt_property!(i32; NOTIFY stateChanged),
    outline: qt_property!(QString; NOTIFY stateChanged),
    stateChanged: qt_signal!(),
    linksReady: qt_signal!(linkPage: i32, pageLinks: QString),

    heightFor: qt_method!(fn(&self, index: i32, width: f64) -> f64),
    reload: qt_method!(fn(&mut self)),
    unlock: qt_method!(fn(&mut self, password: QString)),
    rememberPage: qt_method!(fn(&self, index: i32) -> bool),
    requestLinks: qt_method!(fn(&self, index: i32)),

    searching: qt_property!(bool; NOTIFY searchChanged),
    searchedPages: qt_property!(i32; NOTIFY searchChanged),
    hitCount: qt_property!(i32; NOTIFY searchChanged),
    currentHit: qt_property!(i32; NOTIFY searchChanged),
    currentHitPage: qt_property!(i32; NOTIFY searchChanged),
    hitsRevision: qt_property!(i32; NOTIFY searchChanged),
    searchChanged: qt_signal!(),

    search: qt_method!(fn(&mut self, query: QString, fromPage: i32)),
    stopSearch: qt_method!(fn(&mut self)),
    nextHit: qt_method!(fn(&mut self)),
    previousHit: qt_method!(fn(&mut self)),
    hitsJson: qt_method!(fn(&self, index: i32) -> QString),

    pages: Vec<PageSize>,
    hold: Option<Arc<PdfHold>>,
    generation: u64,
    opening: Option<AbortHandle>,
    results: PdfSearchResults,
    search_generation: u64,
    search_cancel: Option<Arc<AtomicBool>>,
}

lautta_core::opaque_debug!(PdfDocument);

impl Drop for PdfDocument {
    fn drop(&mut self) {
        if let Some(flag) = &self.search_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        self.stop_opening();
    }
}

#[allow(clippy::needless_pass_by_value)]
impl PdfDocument {
    fn stop_opening(&mut self) {
        if let Some(opening) = self.opening.take() {
            opening.abort();
        }
    }

    fn setUri(&mut self, value: QString) {
        if self.uri == value {
            return;
        }
        self.uri = value;
        self.uriChanged();
        self.reload();
    }

    fn heightFor(&self, index: i32, width: f64) -> f64 {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.pages.get(i))
            .map_or(0.0, |p| width * f64::from(p.height) / f64::from(p.width.max(1.0)))
    }

    fn reload(&mut self) {
        self.open(String::new());
    }

    fn unlock(&mut self, password: QString) {
        self.open(password.to_string());
    }

    fn open(&mut self, password: String) {
        self.generation = self.generation.saturating_add(1);
        let gen = self.generation;
        self.stop_opening();
        self.clear();
        self.stop();
        self.publish();
        let (Some(core), Some(uri)) = (core(), parse_uri(&self.uri)) else {
            self.loading = false;
            self.stateChanged();
            return;
        };
        let attempt = !password.is_empty();
        self.loading = true;
        self.stateChanged();
        let opening = run_then(
            self,
            async move { Ok(core.open_pdf(&uri, attempt.then_some(password.as_str())).await) },
            move |me, res| {
                if me.generation == gen {
                    me.loading = false;
                    me.apply(res.unwrap_or_else(|e| Err(PdfFailure::File(e))), attempt);
                    me.stateChanged();
                }
            },
        );
        self.opening = Some(opening);
    }

    fn rememberPage(&self, index: i32) -> bool {
        let (Some(core), Some(uri), Ok(page)) = (core(), parse_uri(&self.uri), usize::try_from(index)) else {
            return false;
        };
        if !self.loaded || page >= self.pages.len() {
            return false;
        }
        handle().spawn_blocking(move || core.remember_pdf_page(&uri, page));
        true
    }

    fn requestLinks(&self, index: i32) {
        let (Some(core), Some(uri), Ok(page)) = (core(), parse_uri(&self.uri), usize::try_from(index)) else {
            return;
        };
        if !self.loaded || page >= self.pages.len() {
            return;
        }
        let gen = self.generation;
        run_then(
            self,
            async move { Ok(core.pdf_links(&uri, page).await) },
            move |me, res| {
                if me.generation != gen {
                    return;
                }
                let links = match res {
                    Ok(Ok(links)) => links,
                    Ok(Err(f)) => {
                        log::debug!("links of page {page} not read: {}", failure_text(&f));
                        Vec::new()
                    }
                    Err(e) => {
                        log::debug!("links of page {page} not read: {e}");
                        Vec::new()
                    }
                };
                me.linksReady(index, qstr(&links_json(&links)));
            },
        );
    }

    fn apply(&mut self, res: Result<OpenedPdf, PdfFailure>, attempt: bool) {
        match res {
            Ok(pdf) => {
                self.loaded = true;
                self.pageCount = i32::try_from(pdf.pages.len()).unwrap_or(i32::MAX);
                self.size = pdf.size.map_or(-1.0, Num::to_f64);
                self.lastPage = pdf.last_page.and_then(|p| i32::try_from(p).ok()).unwrap_or(-1);
                self.outline = qstr(&outline_json(&pdf.outline));
                self.sheetRatio = f64::from(sheet_ratio(&pdf.pages));
                self.pages = pdf.pages;
                self.hold = Some(pdf.hold);
            }
            Err(PdfFailure::Pdf(PdfError::Encrypted)) => {
                self.problem = qstr(pdf_error_name(PdfError::Encrypted));
                self.wrongPassword = attempt;
            }
            Err(PdfFailure::File(e)) => {
                self.errorKind = qstr(e.kind.name());
                self.errorMessage = qstr(&e.message);
            }
            Err(PdfFailure::Pdf(p)) => self.problem = qstr(pdf_error_name(p)),
        }
    }

    fn clear(&mut self) {
        self.loaded = false;
        self.pageCount = 0;
        self.size = -1.0;
        self.pages.clear();
        self.hold = None;
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.problem = QString::default();
        self.wrongPassword = false;
        self.lastPage = -1;
        self.outline = qstr("[]");
    }
}

#[allow(clippy::needless_pass_by_value)]
impl PdfDocument {
    fn search(&mut self, query: QString, fromPage: i32) {
        self.stop();
        let query = query.to_string();
        let (Some(core), Some(uri)) = (core(), parse_uri(&self.uri)) else {
            self.publish();
            return;
        };
        if !self.loaded || query.trim().is_empty() {
            self.publish();
            return;
        }
        self.searching = true;
        self.publish();
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = Some(Arc::clone(&cancel));
        let gen = self.search_generation;
        let from = usize::try_from(fromPage).unwrap_or(0);
        let me = QPointer::from(&*self);
        let post = queued_callback(move |page: Option<PageHits>| {
            if let Some(doc) = me.as_pinned() {
                doc.borrow_mut().found(gen, page);
            }
        });
        handle().spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let search = tokio::spawn(async move { core.search_pdf(&uri, &query, from, cancel, tx).await });
            while let Some(page) = rx.recv().await {
                post(Some(page));
            }
            if let Ok(Err(f)) = search.await {
                log::debug!("PDF search failed: {}", failure_text(&f));
            }
            post(None);
        });
    }

    fn found(&mut self, gen: u64, page: Option<PageHits>) {
        if gen != self.search_generation {
            return;
        }
        if let Some(p) = page {
            self.results.add(p);
        } else {
            self.searching = false;
            self.search_cancel = None;
        }
        self.publish();
    }

    fn stopSearch(&mut self) {
        self.stop();
        self.publish();
    }

    fn nextHit(&mut self) {
        self.results.step(true);
        self.publish();
    }

    fn previousHit(&mut self) {
        self.results.step(false);
        self.publish();
    }

    fn hitsJson(&self, index: i32) -> QString {
        let areas = usize::try_from(index)
            .map(|i| self.results.areas_on(i))
            .unwrap_or_default();
        qstr(&to_json(&areas))
    }

    fn stop(&mut self) {
        if let Some(flag) = self.search_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.search_generation = self.search_generation.saturating_add(1);
        self.searching = false;
        self.results = PdfSearchResults::default();
    }

    fn publish(&mut self) {
        let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        let current = self.results.current();
        self.searchedPages = count(self.results.searched_pages());
        self.hitCount = count(self.results.hit_count());
        self.currentHit = current.map_or(0, |(n, _)| count(n.saturating_add(1)));
        self.currentHitPage = current.map_or(-1, |(_, p)| count(p));
        self.hitsRevision = self.hitsRevision.checked_add(1).unwrap_or(0);
        self.searchChanged();
    }
}

fn page_number(page: Option<usize>) -> i64 {
    page.and_then(|p| i64::try_from(p).ok()).unwrap_or(-1)
}

fn outline_json(items: &[OutlineItem]) -> String {
    let rows: Vec<_> = items
        .iter()
        .map(|i| serde_json::json!({ "title": i.title, "level": i.level, "page": page_number(i.page) }))
        .collect();
    to_json(&rows)
}

fn links_json(links: &[Link]) -> String {
    let rows: Vec<_> = links
        .iter()
        .map(|l| {
            let (page, top, uri) = match &l.target {
                LinkTarget::Page { index, top } => {
                    (page_number(Some(*index)), top.map_or(-1.0, f64::from), "")
                }
                LinkTarget::Uri(uri) => (-1, -1.0, uri.as_str()),
            };
            serde_json::json!({
                "x": l.area.x, "y": l.area.y, "width": l.area.width, "height": l.area.height,
                "page": page, "top": top, "uri": uri,
            })
        })
        .collect();
    to_json(&rows)
}

fn failure_text(f: &PdfFailure) -> String {
    match f {
        PdfFailure::File(e) => format!("{}: {}", e.kind.name(), e.message),
        PdfFailure::Pdf(p) => p.to_string(),
    }
}

pub(crate) fn page_request(core: Arc<Core>, id: &str, width: i32, req: u64, reply: Reply) {
    let Some((uri, page)) = parse_page_id(id) else {
        reply.fail("bad page id");
        return;
    };
    let width = u32::try_from(width)
        .ok()
        .filter(|w| *w > 0)
        .unwrap_or(DEFAULT_PAGE_WIDTH);
    spawn_cancellable(req, async move {
        let res = core.pdf_page(&uri, page, width).await;
        finished(req);
        match res {
            Ok(p) => {
                tokio::task::spawn_blocking(move || reply.done_rgba(&p.rgba, p.width, p.height))
                    .await
                    .ok();
            }
            Err(f) => reply.fail(&failure_text(&f)),
        }
    });
}

pub(crate) fn thumb_request(core: Arc<Core>, id: &str, width: i32, req: u64, reply: Reply) {
    let Some((uri, page)) = parse_page_id(id) else {
        reply.fail("bad page id");
        return;
    };
    let width = u32::try_from(width)
        .ok()
        .filter(|w| *w > 0)
        .unwrap_or(MAX_PAGE_THUMB_WIDTH);
    spawn_cancellable(req, async move {
        let res = core.pdf_page_thumb(&uri, page, width).await;
        finished(req);
        match res {
            Ok(p) => {
                tokio::task::spawn_blocking(move || reply.done_rgba(&p.rgba, p.width, p.height))
                    .await
                    .ok();
            }
            Err(f) => reply.fail(&failure_text(&f)),
        }
    });
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;
    use lautta_core::locations::{Location, LocationKind};
    use lautta_core::provider::memory::MemoryProvider;
    use lautta_pdf::PageRect;

    #[test]
    fn a_closed_document_stops_its_search() {
        own_process!();
        let flag = Arc::new(AtomicBool::new(false));
        let mut doc = PdfDocument::default();
        doc.search_cancel = Some(Arc::clone(&flag));
        drop(doc);
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn stopping_a_search_outdates_its_answers() {
        own_process!();
        let mut doc = PdfDocument::default();
        let before = doc.search_generation;
        doc.stop();
        assert_ne!(doc.search_generation, before);
    }

    #[test]
    fn a_cleared_document_has_no_size_and_no_last_page() {
        own_process!();
        let mut doc = PdfDocument::default();
        doc.size = 5.0;
        doc.lastPage = 3;
        doc.clear();
        assert_eq!((doc.size, doc.lastPage), (-1.0, -1));
    }

    const NAS_PDF: &str = "lautta://nv-qt-pdf/a.pdf";

    fn nas_with_pdf(core: &Core) -> Arc<MemoryProvider> {
        let nas = Arc::new(MemoryProvider::default());
        nas.add_file(
            "a.pdf",
            &lautta_pdf::sample::build(&[lautta_pdf::sample::page(100, 100, "")]),
            1,
        );
        let kind = LocationKind::Server {
            provider: "sftp".into(),
        };
        core.locations.register(
            Location::remote("nv-qt-pdf", kind, "NAS", None),
            Arc::<MemoryProvider>::clone(&nas),
        );
        nas
    }

    fn leaving_stops_the_read(leave: impl FnOnce(PdfDocument) -> Option<PdfDocument>) {
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let nas = nas_with_pdf(&core);
        let hold = nas.hold_next("stat", "a.pdf");
        let mut doc = PdfDocument::default();
        doc.setUri(qstr(NAS_PDF));
        handle().block_on(hold.reached).unwrap();
        let reading = doc.opening.clone().unwrap();
        assert!(!reading.is_finished());
        let _kept = leave(doc);
        crate::wait::eventually_blocking("the read stopped", || reading.is_finished());
        drop(hold.release);
    }

    #[test]
    fn a_closed_document_stops_its_read() {
        own_process!();
        leaving_stops_the_read(|doc| {
            drop(doc);
            None
        });
    }

    #[test]
    fn another_file_stops_the_read_of_the_first() {
        own_process!();
        leaving_stops_the_read(|mut doc| {
            doc.setUri(qstr(""));
            Some(doc)
        });
    }

    #[test]
    fn a_document_of_unknown_size_shows_none() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        nas_with_pdf(&core);
        let uri = lautta_core::Uri::parse(NAS_PDF).unwrap();
        let mut opened = handle().block_on(core.open_pdf(&uri, None)).unwrap();
        opened.size = None;
        let mut doc = PdfDocument::default();
        doc.apply(Ok(opened), false);
        assert!(doc.loaded);
        assert_eq!(doc.size, -1.0);
    }

    #[test]
    fn outline_rows_and_links_without_a_place_say_none() {
        own_process!();
        let outline: serde_json::Value = serde_json::from_str(&outline_json(&[OutlineItem {
            title: "Intro".into(),
            level: 1,
            page: None,
        }]))
        .unwrap();
        assert_eq!(outline[0]["page"], -1);
        let area = PageRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let links: serde_json::Value = serde_json::from_str(&links_json(&[Link {
            area,
            target: LinkTarget::Page { index: 2, top: None },
        }]))
        .unwrap();
        assert_eq!((&links[0]["page"], &links[0]["top"]), (&2.into(), &(-1.0).into()));
    }
}
