// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::entry::{Entry, Kind};
use crate::error::{Error, ErrorKind, Result};
use crate::mime::{category_of, mime_of, shows_in_app, FileCategory};
use crate::num::At as _;
use crate::num::Num as _;
use crate::org::recents::RecentKind;
use crate::preview::audio::{self, AudioRead, AudioTags, RangeReader};
use crate::preview::exif::{self, ExifInfo};
use crate::preview::highlight::{self, ColourJob, ColouredText};
use crate::preview::markdown;
use crate::preview::text::{self as ptext, TextDoc};
use crate::provider::{list_all, read_all, Lane, Provider, ReadHandle};
use crate::sort::sort_permutation;
use crate::thumbs::{
    is_svg, remote_thumb, render_glow, render_thumbnail, thumb_bucket, thumb_key, thumbnail_source,
    RemoteThumb, ThumbJobs, ThumbSettings, ThumbSource, ThumbnailCache, MAX_REMOTE_THUMB_BYTES,
    MAX_SVG_THUMB_BYTES, THUMB_CACHE_BYTES,
};
use crate::thumbs_embedded::{embedded_preview, embedded_thumbnail};
use crate::thumbs_kept::{file_key, KeptTiles};
use crate::thumbs_pdf::PdfThumbs;
use crate::thumbs_stamp::Stamp;
use crate::thumbs_text::{thumb_text, TEXT_THUMB_BYTES};
use crate::uri::Uri;
use crate::vpath::VPath;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

pub const MAX_FULL_IMAGE_BYTES: u64 = 100 * 1000 * 1000;

fn too_large_to_show(bytes: u64) -> bool {
    bytes > MAX_FULL_IMAGE_BYTES
}

async fn read_image(handle: &dyn ReadHandle) -> Result<Vec<u8>> {
    let bytes = read_all(handle, MAX_FULL_IMAGE_BYTES + 1).await?;
    if too_large_to_show(bytes.len() as u64) {
        return Err(Error::new(ErrorKind::TooMuchMemory, "image too large to show"));
    }
    Ok(bytes)
}
pub const EXIF_HEAD_BYTES: u64 = 512 * 1024;
pub const MIN_THUMB: u32 = 16;
pub const MAX_THUMB: u32 = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedText {
    pub doc: TextDoc,
    pub size: Option<u64>,
}

#[derive(Debug)]
pub struct ViewedText {
    pub size: Option<u64>,
    pub truncated: bool,
    pub valid_utf8: bool,
    pub lines: ColouredText,
    pub colouring: Option<ColourJob>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedText {
    pub blocks: Vec<markdown::Block>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExifReport {
    pub name: String,
    pub size: Option<u64>,
    pub modified_ms: Option<i64>,
    pub info: Option<ExifInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInfo {
    pub tags: AudioTags,
    pub cover: CoverFrom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverFrom {
    File,
    Folder,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryItem {
    pub uri: Uri,
    pub name: String,
    pub size: Option<u64>,
    pub video: bool,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullImage {
    pub bytes: Arc<Vec<u8>>,
    pub orientation: u8,
}

#[must_use]
pub fn viewer_decode_size(bytes: &[u8], screen: (u32, u32)) -> Option<(u32, u32)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let jpeg = reader.format() == Some(image::ImageFormat::Jpeg);
    decode_size(reader.into_dimensions().ok()?, screen, jpeg)
}

fn decode_size((w, h): (u32, u32), (sw, sh): (u32, u32), jpeg: bool) -> Option<(u32, u32)> {
    if h == 0 || sw == 0 || sh == 0 {
        return None;
    }
    let (w64, h64) = (u64::from(w), u64::from(h));
    let fit = |bw: u64, bh: u64| {
        if bw.saturating_mul(h64) <= bh.saturating_mul(w64) {
            (bw, h64.saturating_mul(bw).div_ceil(w64))
        } else {
            (w64.saturating_mul(bh).div_ceil(h64), bh)
        }
    };
    let (a, b) = (fit(sw.into(), sh.into()), fit(sh.into(), sw.into()));
    let need = if a.0 >= b.0 { a } else { b };
    if need.0 >= w64 || need.1 >= h64 {
        return None;
    }
    let need = (need.0.to_u32(), need.1.to_u32());
    if jpeg {
        if let Some(d) = [8_u32, 4, 2]
            .into_iter()
            .map(|d| (w.checked_div(d).unwrap_or(0), h.checked_div(d).unwrap_or(0)))
            .find(|(w, h)| *w >= need.0 && *h >= need.1)
        {
            return Some(d);
        }
    }
    Some(need)
}

const SHAPE_SIDE: u32 = 256;
const MAX_JPEG_SEGMENTS: usize = 256;

fn clear_shape((w, h): (u32, u32), side: u32) -> image::DynamicImage {
    let long = u64::from(w.max(h).max(1));
    let side = u64::from(side).min(long);
    let scaled = |v: u32| {
        u64::from(v)
            .saturating_mul(side)
            .saturating_add(long / 2)
            .checked_div(long)
            .unwrap_or(0)
            .max(1)
            .to_u32()
    };
    image::DynamicImage::ImageRgba8(image::RgbaImage::new(scaled(w), scaled(h)))
}

async fn image_dimensions(handle: &dyn ReadHandle, head: &[u8]) -> Option<(u32, u32)> {
    if !head.starts_with(&[0xff, 0xd8]) {
        let reader = image::ImageReader::new(std::io::Cursor::new(head))
            .with_guessed_format()
            .ok()?;
        return reader.into_dimensions().ok();
    }
    let mut at = 2u64;
    for _ in 0..MAX_JPEG_SEGMENTS {
        let seg = handle.read_at(at, 9).await.ok()?;
        match seg.as_slice() {
            [0xff, 0xff, ..] => at = at.saturating_add(1),
            [0xff, 0xc0..=0xcf, _, _, _, h0, h1, w0, w1] if !matches!(seg.at(1), 0xc4 | 0xc8 | 0xcc) => {
                return Some((
                    u16::from_be_bytes([*w0, *w1]).into(),
                    u16::from_be_bytes([*h0, *h1]).into(),
                ));
            }
            [0xff, 0xda, ..] => return None,
            [0xff, _, l0, l1, ..] => at = at.saturating_add(2 + u64::from(u16::from_be_bytes([*l0, *l1]))),
            _ => return None,
        }
    }
    None
}

pub const SHOWN_IMAGES: usize = 3;
pub const SHOWN_IMAGES_BYTES: usize = 64 * 1000 * 1000;

#[derive(Default)]
pub struct ShownImages(Mutex<VecDeque<(Uri, Option<u64>, FullImage)>>);

crate::opaque_debug!(ShownImages);

impl ShownImages {
    fn get(&self, uri: &Uri, size: Option<u64>) -> Option<FullImage> {
        let list = lock(&self.0);
        list.iter()
            .find(|(u, s, _)| u == uri && *s == size)
            .map(|(_, _, img)| img.clone())
    }

    #[allow(clippy::significant_drop_tightening)]
    fn put(&self, uri: &Uri, size: Option<u64>, image: FullImage) {
        if image.bytes.len() > SHOWN_IMAGES_BYTES {
            return;
        }
        let mut list = lock(&self.0);
        list.retain(|(u, _, _)| u != uri);
        list.push_front((uri.clone(), size, image));
        list.truncate(SHOWN_IMAGES);
        while list.iter().map(|(_, _, i)| i.bytes.len()).sum::<usize>() > SHOWN_IMAGES_BYTES {
            list.pop_back();
        }
    }

    pub fn len(&self) -> usize {
        lock(&self.0).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbId {
    pub uri: Uri,
    pub size: u32,
    pub cached: bool,
    pub embedded: bool,
    pub stamp: Option<Stamp>,
}

#[must_use]
pub fn parse_thumb_id(id: &str) -> Option<ThumbId> {
    let (uri_part, query) = id.rsplit_once('?')?;
    let (size, cached, embedded) = match query.split_once('&') {
        Some((size, "cached=1")) => (size, true, false),
        Some((size, "embedded=1")) => (size, false, true),
        Some(_) => return None,
        None => (query, false, false),
    };
    let size: u32 = size.strip_prefix("size=")?.parse().ok()?;
    let (uri_part, stamp) = uri_part.split_once('#').unwrap_or((uri_part, ""));
    Some(ThumbId {
        uri: parse_image_uri(uri_part)?,
        stamp: Stamp::parse(stamp),
        size: size.clamp(MIN_THUMB, MAX_THUMB),
        cached,
        embedded,
    })
}

#[must_use]
pub fn parse_image_uri(id: &str) -> Option<Uri> {
    if let Ok(u) = Uri::parse(id) {
        return Some(u);
    }
    let decoded = percent_encoding::percent_decode_str(id).decode_utf8().ok()?;
    Uri::parse(&decoded).ok()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn display(uri: &Uri) -> String {
    uri.name().map(crate::vpath::display_name).unwrap_or_default()
}

pub const READ_AHEAD_BYTES: usize = 4 * 1024 * 1024;
const PIECE_BYTES: usize = 512 * 1024;
const FIRST_BYTES: usize = 256 * 1024;
const KEEP_BYTES: usize = READ_AHEAD_BYTES + 2 * 1024 * 1024;

pub struct ReadAhead {
    handle: Arc<dyn ReadHandle>,
    size: u64,
    shared: Arc<Shared>,
    failure: Mutex<Option<Error>>,
}

crate::opaque_debug!(ReadAhead);

struct Shared {
    state: Mutex<Cache>,
    changed: tokio::sync::watch::Sender<()>,
}

#[derive(Default)]
struct Cache {
    pieces: VecDeque<(u64, Arc<Vec<u8>>)>,
    bytes: usize,
    pos: u64,
    generation: u64,
    fetch: Option<Fetch>,
}

struct Fetch {
    next: u64,
    failed: bool,
    task: tokio::task::JoinHandle<()>,
}

impl Cache {
    fn find(&self, offset: u64, max: usize) -> Option<Vec<u8>> {
        self.pieces.iter().find_map(|(start, data)| {
            let at = usize::try_from(offset.checked_sub(*start)?).ok()?;
            let rest = data.get(at..).filter(|r| !r.is_empty())?;
            Some(rest.get(..rest.len().min(max)).unwrap_or_default().to_vec())
        })
    }

    fn take(&mut self, offset: u64, max: usize) -> Option<Vec<u8>> {
        let hit = self.find(offset, max)?;
        self.pos = offset.saturating_add(hit.len() as u64);
        Some(hit)
    }

    fn insert(&mut self, offset: u64, data: Vec<u8>) {
        self.bytes = self.bytes.saturating_add(data.len());
        self.pieces.push_back((offset, Arc::new(data)));
        while self.bytes > KEEP_BYTES {
            match self.pieces.pop_front() {
                Some((_, old)) => self.bytes = self.bytes.saturating_sub(old.len()),
                None => break,
            }
        }
    }

    fn fetching(&self, offset: u64) -> bool {
        self.fetch.as_ref().is_some_and(|f| {
            !f.failed && offset >= f.next && offset < f.next.saturating_add(PIECE_BYTES as u64)
        })
    }

    fn stop_fetch(&mut self) {
        self.generation = self.generation.saturating_add(1);
        if let Some(f) = self.fetch.take() {
            f.task.abort();
        }
    }
}

impl ReadAhead {
    pub fn new(handle: Arc<dyn ReadHandle>) -> Result<Self> {
        let size = handle
            .size()
            .ok_or_else(|| Error::new(ErrorKind::Unsupported, "size unknown"))?;
        Ok(Self {
            handle,
            size,
            shared: Arc::new(Shared {
                state: Mutex::new(Cache::default()),
                changed: tokio::sync::watch::channel(()).0,
            }),
            failure: Mutex::new(None),
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn failure(&self) -> Option<Error> {
        lock(&self.failure).clone()
    }

    pub fn cached(&self, offset: u64, max: usize) -> Option<Vec<u8>> {
        let want = usize::try_from(self.size.saturating_sub(offset))
            .unwrap_or(usize::MAX)
            .min(max);
        let mut cache = lock(&self.shared.state);
        let mut out = Vec::with_capacity(want);
        while out.len() < want {
            out.extend(cache.find(
                offset.saturating_add(out.len() as u64),
                want.saturating_sub(out.len()),
            )?);
        }
        cache.pos = offset.saturating_add(want as u64);
        drop(cache);
        self.shared.changed.send_replace(());
        Some(out)
    }

    pub async fn read(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let want = usize::try_from(self.size.saturating_sub(offset))
            .unwrap_or(usize::MAX)
            .min(max);
        let mut out = Vec::new();
        while out.len() < want {
            let part = self
                .read_piece(
                    offset.saturating_add(out.len() as u64),
                    want.saturating_sub(out.len()),
                )
                .await
                .inspect_err(|e| *lock(&self.failure) = Some(e.clone()))?;
            if part.is_empty() {
                break;
            }
            out.extend_from_slice(&part);
        }
        Ok(out)
    }

    async fn read_piece(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        loop {
            let mut changed = self.shared.changed.subscribe();
            {
                let mut cache = lock(&self.shared.state);
                if let Some(hit) = cache.take(offset, max) {
                    drop(cache);
                    self.shared.changed.send_replace(());
                    return Ok(hit);
                }
                if !cache.fetching(offset) {
                    cache.stop_fetch();
                    drop(cache);
                    break;
                }
            }
            if changed.changed().await.is_err() {
                break;
            }
        }
        let want = usize::try_from(self.size.saturating_sub(offset))
            .unwrap_or(usize::MAX)
            .min(FIRST_BYTES.max(max));
        let data = self.handle.read_at(offset, want).await?;
        if data.is_empty() {
            return Ok(data);
        }
        let end = offset.saturating_add(data.len() as u64);
        let first = data.get(..data.len().min(max)).unwrap_or_default().to_vec();
        let mut cache = lock(&self.shared.state);
        cache.insert(offset, data);
        cache.pos = offset.saturating_add(first.len() as u64);
        if end < self.size {
            cache.stop_fetch();
            let generation = cache.generation;
            let task = tokio::spawn(fetch(
                Arc::clone(&self.handle),
                Arc::clone(&self.shared),
                generation,
                end,
                self.size,
            ));
            cache.fetch = Some(Fetch {
                next: end,
                failed: false,
                task,
            });
            drop(cache);
        }
        Ok(first)
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        lock(&self.shared.state).stop_fetch();
    }
}

async fn fetch(handle: Arc<dyn ReadHandle>, shared: Arc<Shared>, generation: u64, mut next: u64, size: u64) {
    let mut changed = shared.changed.subscribe();
    let mut hinted = next;
    while next < size {
        changed.borrow_and_update();
        let ahead = {
            let cache = lock(&shared.state);
            if cache.generation != generation {
                return;
            }
            next >= cache.pos.saturating_add(READ_AHEAD_BYTES as u64)
        };
        if ahead {
            if changed.changed().await.is_err() {
                return;
            }
            continue;
        }
        if next >= hinted {
            hinted = next.saturating_add(READ_AHEAD_BYTES as u64);
            handle.read_ahead(next, READ_AHEAD_BYTES as u64).await.ok();
        }
        let want = usize::try_from(size.saturating_sub(next))
            .unwrap_or(usize::MAX)
            .min(PIECE_BYTES);
        let got = handle.read_at(next, want).await;
        let mut cache = lock(&shared.state);
        if cache.generation != generation {
            return;
        }
        let failed = match got {
            Ok(data) if !data.is_empty() => {
                let at = next;
                next = next.saturating_add(data.len() as u64);
                cache.insert(at, data);
                false
            }
            _ => true,
        };
        if let Some(f) = cache.fetch.as_mut() {
            f.next = next;
            f.failed = failed;
        }
        drop(cache);
        shared.changed.send_replace(());
        if failed {
            return;
        }
    }
}

pub struct Previews {
    cache: ThumbnailCache,
    jobs: ThumbJobs,
    pdf: PdfThumbs,
    waiters: Mutex<HashMap<String, Waiting>>,
    next_waiter: AtomicU64,
    last_cover: Mutex<Option<(String, Arc<Vec<u8>>)>>,
}

crate::opaque_debug!(Previews);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Thumb,
    Cover,
    Glow,
}

struct Waiting {
    job: String,
    waiters: Vec<(u64, ThumbSender)>,
}

type ThumbResult = Result<Arc<Vec<u8>>>;
type ThumbSender = oneshot::Sender<ThumbResult>;

const TEXT_KEY_SIZE: u32 = 1;
const NO_COVER_KEY_SIZE: u32 = 2;
const GLOW_KEY_SIZE: u32 = 3;
const GLOW_FROM: u32 = 128;
pub const MAX_FOLDER_COVER_BYTES: u64 = 16 * 1024 * 1024;

pub struct ThumbTicket {
    pub rx: oneshot::Receiver<ThumbResult>,
    pub cancel: ThumbCancel,
}

crate::opaque_debug!(ThumbTicket);

impl ThumbTicket {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

#[derive(Clone)]
pub struct ThumbCancel {
    previews: Arc<Previews>,
    job_key: String,
    waiter: u64,
}

crate::opaque_debug!(ThumbCancel);

impl ThumbCancel {
    pub fn cancel(&self) {
        self.previews.cancel(&self.job_key, self.waiter);
    }
}

struct TextJob<'a> {
    jobs: &'a ThumbJobs,
    key: String,
}

impl Drop for TextJob<'_> {
    fn drop(&mut self) {
        self.jobs.cancel(&self.key);
    }
}

struct CancelOnDrop(ThumbCancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Previews {
    pub async fn show(self: &Arc<Self>, core: &Arc<Core>, asked: &ThumbId, kind: PreviewKind) -> ThumbResult {
        if kind != PreviewKind::Thumb {
            return self.ask(core, asked, kind).await;
        }
        let name = asked.uri.name().unwrap_or_default();
        if let Some(entry) = asked.stamp.as_ref().map(|s| s.entry(name)) {
            if let Some(kept) = self.kept_of(&asked.uri, &entry, asked.size).await {
                return Ok(kept);
            }
            if asked.cached {
                let kept = KeptTiles::of(&asked.uri.to_string(), &entry, false);
                return none_made_yet(kept.stand_in(&self.cache));
            }
        }
        if asked.cached {
            return self.ask(core, asked, kind).await;
        }
        core.once_reached(&asked.uri, false, || self.ask_or_kept(core, asked))
            .await
    }

    async fn ask_or_kept(self: &Arc<Self>, core: &Arc<Core>, asked: &ThumbId) -> ThumbResult {
        let error = match self.ask(core, asked, PreviewKind::Thumb).await {
            Err(e) if e.kind.is_connectivity() => e,
            done => return done,
        };
        let kept = match listed_file(core, &asked.uri) {
            Some(entry) => self.kept_of(&asked.uri, &entry, asked.size).await,
            None => None,
        };
        kept.ok_or(error)
    }

    async fn ask(self: &Arc<Self>, core: &Arc<Core>, asked: &ThumbId, kind: PreviewKind) -> ThumbResult {
        let ticket = self.request_as(
            Arc::clone(core),
            asked.uri.clone(),
            asked.size,
            asked.cached,
            kind,
        );
        let _cancel = CancelOnDrop(ticket.cancel);
        ticket
            .rx
            .await
            .unwrap_or_else(|_| Err(Error::kind(ErrorKind::Canceled)))
    }

    async fn kept_of(&self, uri: &Uri, entry: &Entry, size: u32) -> Option<Arc<Vec<u8>>> {
        let kept = KeptTiles::of(&uri.to_string(), entry, false);
        let bytes = self.kept_tile(&kept, thumb_bucket(size)).await.ok()??;
        Some(Arc::new(bytes))
    }

    async fn kept_tile(&self, kept: &KeptTiles, size: u32) -> Result<Option<Vec<u8>>> {
        if let Some(hit) = kept.get(&self.cache, size) {
            return Ok(Some(hit));
        }
        let Some(larger) = kept.larger(&self.cache, size) else {
            return Ok(None);
        };
        let bytes = spawn_render(move || render_thumbnail(&larger, size, 1)).await?;
        self.store(&kept.key(size), &bytes);
        Ok(Some(bytes))
    }

    pub fn cache(&self) -> &ThumbnailCache {
        &self.cache
    }

    pub fn jobs(&self) -> &ThumbJobs {
        &self.jobs
    }

    pub fn request(self: &Arc<Self>, core: Arc<Core>, uri: Uri, size: u32) -> ThumbTicket {
        self.request_as(core, uri, size, false, PreviewKind::Thumb)
    }

    pub fn request_cached(self: &Arc<Self>, core: Arc<Core>, uri: Uri, size: u32) -> ThumbTicket {
        self.request_as(core, uri, size, true, PreviewKind::Thumb)
    }

    pub fn request_cover(
        self: &Arc<Self>,
        core: Arc<Core>,
        uri: Uri,
        size: u32,
        kind: PreviewKind,
    ) -> ThumbTicket {
        self.request_as(core, uri, size, false, kind)
    }

    fn request_as(
        self: &Arc<Self>,
        core: Arc<Core>,
        uri: Uri,
        size: u32,
        cached: bool,
        kind: PreviewKind,
    ) -> ThumbTicket {
        let size = thumb_bucket(size);
        let mut job_key = thumb_key(&uri.to_string(), size, None, None);
        if cached {
            job_key.push_str(":cached");
        }
        match kind {
            PreviewKind::Thumb => {}
            PreviewKind::Cover => job_key.push_str(":cover"),
            PreviewKind::Glow => job_key.push_str(":glow"),
        }
        let waiter = self.next_waiter.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let mut waiting = lock(&self.waiters);
        if let Some(w) = waiting.get_mut(&job_key) {
            w.waiters.push((waiter, tx));
        } else {
            let job = format!("{job_key}#{waiter}");
            waiting.insert(
                job_key.clone(),
                Waiting {
                    job: job.clone(),
                    waiters: vec![(waiter, tx)],
                },
            );
            let me = Arc::clone(self);
            let key = job_key.clone();
            self.jobs.request(&job, &uri.location.clone(), async move {
                let result = me.make(&core, &uri, size, cached, kind).await;
                me.finish(&key, &result);
            });
        }
        drop(waiting);
        ThumbTicket {
            rx,
            cancel: ThumbCancel {
                previews: Arc::clone(self),
                job_key,
                waiter,
            },
        }
    }

    pub async fn text(self: &Arc<Self>, core: &Arc<Core>, uri: &Uri) -> Option<String> {
        let text = core.once_reached(uri, false, || self.ask_text(core, uri)).await;
        text.ok().flatten()
    }

    async fn ask_text(self: &Arc<Self>, core: &Arc<Core>, uri: &Uri) -> Result<Option<String>> {
        let n = self.next_waiter.fetch_add(1, Ordering::Relaxed);
        let job = TextJob {
            jobs: &self.jobs,
            key: format!("text:{n}:{uri}"),
        };
        let (tx, rx) = oneshot::channel();
        let (me, core, asked) = (Arc::clone(self), Arc::clone(core), uri.clone());
        self.jobs.request(&job.key, &uri.location, async move {
            tx.send(me.make_text(&core, &asked).await).ok();
        });
        rx.await.unwrap_or_else(|_| Err(Error::kind(ErrorKind::Canceled)))
    }

    async fn make_text(&self, core: &Core, uri: &Uri) -> Result<Option<String>> {
        let file = ThumbFile::open(core, uri, false).await?;
        let entry = &file.entry;
        let settings = ThumbSettings::new(&core.settings());
        if thumbnail_source(entry, file.local, true, &settings) != ThumbSource::Text {
            return Ok(None);
        }
        let key = Self::key_of(&file, TEXT_KEY_SIZE);
        if let Some(hit) = self.cache.get(&key).filter(|_| !file.local) {
            return Ok(thumb_text(&hit));
        }
        let handle = file.provider.open_read(&file.path, Lane::Interactive).await?;
        let head = read_all(handle.as_ref(), TEXT_THUMB_BYTES).await?;
        if !file.local {
            self.put(&file, &key, &head);
        }
        Ok(thumb_text(&head))
    }

    fn finish(&self, key: &str, result: &ThumbResult) {
        let senders = lock(&self.waiters)
            .remove(key)
            .map(|w| w.waiters)
            .unwrap_or_default();
        for (_, tx) in senders {
            tx.send(result.clone()).ok();
        }
    }

    fn cancel(&self, key: &str, waiter: u64) {
        let job = {
            let mut waiting = lock(&self.waiters);
            let Some(w) = waiting.get_mut(key) else {
                return;
            };
            w.waiters.retain(|(id, _)| *id != waiter);
            if !w.waiters.is_empty() {
                return;
            }
            waiting.remove(key).map(|w| w.job)
        };
        if let Some(job) = job {
            self.jobs.cancel(&job);
        }
    }

    async fn make(&self, core: &Core, uri: &Uri, size: u32, cached: bool, kind: PreviewKind) -> ThumbResult {
        let file = ThumbFile::open(core, uri, cached).await?;
        let entry = &file.entry;
        if entry.is_dir() {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        let audio = category_of(entry) == FileCategory::Audio;
        let settings = ThumbSettings::new(&core.settings());
        if kind != PreviewKind::Thumb {
            if !audio {
                return Err(Error::new(ErrorKind::Unsupported, "not an audio file"));
            }
        } else if thumbnail_source(entry, file.local, true, &settings) != ThumbSource::App {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "no app thumbnail for this file",
            ));
        }
        if kind == PreviewKind::Glow {
            return self.glow(core, &file).await;
        }
        if is_svg(entry) {
            return svg_thumbnail(core, &file).await.map(Arc::new);
        }
        let pdf = category_of(entry) == FileCategory::Pdf;
        let embedded = embedded_preview(entry);
        let version = Self::key_of(&file, 0);
        if pdf && self.pdf.is_refused(&version) {
            return Err(Error::new(ErrorKind::Unsupported, "PDF cannot be drawn"));
        }
        let kept = KeptTiles::of(&file.key_uri, entry, file.local);
        if let Some(hit) = self.kept_tile(&kept, size).await? {
            return Ok(Arc::new(hit));
        }
        let key = kept.key(size);
        let bytes = if cached {
            return none_made_yet(kept.stand_in(&self.cache));
        } else if pdf && core.power_save() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "battery saving: server PDFs not read",
            ));
        } else if ((audio && kind == PreviewKind::Thumb) || embedded.is_some())
            && !file.local
            && core.power_save()
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "battery saving: server files not read",
            ));
        } else if let Some(preview) = embedded {
            let cache = core.paths.cache_dir().join("archives");
            embedded_thumbnail(Arc::clone(&file.provider), &file.path, preview, size, cache).await?
        } else if audio {
            let (bytes, own) = self.audio_cover(core, &file, size).await?;
            if own {
                self.put(&file, &key, &bytes);
            }
            return Ok(Arc::new(bytes));
        } else {
            let made = self.read_file(core, &file, &version, size, pdf).await?;
            if made.stand_in {
                return Ok(Arc::new(made.bytes));
            }
            made.bytes
        };
        self.put(&file, &key, &bytes);
        Ok(Arc::new(bytes))
    }

    async fn read_file(
        &self,
        core: &Core,
        file: &ThumbFile,
        version: &str,
        size: u32,
        pdf: bool,
    ) -> Result<RemoteThumb> {
        let handle = file.provider.open_read(&file.path, Lane::Interactive).await?;
        if pdf {
            let bytes = self
                .pdf
                .make(
                    self.cache.dir(),
                    version,
                    handle.as_ref(),
                    size,
                    MAX_REMOTE_THUMB_BYTES,
                )
                .await?;
            return Ok(RemoteThumb {
                bytes,
                stand_in: false,
            });
        }
        let max = if core.power_save() || core.on_mobile_data() {
            0
        } else {
            MAX_REMOTE_THUMB_BYTES
        };
        remote_thumb(handle.as_ref(), size, max).await
    }

    fn put(&self, file: &ThumbFile, key: &str, bytes: &[u8]) {
        if !file.provider.opened_with_password() {
            self.store(key, bytes);
        }
    }

    fn store(&self, key: &str, bytes: &[u8]) {
        if let Err(e) = self.cache.put(key, bytes) {
            log::warn!("thumbnail not cached: {e}");
        }
    }

    fn key_of(file: &ThumbFile, size: u32) -> String {
        file_key(&file.key_uri, size, &file.entry)
    }

    async fn audio_cover(&self, core: &Core, file: &ThumbFile, size: u32) -> Result<(Vec<u8>, bool)> {
        let none_key = Self::key_of(file, NO_COVER_KEY_SIZE);
        if !self.cache.contains(&none_key) {
            let version = Self::key_of(file, 0);
            let memo = lock(&self.last_cover)
                .as_ref()
                .filter(|(k, _)| *k == version)
                .map(|(_, b)| Arc::clone(b));
            let embedded = match memo {
                Some(bytes) => Some(bytes),
                None => read_cover(file).await?.map(Arc::new),
            };
            if let Some(bytes) = embedded {
                let rendered = spawn_render(move || render_thumbnail(&bytes, size, 1)).await;
                if let Ok(done) = rendered {
                    return Ok((done, true));
                }
            }
            self.put(file, &none_key, &[]);
        }
        match self.folder_cover(core, file, size).await {
            Some(bytes) => Ok((bytes, false)),
            None => Err(Error::new(ErrorKind::NotFound, "no cover")),
        }
    }

    async fn folder_cover(&self, core: &Core, file: &ThumbFile, size: u32) -> Option<Vec<u8>> {
        let folder = Uri::parse(&file.key_uri).ok()?.parent()?;
        let entries = match core.dircache.get(&folder) {
            Ok(Some(hit)) => hit.entries,
            _ => list_all(file.provider.as_ref(), &folder.path, Lane::Interactive)
                .await
                .ok()?,
        };
        let picture = audio::folder_cover(&entries)?.clone();
        let uri = folder.join(&picture.name).ok()?;
        let kept = KeptTiles::of(&uri.to_string(), &picture, file.local);
        if let Some(hit) = kept.get(&self.cache, size) {
            return Some(hit);
        }
        if picture.size.is_some_and(|s| s > MAX_FOLDER_COVER_BYTES) {
            return None;
        }
        let handle = file.provider.open_read(&uri.path, Lane::Interactive).await.ok()?;
        let bytes = read_all(handle.as_ref(), MAX_FOLDER_COVER_BYTES + 1).await.ok()?;
        if bytes.len() as u64 > MAX_FOLDER_COVER_BYTES {
            return None;
        }
        let rendered = spawn_render(move || render_thumbnail(&bytes, size, exif::orientation(&bytes)))
            .await
            .ok()?;
        self.put(file, &kept.key(size), &rendered);
        Some(rendered)
    }

    async fn glow(&self, core: &Core, file: &ThumbFile) -> ThumbResult {
        let key = Self::key_of(file, GLOW_KEY_SIZE);
        if let Some(hit) = self.cache.get(&key) {
            return Ok(Arc::new(hit));
        }
        let base_key = Self::key_of(file, GLOW_FROM);
        let base = match self.cache.get(&base_key) {
            Some(hit) => hit,
            None => self.audio_cover(core, file, GLOW_FROM).await?.0,
        };
        let glow = spawn_render(move || render_glow(&base)).await?;
        self.put(file, &key, &glow);
        Ok(Arc::new(glow))
    }

    fn remember_cover(&self, version: String, cover: Option<Vec<u8>>) {
        *lock(&self.last_cover) = cover.map(|c| (version, Arc::new(c)));
    }
}

async fn spawn_render<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, format!("thumbnail worker failed: {e}")))?
}

async fn read_audio_of(
    handle: Arc<dyn ReadHandle>,
    want_cover: bool,
) -> Result<(Option<AudioRead>, Option<Error>)> {
    let Some(size) = handle.size() else {
        return Ok((None, None));
    };
    let rt = Handle::current();
    tokio::task::spawn_blocking(move || {
        let mut lost = None;
        let fetch = |offset: u64, max: usize| {
            rt.block_on(handle.read_at(offset, max)).map_err(|e| {
                let told = std::io::Error::other(e.message.clone());
                lost.get_or_insert(e);
                told
            })
        };
        let read = audio::read_audio(RangeReader::new(size, audio::READ_BUDGET, fetch), want_cover);
        (read, lost)
    })
    .await
    .map_err(|e| Error::new(ErrorKind::Internal, format!("audio reader failed: {e}")))
}

async fn read_cover(file: &ThumbFile) -> Result<Option<Vec<u8>>> {
    let handle = file.provider.open_read(&file.path, Lane::Interactive).await?;
    let (read, lost) = read_audio_of(Arc::from(handle), true).await?;
    match (read.and_then(|r| r.cover), lost) {
        (None, Some(e)) => Err(e),
        (cover, _) => Ok(cover),
    }
}

async fn svg_thumbnail(core: &Core, file: &ThumbFile) -> Result<Vec<u8>> {
    let max = if !file.local && core.power_save() {
        0
    } else {
        MAX_SVG_THUMB_BYTES
    };
    let handle = file.provider.open_read(&file.path, Lane::Interactive).await?;
    let bytes = read_all(handle.as_ref(), max.saturating_add(1)).await?;
    if bytes.len() as u64 > max {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "file too large for a thumbnail",
        ));
    }
    Ok(bytes)
}

struct ThumbFile {
    provider: Arc<dyn Provider>,
    path: VPath,
    entry: Entry,
    local: bool,
    key_uri: String,
}

impl ThumbFile {
    async fn open(core: &Core, uri: &Uri, listed: bool) -> Result<Self> {
        let provider = core.provider(&uri.location)?;
        let entry = match listed.then(|| listed_file(core, uri)).flatten() {
            Some(entry) => entry,
            None => provider.stat(&uri.path, true, Lane::Interactive).await?,
        };
        Ok(Self {
            provider,
            path: uri.path.clone(),
            entry,
            local: core.locations.to_local_path(uri).is_some(),
            key_uri: uri.to_string(),
        })
    }
}

fn listed_file(core: &Core, uri: &Uri) -> Option<Entry> {
    let listing = core.dircache.get(&uri.parent()?).ok()??;
    let name = uri.name()?;
    listing
        .entries
        .into_iter()
        .find(|e| e.name == name && e.kind == Kind::File)
}

fn none_made_yet(tile: Option<Vec<u8>>) -> ThumbResult {
    tile.map(Arc::new)
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "no thumbnail made yet"))
}

type PreviewsByDir = Mutex<Vec<(PathBuf, Arc<Previews>)>>;

static PREVIEWS: OnceLock<PreviewsByDir> = OnceLock::new();

impl Core {
    pub async fn open_reader(&self, uri: &Uri) -> Result<Arc<dyn ReadHandle>> {
        let provider = self.provider(&uri.location)?;
        let handle = provider.open_read(&uri.path, Lane::Stream).await?;
        Ok(Arc::from(handle))
    }

    pub fn note_viewed(&self, uri: &Uri, kind: RecentKind) {
        if let Err(e) = self.recents.record(uri, &display(uri), kind) {
            log::debug!("recents not updated: {e}");
        }
    }

    pub async fn load_text(&self, uri: &Uri) -> Result<LoadedText> {
        let provider = self.provider(&uri.location)?;
        let entry = provider.stat(&uri.path, true, Lane::Interactive).await?;
        if entry.is_dir() {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        let handle = provider.open_read(&uri.path, Lane::Interactive).await?;
        let doc = ptext::load_text(handle.as_ref()).await?;
        Ok(LoadedText {
            doc,
            size: entry.size,
        })
    }

    pub async fn view_text(&self, uri: &Uri) -> Result<ViewedText> {
        let loaded = self.load_text(uri).await?;
        let TextDoc {
            text,
            truncated,
            valid_utf8,
        } = loaded.doc;
        let name = uri.path.name().unwrap_or_default().to_vec();
        let job = highlight::start(name, text.clone());
        let (lines, colouring) = match job.wait(highlight::FIRST_WAIT).await {
            Ok(Some(lines)) => (lines, None),
            Ok(None) => (ColouredText::plain(text), None),
            Err(job) => (ColouredText::plain(text), Some(job)),
        };
        Ok(ViewedText {
            size: loaded.size,
            truncated,
            valid_utf8,
            lines,
            colouring,
        })
    }

    pub async fn render_reading(&self, uri: &Uri, style: markdown::Style) -> Result<RenderedText> {
        let loaded = self.load_text(uri).await?;
        let prose = ptext::reads_as_prose(uri.path.name().unwrap_or_default());
        let text = loaded.doc.text;
        let blocks = tokio::task::spawn_blocking(move || {
            if prose {
                markdown::render_prose(&text)
            } else {
                markdown::render(&text, &style)
            }
        })
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?;
        Ok(RenderedText {
            blocks,
            truncated: loaded.doc.truncated,
        })
    }

    pub async fn exif_report(&self, uri: &Uri) -> Result<ExifReport> {
        let provider = self.provider(&uri.location)?;
        let entry = provider.stat(&uri.path, true, Lane::Interactive).await?;
        let handle = provider.open_read(&uri.path, Lane::Interactive).await?;
        let head = read_all(handle.as_ref(), EXIF_HEAD_BYTES).await?;
        let info = tokio::task::spawn_blocking(move || exif::read_exif(&head))
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?;
        Ok(ExifReport {
            name: entry.display_name(),
            size: entry.size,
            modified_ms: entry.modified_ms(),
            info,
        })
    }

    pub async fn audio_info(&self, uri: &Uri) -> Result<AudioInfo> {
        let provider = self.provider(&uri.location)?;
        let entry = provider.stat(&uri.path, true, Lane::Interactive).await?;
        let handle = provider.open_read(&uri.path, Lane::Interactive).await?;
        let read = read_audio_of(Arc::from(handle), true)
            .await?
            .0
            .unwrap_or_default();
        let has_cover = read.cover.is_some();
        let previews = self.previews(&Handle::current())?;
        let version = file_key(&uri.to_string(), 0, &entry);
        previews.remember_cover(version, read.cover);
        let cover = if has_cover {
            CoverFrom::File
        } else if self.folder_has_cover(uri, provider.as_ref()).await {
            CoverFrom::Folder
        } else {
            CoverFrom::None
        };
        Ok(AudioInfo {
            tags: read.tags,
            cover,
        })
    }

    async fn folder_has_cover(&self, uri: &Uri, provider: &dyn Provider) -> bool {
        let Some(folder) = uri.parent() else {
            return false;
        };
        let entries = match self.dircache.get(&folder) {
            Ok(Some(hit)) => hit.entries,
            _ => match list_all(provider, &folder.path, Lane::Interactive).await {
                Ok(all) => all,
                Err(_) => return false,
            },
        };
        audio::folder_cover(&entries).is_some()
    }

    pub async fn list_gallery(&self, folder: &Uri) -> Result<Vec<GalleryItem>> {
        let provider = self.provider(&folder.location)?;
        let all = list_all(provider.as_ref(), &folder.path, Lane::Interactive).await?;
        let prefs = self.view_prefs();
        let hidden = prefs.show_hidden;
        let shown: Vec<Entry> = all
            .into_iter()
            .filter(|e| {
                matches!(category_of(e), FileCategory::Image | FileCategory::Video)
                    && shows_in_app(&mime_of(e).unwrap_or_default())
                    && (hidden || !e.is_hidden())
            })
            .collect();
        let order = sort_permutation(&shown, &prefs.sort_options());
        order
            .into_iter()
            .filter_map(|i| shown.get(i as usize))
            .map(|e| {
                Ok(GalleryItem {
                    uri: folder.join(&e.name)?,
                    name: e.display_name(),
                    size: e.size,
                    video: category_of(e) == FileCategory::Video,
                    mime: mime_of(e).unwrap_or_default(),
                })
            })
            .collect()
    }

    pub async fn viewer_preview(&self, uri: &Uri, size: u32) -> Result<Vec<u8>> {
        let provider = self.provider(&uri.location)?;
        let handle = provider.open_read(&uri.path, Lane::Interactive).await?;
        let head = read_all(handle.as_ref(), crate::thumbs::HEAD_BYTES).await?;
        let orientation = exif::orientation(&head);
        let Some(thumb) = exif::exif_thumbnail(&head) else {
            let Some((w, h)) = image_dimensions(handle.as_ref(), &head).await else {
                return Err(Error::new(ErrorKind::Unsupported, "image size unknown"));
            };
            let upright = if orientation >= 5 { (h, w) } else { (w, h) };
            return crate::thumbs::encode(&clear_shape(upright, size.min(SHAPE_SIDE)));
        };
        tokio::task::spawn_blocking(move || render_thumbnail(&thumb, size, orientation))
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, format!("thumbnail worker failed: {e}")))?
    }

    pub async fn shown_image(&self, uri: &Uri) -> Result<FullImage> {
        self.once_reached(uri, true, || self.full_image(uri)).await
    }

    pub async fn full_image(&self, uri: &Uri) -> Result<FullImage> {
        let provider = self.provider(&uri.location)?;
        let handle = provider.open_read(&uri.path, Lane::Interactive).await?;
        let size = handle.size();
        if size.is_some_and(too_large_to_show) {
            return Err(Error::new(ErrorKind::TooMuchMemory, "image too large to show"));
        }
        if let Some(hit) = self.shown_images.get(uri, size) {
            return Ok(hit);
        }
        let bytes = read_image(handle.as_ref()).await?;
        let orientation = exif::orientation(&bytes);
        let image = FullImage {
            bytes: Arc::new(bytes),
            orientation,
        };
        if size.is_some() {
            self.shown_images.put(uri, size, image.clone());
        }
        Ok(image)
    }

    pub fn shown_images(&self) -> &ShownImages {
        &self.shown_images
    }

    pub fn forget_shown_images(&self) {
        lock(&self.shown_images.0).clear();
    }

    pub(crate) fn forget_thumbnails(&self) {
        let dir = self.paths.thumbs_dir();
        let list = lock(PREVIEWS.get_or_init(Mutex::default));
        if let Some((_, p)) = list.iter().find(|(d, _)| *d == dir) {
            p.cache.clear();
        }
    }

    pub fn previews(&self, rt: &Handle) -> Result<Arc<Previews>> {
        let dir = self.paths.thumbs_dir();
        let mut list = lock(PREVIEWS.get_or_init(Mutex::default));
        if let Some((_, p)) = list.iter().find(|(d, _)| *d == dir) {
            return Ok(Arc::clone(p));
        }
        let max = THUMB_CACHE_BYTES;
        let previews = Arc::new(Previews {
            cache: ThumbnailCache::new(&dir, max)?,
            jobs: ThumbJobs::new(rt.clone()),
            pdf: PdfThumbs::default(),
            waiters: Mutex::default(),
            next_waiter: AtomicU64::new(1),
            last_cover: Mutex::default(),
        });
        list.push((dir, Arc::clone(&previews)));
        drop(list);
        Ok(previews)
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    struct Gated {
        data: Vec<u8>,
        calls: Mutex<Vec<(u64, usize)>>,
        called: tokio::sync::watch::Sender<usize>,
        gate: tokio::sync::Semaphore,
        hints: Mutex<Vec<(u64, u64)>>,
        fail_at: Mutex<Option<u64>>,
        missing: AtomicU64,
    }

    impl Gated {
        fn new(total: usize, permits: usize) -> Arc<Self> {
            Arc::new(Self {
                data: (0..total).map(|i| (i % 251).to_u8()).collect(),
                calls: Mutex::default(),
                called: tokio::sync::watch::channel(0).0,
                gate: tokio::sync::Semaphore::new(permits),
                hints: Mutex::default(),
                fail_at: Mutex::default(),
                missing: AtomicU64::default(),
            })
        }

        fn calls(&self) -> Vec<(u64, usize)> {
            self.calls.lock().unwrap().clone()
        }

        async fn until(&self, what: impl Fn(&[(u64, usize)]) -> bool) {
            let mut rx = self.called.subscribe();
            let wait = async {
                while !what(&self.calls()) {
                    rx.changed().await.unwrap();
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(10), wait)
                .await
                .expect("reads never got there");
        }
    }

    #[async_trait::async_trait]
    impl ReadHandle for Gated {
        fn size(&self) -> Option<u64> {
            Some(self.data.len() as u64 + self.missing.load(Ordering::Relaxed))
        }
        async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
            self.calls.lock().unwrap().push((offset, max));
            self.called.send_modify(|n| *n += 1);
            self.gate.acquire().await.unwrap().forget();
            if self.fail_at.lock().unwrap().take_if(|at| *at == offset).is_some() {
                return Err(Error::new(ErrorKind::ConnectionLost, "gone"));
            }
            let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.data.len());
            Ok(self.data[start..(start + max).min(self.data.len())].to_vec())
        }
        async fn read_ahead(&self, offset: u64, bytes: u64) -> Result<()> {
            self.hints.lock().unwrap().push((offset, bytes));
            Ok(())
        }
    }

    const OPEN: usize = tokio::sync::Semaphore::MAX_PERMITS;

    fn reach(calls: &[(u64, usize)]) -> u64 {
        calls.iter().map(|(at, len)| at + *len as u64).max().unwrap_or(0)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn playing_on_reads_only_what_the_background_fetch_already_has() {
        let h = Gated::new(12 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        assert_eq!(r.read(0, 4096).await.unwrap(), h.data[..4096]);
        let mut pos = 4096u64;
        while pos < 3 << 20 {
            h.until(|c| reach(c) >= (pos + (4 << 20)).min(12 << 20)).await;
            let got = r.read(pos, 23_000).await.unwrap();
            assert_eq!(got, h.data[pos.to_usize()..pos.to_usize() + 23_000]);
            pos += 23_000;
        }
        let calls = h.calls();
        assert_eq!(
            calls[0],
            (0, 256 << 10),
            "player waits only for a short first read"
        );
        let mut next = 256 << 10;
        for &(at, len) in &calls[1..] {
            assert_eq!(
                (at, len),
                (next, 512 << 10),
                "rest in pieces, in order, in the background"
            );
            next += len as u64;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            reach(&h.calls()) <= pos + (4 << 20) + (512 << 10),
            "fetch stops 4 MiB ahead of the player"
        );
        let hints = h.hints.lock().unwrap().clone();
        assert_eq!(
            hints,
            [(256 << 10, 4 << 20), ((256 << 10) + (4 << 20), 4 << 20)],
            "one hint per 4 MiB"
        );
    }

    #[tokio::test]
    async fn a_cached_read_takes_only_what_is_there_and_moves_the_fetch_on() {
        let h = Gated::new(12 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        assert_eq!(r.cached(0, 10), None, "nothing read yet");
        assert!(h.calls().is_empty(), "and the file is not asked");
        r.read(0, 4096).await.unwrap();
        h.until(|c| reach(c) >= 4096 + (4 << 20)).await;
        let seam = FIRST_BYTES - 10;
        assert_eq!(
            r.cached(seam as u64, 100).unwrap(),
            h.data[seam..seam + 100],
            "whole across two pieces"
        );
        let edge = reach(&h.calls()).to_usize() - 10;
        assert_eq!(r.cached(edge as u64, 100), None, "never a part of what was asked");
        let at = 3usize << 20;
        assert_eq!(r.cached(at as u64, 100).unwrap(), h.data[at..at + 100]);
        assert_eq!(r.cached(11 << 20, 10), None, "not fetched yet");
        h.until(|c| reach(c) >= at as u64 + 100 + (4 << 20)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_the_fetch_is_about_to_answer_waits_for_it() {
        let h = Gated::new(4 << 20, 1);
        let r = Arc::new(ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap());
        r.read(0, 4096).await.unwrap();
        h.until(|c| c.len() == 2).await;
        let at = FIRST_BYTES as u64 + 10;
        let reader = tokio::spawn({
            let r = Arc::clone(&r);
            async move { r.read(at, 100).await.unwrap() }
        });
        crate::wait::eventually("the read to wait for the fetch or read by itself", || {
            r.shared.changed.receiver_count() == 2 || h.calls().len() > 2
        })
        .await;
        h.gate.add_permits(1);
        let got = tokio::time::timeout(std::time::Duration::from_secs(10), reader)
            .await
            .expect("read waits for the fetch's piece")
            .unwrap();
        assert_eq!(got, h.data[at.to_usize()..at.to_usize() + 100]);
        assert!(!h.calls().contains(&(at, FIRST_BYTES)), "no second read of it");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_seek_reads_there_first_then_fetches_on_but_no_further_than_ahead() {
        let h = Gated::new(20 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 4096).await.unwrap();
        h.until(|c| c.len() >= 2).await;
        let at = 6u64 << 20;
        assert_eq!(
            r.read(at, 4096).await.unwrap(),
            h.data[at.to_usize()..at.to_usize() + 4096]
        );
        assert!(h.calls().contains(&(at, FIRST_BYTES)));
        let ahead = at + 4096 + READ_AHEAD_BYTES as u64;
        h.until(|c| reach(c) >= ahead).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(reach(&h.calls()) <= ahead + PIECE_BYTES as u64);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_piece_a_stopped_fetch_gets_late_is_not_kept() {
        let h = Gated::new(4 << 20, 1);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 4096).await.unwrap();
        h.until(|c| c.len() == 2).await;
        let f = lock(&r.shared.state).fetch.take().unwrap();
        lock(&r.shared.state).stop_fetch();
        h.gate.add_permits(1);
        f.task.await.unwrap();
        assert!(lock(&r.shared.state).find(FIRST_BYTES as u64, 1).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fetch_stops_at_an_early_end_of_file_and_never_asks_again() {
        let h = Gated::new(1 << 20, OPEN);
        h.missing.store(2 << 20, Ordering::Relaxed);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 10).await.unwrap();
        h.until(|c| c.iter().any(|c| c.0 == 1 << 20)).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(h.calls().iter().filter(|c| c.0 == 1 << 20).count(), 1);
        assert!(r.read(1 << 20, 10).await.unwrap().is_empty(), "file ends early");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_skip_past_the_piece_on_its_way_reads_at_once() {
        let h = Gated::new(4 << 20, 1);
        let r = Arc::new(ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap());
        r.read(0, 4096).await.unwrap();
        h.until(|c| c.len() == 2).await;
        let at = (FIRST_BYTES + PIECE_BYTES) as u64 + 10;
        let reader = tokio::spawn({
            let r = Arc::clone(&r);
            async move { r.read(at, 100).await.unwrap() }
        });
        h.until(|c| c.contains(&(at, FIRST_BYTES))).await;
        h.gate.add_permits(OPEN - 1);
        assert_eq!(reader.await.unwrap(), h.data[at.to_usize()..at.to_usize() + 100]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn played_bytes_are_dropped_once_6_mib_are_cached() {
        let h = Gated::new(12 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 10).await.unwrap();
        let fill = |upto: u64| {
            let (h, r) = (Arc::clone(&h), &r);
            async move {
                h.until(|c| reach(c) >= 4 << 20).await;
                r.read(upto - (4 << 20), 10).await.unwrap();
                h.until(|c| reach(c) >= upto).await;
            }
        };
        fill(5 << 20).await;
        r.read(0, 10).await.unwrap();
        assert_eq!(
            h.calls().iter().filter(|c| c.0 == 0).count(),
            1,
            "5.25 MiB cached: kept"
        );
        fill(7 << 20).await;
        let second = FIRST_BYTES as u64 + 10;
        r.read(second, 10).await.unwrap();
        assert!(
            h.calls().contains(&(second, FIRST_BYTES)),
            "7.25 MiB cached: oldest 1.25 MiB dropped"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_fetch_leaves_the_read_to_the_player() {
        let h = Gated::new(4 << 20, OPEN);
        *h.fail_at.lock().unwrap() = Some(FIRST_BYTES as u64);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 4096).await.unwrap();
        let at = FIRST_BYTES as u64;
        let got = tokio::time::timeout(std::time::Duration::from_secs(10), r.read(at, 10))
            .await
            .expect("no wait on a fetch that failed")
            .unwrap();
        assert_eq!(got, h.data[at.to_usize()..at.to_usize() + 10]);
        assert_eq!(
            h.calls().iter().filter(|c| c.0 == at).count(),
            2,
            "fetch's read, then the player's"
        );
        assert_eq!(r.failure(), None, "the player got its data");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_read_of_the_player_is_kept_for_it() {
        let h = Gated::new(4 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        *h.fail_at.lock().unwrap() = Some(0);
        assert_eq!(r.failure(), None);
        let err = r.read(0, 4096).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
        assert_eq!(r.failure().map(|e| e.kind), Some(ErrorKind::ConnectionLost));
        r.read(0, 4096).await.unwrap();
        assert_eq!(
            r.failure().map(|e| e.kind),
            Some(ErrorKind::ConnectionLost),
            "the player was already left without data"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_reader_stops_its_fetch() {
        let h = Gated::new(12 << 20, 1);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 4096).await.unwrap();
        h.until(|c| c.len() == 2).await;
        drop(r);
        h.gate.add_permits(OPEN - 1);
        crate::wait::eventually("the fetch to let go of the file", || Arc::strong_count(&h) == 1).await;
        assert_eq!(h.calls().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_media_read_comes_back_whole_and_short_only_at_the_end() {
        let total = 3 << 20;
        let h = Gated::new(total, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        assert_eq!(r.size(), total as u64);
        let big = r.read(5, (2 << 20) + 3).await.unwrap();
        assert_eq!(big, h.data[5..(2 << 20) + 8], "longer than any piece");
        h.until(|c| reach(c) == total as u64).await;
        let tail = r.read(total as u64 - 7, 100).await.unwrap();
        assert_eq!(tail, h.data[total - 7..], "short at the end only");
        assert!(r.read(total as u64, 10).await.unwrap().is_empty());
        assert!(r.read(0, 0).await.unwrap().is_empty());
        assert_eq!(r.read(0, 3).await.unwrap(), h.data[..3]);
    }

    #[tokio::test]
    async fn the_media_reader_needs_a_known_size() {
        struct Unsized;
        #[async_trait::async_trait]
        impl ReadHandle for Unsized {
            fn size(&self) -> Option<u64> {
                None
            }
            async fn read_at(&self, _: u64, _: usize) -> Result<Vec<u8>> {
                Ok(Vec::new())
            }
        }
        let err = ReadAhead::new(Arc::new(Unsized)).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn thumb_ids_parse_and_clamp() {
        let t = parse_thumb_id("lautta://nv-a/p/a%20b.jpg?size=128").unwrap();
        assert_eq!(t.uri.to_string(), "lautta://nv-a/p/a%20b.jpg");
        assert_eq!((t.size, t.cached), (128, false));
        assert_eq!(
            parse_thumb_id("lautta://nv-a/x.jpg?size=1").unwrap().size,
            MIN_THUMB
        );
        assert_eq!(
            parse_thumb_id("lautta://nv-a/x.jpg?size=99999").unwrap().size,
            MAX_THUMB
        );
        assert_eq!(t.stamp, None);
        let t = parse_thumb_id("lautta://nv-a/p/a%20b.jpg#7.9.65?size=128").unwrap();
        assert_eq!(t.uri.name(), Some(&b"a b.jpg"[..]));
        assert_eq!(t.stamp, Stamp::parse("7.9.65"));
        let t = parse_thumb_id("lautta://nv-a/x.jpg#@7?size=128").unwrap();
        assert_eq!((t.uri.name(), t.stamp), (Some(&b"x.jpg"[..]), None));
        assert!(parse_thumb_id("lautta://nv-a/x.jpg").is_none());
        assert!(parse_thumb_id("lautta://nv-a/x.jpg?size=big").is_none());
        assert!(parse_thumb_id("http://x/y?size=3").is_none());
    }

    struct Zeros(u64);

    #[async_trait::async_trait]
    impl ReadHandle for Zeros {
        fn size(&self) -> Option<u64> {
            None
        }
        async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
            let left = usize::try_from(self.0.saturating_sub(offset)).unwrap_or(usize::MAX);
            Ok(vec![0; left.min(max)])
        }
    }

    #[tokio::test]
    async fn an_image_of_unknown_size_is_read_whole_up_to_a_hundred_megabytes() {
        let bytes = read_image(&Zeros(100_000_000)).await.unwrap();
        assert_eq!(bytes.len(), 100_000_000);
    }

    #[tokio::test]
    async fn an_image_of_unknown_size_past_the_limit_needs_more_memory() {
        let err = read_image(&Zeros(100_000_001)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::TooMuchMemory);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_was_just_played_stays_cached_while_the_fetch_moves_on() {
        let h = Gated::new(12 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        r.read(0, 4096).await.unwrap();
        h.until(|c| reach(c) >= 4096 + (4 << 20)).await;
        let played = 3usize << 19;
        assert_eq!(r.cached(0, played).unwrap(), h.data[..played]);
        h.until(|c| reach(c) >= played as u64 + (4 << 20)).await;
        assert_eq!(r.cached(0, 10).unwrap(), h.data[..10]);
    }

    #[tokio::test]
    async fn a_read_near_the_end_asks_only_for_what_is_left() {
        let h = Gated::new(1 << 20, OPEN);
        let r = ReadAhead::new(Arc::<Gated>::clone(&h)).unwrap();
        let at = (1u64 << 20) - 100;
        assert_eq!(r.read(at, 1000).await.unwrap(), h.data[at.to_usize()..]);
        assert_eq!(h.calls(), [(at, 100)]);
    }

    #[test]
    fn images_up_to_the_limit_are_shown() {
        assert!(!too_large_to_show(MAX_FULL_IMAGE_BYTES));
        assert!(too_large_to_show(MAX_FULL_IMAGE_BYTES + 1));
    }

    #[test]
    fn shown_images_stay_within_their_byte_budget() {
        let shown = ShownImages::default();
        let third = SHOWN_IMAGES_BYTES / 3 + 1;
        let img = |n: usize| FullImage {
            bytes: Arc::new(vec![0; n]),
            orientation: 1,
        };
        let u = |s: &str| Uri::parse(&format!("lautta://nv-a/{s}")).unwrap();
        assert!(shown.is_empty());
        shown.put(&u("photo"), Some(1), img(20_000_000));
        assert!(!shown.is_empty());
        assert_eq!(shown.len(), 1, "a 20 MB photo is kept");
        shown.put(&u("big"), Some(1), img(SHOWN_IMAGES_BYTES + 1));
        assert!(
            shown.get(&u("big"), Some(1)).is_none(),
            "larger than the budget: not kept"
        );
        shown.0.lock().unwrap().clear();
        shown.put(&u("exact"), Some(1), img(SHOWN_IMAGES_BYTES));
        assert_eq!(shown.len(), 1, "exactly the budget fits");
        for name in ["a", "b", "c"] {
            shown.put(&u(name), Some(1), img(third));
        }
        assert_eq!(shown.len(), 2, "third one would pass the budget");
        assert!(shown.get(&u("a"), Some(1)).is_none(), "oldest went");
        assert!(shown.get(&u("c"), Some(1)).is_some());
        assert!(
            shown.get(&u("c"), Some(2)).is_none(),
            "other size is another file"
        );
        shown.put(&u("b"), Some(1), img(1));
        assert_eq!(shown.len(), 2, "same image replaced, not doubled");
    }

    #[test]
    fn thumb_ids_may_ask_for_the_cache_only() {
        let t = parse_thumb_id("lautta://nv-a/x.jpg?size=1024&cached=1").unwrap();
        assert_eq!((t.size, t.cached, t.embedded), (1024, true, false));
        let plain = parse_thumb_id("lautta://nv-a/x.jpg?size=64").unwrap();
        assert_eq!((plain.cached, plain.embedded), (false, false));
        assert!(parse_thumb_id("lautta://nv-a/x.jpg?size=64&cached=0").is_none());
        assert!(parse_thumb_id("lautta://nv-a/x.jpg?size=64&other=1").is_none());
        assert!(parse_thumb_id("lautta://nv-a/x.jpg?cached=1&size=64").is_none());
    }

    #[test]
    fn thumb_ids_may_ask_for_the_embedded_thumbnail_only() {
        let t = parse_thumb_id("lautta://nv-a/x.jpg?size=1024&embedded=1").unwrap();
        assert_eq!((t.size, t.cached, t.embedded), (1024, false, true));
        assert!(parse_thumb_id("lautta://nv-a/x.jpg?size=64&embedded=0").is_none());
    }

    const SCREEN: (u32, u32) = (1080, 2280);

    #[test]
    fn viewer_decodes_jpegs_at_the_libjpeg_step_that_covers_the_screen() {
        assert_eq!(
            decode_size((4000, 3000), SCREEN, true),
            Some((2000, 1500)),
            "12 MP: half"
        );
        assert_eq!(
            decode_size((3000, 4000), SCREEN, true),
            Some((1500, 2000)),
            "portrait file"
        );
        assert_eq!(
            decode_size((8160, 6120), SCREEN, true),
            Some((2040, 1530)),
            "50 MP: quarter"
        );
        assert_eq!(
            decode_size((12000, 9000), SCREEN, true),
            Some((1500, 1125)),
            "108 MP: eighth"
        );
        assert_eq!(
            decode_size((11520, 8640), SCREEN, true),
            Some((1440, 1080)),
            "eighth just covers"
        );
        assert_eq!(
            decode_size((11519, 8639), SCREEN, true),
            Some((2879, 2159)),
            "eighth too small"
        );
        assert_eq!(
            decode_size((11523, 8640), SCREEN, true),
            Some((2880, 2160)),
            "eighth one column short"
        );
        assert_eq!(
            decode_size((18240, 8001), SCREEN, true),
            Some((4560, 2000)),
            "eighth one row short"
        );
        assert_eq!(decode_size((4000, 2250), SCREEN, true), Some((2000, 1125)));
        assert_eq!(decode_size((8000, 2000), SCREEN, true), Some((4000, 1000)));
    }

    #[test]
    fn viewer_decodes_at_the_fit_when_no_step_covers_it_or_not_jpeg() {
        assert_eq!(
            decode_size((3000, 4000), SCREEN, false),
            Some((1080, 1440)),
            "portrait fits the width"
        );
        assert_eq!(
            decode_size((1000, 8000), SCREEN, false),
            Some((285, 2280)),
            "tall panorama fits the height"
        );
        assert_eq!(
            decode_size((2000, 1500), SCREEN, true),
            Some((1440, 1080)),
            "half too small"
        );
        assert_eq!(
            decode_size((4000, 3000), SCREEN, false),
            Some((1440, 1080)),
            "PNG scales after"
        );
        assert_eq!(
            decode_size((4001, 3000), SCREEN, false),
            Some((1441, 1080)),
            "rounded up"
        );
    }

    #[test]
    fn viewer_never_scales_images_up() {
        assert_eq!(decode_size((1440, 1080), SCREEN, true), None, "exact fit");
        assert_eq!(decode_size((800, 600), SCREEN, true), None);
        assert_eq!(decode_size((0, 600), SCREEN, true), None);
        assert_eq!(decode_size((800, 0), SCREEN, true), None);
        assert_eq!(decode_size((4000, 2), SCREEN, false), None, "fit needs every row");
        assert_eq!(decode_size((800, 600), (0, 2280), true), None);
        assert_eq!(decode_size((800, 600), (1080, 0), true), None);
    }

    fn encoded(w: u32, h: u32, format: image::ImageFormat) -> Vec<u8> {
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(w, h));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn viewer_decode_size_reads_dimensions_and_format_from_the_file() {
        let screen = (108, 228);
        let jpeg = encoded(800, 600, image::ImageFormat::Jpeg);
        assert_eq!(viewer_decode_size(&jpeg, screen), Some((200, 150)));
        let png = encoded(800, 600, image::ImageFormat::Png);
        assert_eq!(viewer_decode_size(&png, screen), Some((144, 108)));
        assert_eq!(viewer_decode_size(b"not an image", screen), None);
    }

    #[test]
    fn image_ids_accept_an_extra_percent_encoding() {
        let plain = parse_image_uri("lautta://user-pictures/a%20b.jpg").unwrap();
        let wrapped = parse_image_uri("lautta%3A%2F%2Fuser-pictures%2Fa%2520b.jpg").unwrap();
        assert_eq!(plain, wrapped);
        assert!(parse_image_uri("nonsense").is_none());
    }
}
