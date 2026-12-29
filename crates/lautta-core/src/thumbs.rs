// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::{Entry, EntryFlags};
use crate::error::{Error, ErrorKind, Result};
use crate::mime::{category_of, mime_of, shows_in_app, FileCategory};
use crate::num::At as _;
use crate::num::Num as _;
use crate::preview::exif;
use crate::provider::{read_all, ReadHandle};
use crate::settings::Settings;
use crate::thumbs_embedded::embedded_preview;
use crate::uri::Uri;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GrayImage, ImageFormat, ImageReader, RgbImage, RgbaImage};
use image_webp::WebPDecoder;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

pub const HEAD_BYTES: u64 = 64 * 1024;
pub const MAX_SVG_THUMB_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_REMOTE_THUMB_BYTES: u64 = 20_000_000;
pub const THUMB_CACHE_BYTES: u64 = 200_000_000;
const _: () = assert!(MAX_REMOTE_THUMB_BYTES <= lautta_pdf::MAX_PDF_BYTES);
const _: () = assert!(MAX_SVG_THUMB_BYTES <= MAX_REMOTE_THUMB_BYTES);
const SVG_MIME: &str = "image/svg+xml";
const MAX_PIXELS: u64 = 64_000_000;
const JPEG_QUALITY: u8 = 85;
pub const MAX_IN_FLIGHT_PER_LOCATION: usize = 2;
const LARGEST_THUMB: u32 = 1024;
pub const THUMB_SIZES: [u32; 4] = [128, 256, 512, LARGEST_THUMB];

#[must_use]
pub fn thumb_bucket(size: u32) -> u32 {
    THUMB_SIZES
        .into_iter()
        .find(|b| *b >= size)
        .unwrap_or(LARGEST_THUMB)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbSource {
    Icon,
    System,
    App,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbSettings {
    pub remote: bool,
}

impl ThumbSettings {
    #[must_use]
    pub fn new(s: &Settings) -> Self {
        Self {
            remote: s.thumbnails_remote,
        }
    }
}

#[must_use]
pub fn thumbnail_source(entry: &Entry, local: bool, shown: bool, set: &ThumbSettings) -> ThumbSource {
    if !shown || entry.is_special() || entry.flags.contains(EntryFlags::NOT_ACCESSIBLE) {
        return ThumbSource::Icon;
    }
    if embedded_preview(entry).is_some() {
        return if local || set.remote {
            ThumbSource::App
        } else {
            ThumbSource::Icon
        };
    }
    if !shows_in_app(&mime_of(entry).unwrap_or_default()) {
        return ThumbSource::Icon;
    }
    match (category_of(entry), local) {
        (FileCategory::Text | FileCategory::Code | FileCategory::Markdown, _)
            if (local || set.remote) && entry.size != Some(0) =>
        {
            ThumbSource::Text
        }
        (FileCategory::Image, true) if is_svg(entry) => ThumbSource::App,
        (FileCategory::Image | FileCategory::Video | FileCategory::Pdf, true) => ThumbSource::System,
        (FileCategory::Audio, _) if local || set.remote => ThumbSource::App,
        (FileCategory::Image, false) if set.remote => ThumbSource::App,
        (FileCategory::Pdf, false)
            if set.remote && entry.size.is_none_or(|s| s <= MAX_REMOTE_THUMB_BYTES) =>
        {
            ThumbSource::App
        }
        _ => ThumbSource::Icon,
    }
}

#[must_use]
pub fn is_svg(entry: &Entry) -> bool {
    mime_of(entry).as_deref() == Some(SVG_MIME)
}

#[must_use]
pub fn app_thumbnail_url(uri: &Uri) -> String {
    format!("image://lautta-thumb/{uri}")
}

#[must_use]
pub fn thumb_key(uri: &str, size: u32, mtime_ms: Option<i64>, etag: Option<&[u8]>) -> String {
    let mut h = Sha256::new();
    h.update((uri.len() as u64).to_le_bytes());
    h.update(uri.as_bytes());
    h.update(size.to_le_bytes());
    h.update(mtime_ms.map_or([0u8; 9], |m| {
        let mut b = [1u8; 9];
        b[1..].copy_from_slice(&m.to_le_bytes());
        b
    }));
    h.update(
        etag.map_or(0u64, |e| (e.len() as u64).saturating_add(1))
            .to_le_bytes(),
    );
    h.update(etag.unwrap_or_default());
    hex::encode(h.finalize())
}

fn thumb_error(msg: &str) -> Error {
    Error::new(ErrorKind::Unsupported, msg)
}

#[must_use]
pub fn apply_orientation(img: DynamicImage, orientation: u8) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

pub(crate) fn encode(img: &DynamicImage) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    let result = if img.color().has_alpha() {
        img.write_to(&mut out, ImageFormat::Png)
    } else {
        img.to_rgb8()
            .write_with_encoder(JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY))
    };
    result.map_err(|e| thumb_error(&format!("cannot encode thumbnail: {e}")))?;
    Ok(out.into_inner())
}

fn gif_rows(height: usize, interlaced: bool) -> Vec<usize> {
    if !interlaced {
        return (0..height).collect();
    }
    [(0, 8), (4, 8), (2, 4), (1, 2)]
        .into_iter()
        .flat_map(|(start, step)| (start..height).step_by(step))
        .collect()
}

fn gif_error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> image::ImageError {
    image::ImageError::Decoding(image::error::DecodingError::new(ImageFormat::Gif.into(), e))
}

fn decode_gif(bytes: &[u8]) -> image::ImageResult<DynamicImage> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(bytes).map_err(gif_error)?;
    let mut screen = RgbaImage::new(u32::from(decoder.width()), u32::from(decoder.height()));
    let frame = decoder
        .next_frame_info()
        .map_err(gif_error)?
        .ok_or_else(|| gif_error("no image in file"))?;
    let (left, top, width, height) = (frame.left, frame.top, frame.width, frame.height);
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_PIXELS {
        return Err(too_many_pixels());
    }
    let line = usize::from(width) * 4;
    let mut pixels = vec![0u8; line.saturating_mul(usize::from(height))];
    for row in gif_rows(usize::from(height), frame.interlaced) {
        if !decoder
            .fill_buffer(
                pixels
                    .get_mut(row.saturating_mul(line)..row.saturating_add(1).saturating_mul(line))
                    .unwrap_or_default(),
            )
            .map_err(gif_error)?
        {
            break;
        }
    }
    let frame = RgbaImage::from_raw(u32::from(width), u32::from(height), pixels)
        .ok_or_else(|| gif_error("frame buffer does not fit its size"))?;
    image::imageops::replace(&mut screen, &frame, i64::from(left), i64::from(top));
    Ok(DynamicImage::ImageRgba8(screen))
}

fn webp_error(e: impl std::fmt::Display) -> image::ImageError {
    image::ImageError::Decoding(image::error::DecodingError::new(
        ImageFormat::WebP.into(),
        e.to_string(),
    ))
}

fn too_many_pixels() -> image::ImageError {
    image::ImageError::Limits(image::error::LimitError::from_kind(
        image::error::LimitErrorKind::DimensionError,
    ))
}

fn decode_webp(bytes: &[u8]) -> image::ImageResult<DynamicImage> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(webp_error)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_PIXELS {
        return Err(too_many_pixels());
    }
    let size = decoder
        .output_buffer_size()
        .ok_or_else(|| webp_error("image size overflows"))?;
    let mut pixels = vec![0u8; size];
    decoder.read_image(&mut pixels).map_err(webp_error)?;
    let image = if decoder.has_alpha() {
        RgbaImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgba8)
    } else {
        RgbImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgb8)
    };
    image.ok_or_else(|| webp_error("pixel buffer does not match the image size"))
}

fn dimensions(bytes: &[u8]) -> image::ImageResult<(u32, u32)> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    if reader.format() == Some(ImageFormat::WebP) {
        return WebPDecoder::new(Cursor::new(bytes))
            .map(|d| d.dimensions())
            .map_err(webp_error);
    }
    reader.into_dimensions()
}

fn decode_at_least(bytes: &[u8], target: u32) -> image::ImageResult<DynamicImage> {
    match image::guess_format(bytes)? {
        ImageFormat::Jpeg => {}
        ImageFormat::Gif => return decode_gif(bytes),
        ImageFormat::WebP => return decode_webp(bytes),
        _ => return image::load_from_memory(bytes),
    }
    decode_jpeg_scaled(bytes, target)
}

fn jpeg_error(e: jpeg_decoder::Error) -> image::ImageError {
    image::ImageError::Decoding(image::error::DecodingError::new(ImageFormat::Jpeg.into(), e))
}

fn cmyk_to_rgb(cmyk: &[u8]) -> Vec<u8> {
    cmyk.chunks_exact(4)
        .flat_map(|p| {
            let k = 255_u16.saturating_sub(u16::from(p.at(3)));
            [p.at(0), p.at(1), p.at(2)].map(|c| {
                u8::try_from(
                    255_u16
                        .saturating_sub(u16::from(c))
                        .saturating_mul(k)
                        .checked_div(255)
                        .unwrap_or(0),
                )
                .unwrap_or(u8::MAX)
            })
        })
        .collect()
}

pub(crate) fn decode_jpeg_scaled(bytes: &[u8], target: u32) -> image::ImageResult<DynamicImage> {
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    let side = u16::try_from(target).unwrap_or(u16::MAX);
    let (width, height) = decoder.scale(side, side).map_err(jpeg_error)?;
    let pixels = decoder.decode().map_err(jpeg_error)?;
    let format = decoder.info().map(|info| info.pixel_format);
    let (width, height) = (u32::from(width), u32::from(height));
    let image = match format {
        Some(jpeg_decoder::PixelFormat::L8) => {
            GrayImage::from_raw(width, height, pixels).map(DynamicImage::ImageLuma8)
        }
        Some(jpeg_decoder::PixelFormat::L16) => {
            let luma = pixels
                .chunks_exact(2)
                .map(|p| u16::from_ne_bytes([p.at(0), p.at(1)]))
                .collect();
            image::ImageBuffer::from_raw(width, height, luma).map(DynamicImage::ImageLuma16)
        }
        Some(jpeg_decoder::PixelFormat::RGB24) => {
            RgbImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgb8)
        }
        Some(jpeg_decoder::PixelFormat::CMYK32) => {
            RgbImage::from_raw(width, height, cmyk_to_rgb(&pixels)).map(DynamicImage::ImageRgb8)
        }
        None => None,
    };
    image.ok_or_else(|| {
        jpeg_error(jpeg_decoder::Error::Format(
            "pixels do not fill the picture".into(),
        ))
    })
}

const MAX_STRETCH: u64 = 4;

fn longer_side((w, h): (u32, u32), target: u32) -> u32 {
    let (long, short) = (u64::from(w.max(h)), u64::from(w.min(h)).max(1));
    let target = u64::from(target);
    let side = target
        .saturating_mul(3)
        .saturating_mul(long)
        .checked_div(short.saturating_mul(4))
        .unwrap_or(0)
        .clamp(target, MAX_STRETCH * target);
    u32::try_from(side).unwrap_or(u32::MAX)
}

pub fn render_thumbnail(bytes: &[u8], target: u32, orientation: u8) -> Result<Vec<u8>> {
    let target = target.max(1);
    let (w, h) = dimensions(bytes).map_err(|e| thumb_error(&format!("not a decodable image: {e}")))?;
    if u64::from(w).saturating_mul(u64::from(h)) > MAX_PIXELS {
        return Err(thumb_error("image too large to thumbnail"));
    }
    let target = longer_side((w, h), target);
    let img =
        decode_at_least(bytes, target).map_err(|e| thumb_error(&format!("not a decodable image: {e}")))?;
    let img = if img.width() > target || img.height() > target {
        img.resize(target, target, FilterType::CatmullRom)
    } else {
        img
    };
    encode(&apply_orientation(img, orientation))
}

pub const GLOW_SIDE: u32 = 48;

pub fn render_glow(cover: &[u8]) -> Result<Vec<u8>> {
    let img =
        decode_at_least(cover, GLOW_SIDE).map_err(|e| thumb_error(&format!("not a decodable image: {e}")))?;
    let small = img.resize_exact(GLOW_SIDE, GLOW_SIDE, FilterType::Triangle);
    let soft = image::imageops::blur(&small.to_rgb8(), GLOW_SIDE.to_f32() / 12.0);
    encode(&DynamicImage::ImageRgb8(soft))
}

async fn render_off_thread(bytes: Vec<u8>, target_size: u32, orientation: u8) -> Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || render_thumbnail(&bytes, target_size, orientation))
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, format!("thumbnail worker failed: {e}")))?
}

pub(crate) fn covers(preview: &[u8], target_size: u32) -> bool {
    dimensions(preview).is_ok_and(|(w, h)| w.max(h) >= target_size && w.min(h) >= target_size / 2)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteThumb {
    pub bytes: Vec<u8>,
    pub stand_in: bool,
}

pub async fn remote_thumb(handle: &dyn ReadHandle, target_size: u32, max_bytes: u64) -> Result<RemoteThumb> {
    let head = read_all(handle, HEAD_BYTES).await?;
    let orientation = exif::orientation(&head);
    let preview = exif::exif_thumbnail(&head);
    if let Some(thumb) = preview.as_ref().filter(|t| covers(t, target_size)) {
        if let Ok(bytes) = render_off_thread(thumb.clone(), target_size, orientation).await {
            return Ok(RemoteThumb {
                bytes,
                stand_in: false,
            });
        }
    }
    match full_thumbnail(handle, target_size, max_bytes).await {
        Ok(bytes) => Ok(RemoteThumb {
            bytes,
            stand_in: false,
        }),
        Err(e) => match preview {
            Some(thumb) => render_off_thread(thumb, target_size, orientation)
                .await
                .map(|bytes| RemoteThumb {
                    bytes,
                    stand_in: true,
                })
                .map_err(|_cause| e),
            None => Err(e),
        },
    }
}

async fn full_thumbnail(handle: &dyn ReadHandle, target_size: u32, max_bytes: u64) -> Result<Vec<u8>> {
    if handle.size().is_some_and(|s| s > max_bytes) {
        return Err(thumb_error("file too large for a remote thumbnail"));
    }
    let bytes = read_all(handle, max_bytes.saturating_add(1)).await?;
    if bytes.len() as u64 > max_bytes {
        return Err(thumb_error("file too large for a remote thumbnail"));
    }
    let orientation = exif::orientation(&bytes);
    render_off_thread(bytes, target_size, orientation).await
}

#[derive(Default)]
struct CacheIndex {
    entries: HashMap<String, (u64, u64)>,
    order: BTreeMap<u64, String>,
    total: u64,
    next_seq: u64,
}

impl CacheIndex {
    fn touch(&mut self, key: &str) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        self.order.remove(&entry.1);
        entry.1 = self.next_seq;
        self.order.insert(self.next_seq, key.to_owned());
        self.next_seq = self.next_seq.saturating_add(1);
        true
    }

    fn insert(&mut self, key: &str, size: u64) {
        self.remove(key);
        self.entries.insert(key.to_owned(), (size, self.next_seq));
        self.order.insert(self.next_seq, key.to_owned());
        self.next_seq = self.next_seq.saturating_add(1);
        self.total = self.total.saturating_add(size);
    }

    fn remove(&mut self, key: &str) {
        if let Some((size, seq)) = self.entries.remove(key) {
            self.order.remove(&seq);
            self.total = self.total.saturating_sub(size);
        }
    }

    fn oldest(&self) -> Option<String> {
        self.order.values().next().cloned()
    }
}

pub struct ThumbnailCache {
    dir: PathBuf,
    max_bytes: u64,
    index: Mutex<CacheIndex>,
}

crate::opaque_debug!(ThumbnailCache);

impl ThumbnailCache {
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let mut found: Vec<(std::time::SystemTime, String, u64)> = Vec::new();
        for item in std::fs::read_dir(&dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if name.ends_with(".tmp") {
                std::fs::remove_file(item.path()).ok();
                continue;
            }
            let Some(key) = name.strip_suffix(".thumb") else {
                continue;
            };
            let meta = item.metadata()?;
            let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            found.push((mtime, key.to_owned(), meta.len()));
        }
        found.sort();
        let mut index = CacheIndex::default();
        for (_, key, size) in found {
            index.insert(&key, size);
        }
        let cache = Self {
            dir,
            max_bytes,
            index: Mutex::new(index),
        };
        cache.evict_to_budget(0);
        Ok(cache)
    }

    fn lock(&self) -> MutexGuard<'_, CacheIndex> {
        match self.index.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn file(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.thumb"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> u64 {
        self.lock().total
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, key: &str) -> bool {
        self.lock().entries.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        if !valid_key(key) || !self.lock().touch(key) {
            return None;
        }
        if let Ok(data) = std::fs::read(self.file(key)) {
            Some(data)
        } else {
            self.lock().remove(key);
            None
        }
    }

    pub fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        if !valid_key(key) {
            return Err(Error::new(ErrorKind::InvalidArgument, "bad thumbnail key"));
        }
        if data.len() as u64 > self.max_bytes() {
            return Ok(());
        }
        let tmp = self.dir.join(format!("{key}.tmp"));
        if let Err(e) = std::fs::write(&tmp, data).and_then(|()| std::fs::rename(&tmp, self.file(key))) {
            std::fs::remove_file(&tmp).ok();
            return Err(e.into());
        }
        self.lock().insert(key, data.len() as u64);
        self.evict_to_budget(0);
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn clear(&self) {
        let mut index = self.lock();
        index.entries.clear();
        index.order.clear();
        index.total = 0;
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            log::warn!("thumbnail folder not made again: {e}");
        }
    }

    pub fn remove(&self, key: &str) {
        if valid_key(key) {
            self.lock().remove(key);
            std::fs::remove_file(self.file(key)).ok();
        }
    }

    fn evict_to_budget(&self, reserve: u64) {
        loop {
            let victim = {
                let mut index = self.lock();
                if index.total.saturating_add(reserve) <= self.max_bytes() {
                    return;
                }
                let Some(key) = index.oldest() else {
                    return;
                };
                index.remove(&key);
                key
            };
            std::fs::remove_file(self.file(&victim)).ok();
        }
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

struct Pending {
    key: String,
    job: Job,
}

#[derive(Default)]
struct LocationJobs {
    running: HashMap<String, futures_util::future::AbortHandle>,
    pending: VecDeque<Pending>,
}

#[derive(Default)]
struct JobState {
    locations: HashMap<String, LocationJobs>,
    keys: HashMap<String, String>,
}

type SharedJobs = Arc<Mutex<JobState>>;

fn lock_jobs(state: &SharedJobs) -> MutexGuard<'_, JobState> {
    match state.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

struct SlotGuard {
    state: SharedJobs,
    rt: tokio::runtime::Handle,
    location: String,
    key: String,
    started: bool,
}

impl Drop for SlotGuard {
    #[allow(clippy::significant_drop_tightening)]
    fn drop(&mut self) {
        if !self.started {
            return;
        }
        let mut st = lock_jobs(&self.state);
        st.keys.remove(&self.key);
        if let Some(loc) = st.locations.get_mut(&self.location) {
            loc.running.remove(&self.key);
        }
        pump(&mut st, &self.state, &self.rt, &self.location);
    }
}

fn pump(st: &mut JobState, shared: &SharedJobs, rt: &tokio::runtime::Handle, location: &str) {
    let Some(loc) = st.locations.get_mut(location) else {
        return;
    };
    while loc.running.len() < MAX_IN_FLIGHT_PER_LOCATION {
        let Some(next) = loc.pending.pop_front() else {
            break;
        };
        let mut guard = SlotGuard {
            state: Arc::clone(shared),
            rt: rt.clone(),
            location: location.to_owned(),
            key: next.key.clone(),
            started: false,
        };
        let (job, abort) = futures_util::future::abortable(next.job);
        rt.spawn(async move {
            guard.started = true;
            let _slot = guard;
            job.await.ok();
        });
        loc.running.insert(next.key, abort);
    }
    if loc.running.is_empty() && loc.pending.is_empty() {
        st.locations.remove(location);
    }
}

#[derive(Clone)]
pub struct ThumbJobs {
    state: SharedJobs,
    rt: tokio::runtime::Handle,
}

crate::opaque_debug!(ThumbJobs);

impl ThumbJobs {
    #[must_use]
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self {
            state: Arc::default(),
            rt,
        }
    }

    #[must_use]
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.rt
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn request(&self, key: &str, location: &str, job: impl Future<Output = ()> + Send + 'static) -> bool {
        let mut st = lock_jobs(&self.state);
        if st.keys.contains_key(key) {
            return false;
        }
        st.keys.insert(key.to_owned(), location.to_owned());
        st.locations
            .entry(location.to_owned())
            .or_default()
            .pending
            .push_front(Pending {
                key: key.to_owned(),
                job: Box::pin(job),
            });
        pump(&mut st, &self.state, &self.rt, location);
        true
    }

    #[allow(clippy::must_use_candidate)]
    pub fn cancel(&self, key: &str) -> bool {
        let aborted = {
            let mut st = lock_jobs(&self.state);
            let Some(location) = st.keys.get(key).cloned() else {
                return false;
            };
            let loc = st.locations.entry(location).or_default();
            if let Some(at) = loc.pending.iter().position(|p| p.key == key) {
                loc.pending.remove(at);
                st.keys.remove(key);
                drop(st);
                None
            } else {
                loc.running.get(key).cloned()
            }
        };
        if let Some(handle) = aborted {
            handle.abort();
        }
        true
    }

    #[must_use]
    pub fn queued(&self, location: &str) -> usize {
        lock_jobs(&self.state)
            .locations
            .get(location)
            .map_or(0, |l| l.pending.len())
    }

    #[must_use]
    pub fn running(&self, location: &str) -> usize {
        lock_jobs(&self.state)
            .locations
            .get(location)
            .map_or(0, |l| l.running.len())
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::preview::exif::testutil;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::{Lane, Provider};
    use crate::vpath::VPath;
    use crate::wait::eventually;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::{oneshot, Notify};

    fn jpeg_of(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb(color)));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    fn png_of(w: u32, h: u32) -> Vec<u8> {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, Rgba([10, 20, 30, 128])));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn dims(bytes: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory(bytes).unwrap();
        (img.width(), img.height())
    }

    const LIMIT: u64 = 20 * 1000 * 1000;

    async fn remote_thumbnail(handle: &dyn ReadHandle, target_size: u32, max_bytes: u64) -> Result<Vec<u8>> {
        remote_thumb(handle, target_size, max_bytes)
            .await
            .map(|t| t.bytes)
    }

    async fn handle_for(data: &[u8]) -> Box<dyn ReadHandle> {
        let mem = MemoryProvider::default();
        mem.add_file("img", data, 0);
        mem.open_read(&VPath::parse(b"img").unwrap_or_default(), Lane::Interactive)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn decode_resize_keeps_aspect_ratio() {
        let src = jpeg_of(400, 300, [200, 30, 30]);
        let out = remote_thumbnail(handle_for(&src).await.as_ref(), 100, LIMIT)
            .await
            .unwrap();
        assert_eq!(dims(&out), (100, 75));
        assert_eq!(&out[..2], [0xFF, 0xD8], "photo without alpha comes back as JPEG");
        let tall = jpeg_of(225, 300, [0, 0, 200]);
        let out = remote_thumbnail(handle_for(&tall).await.as_ref(), 150, LIMIT)
            .await
            .unwrap();
        assert_eq!(dims(&out), (113, 150));
    }

    #[tokio::test]
    async fn small_images_are_not_upscaled_and_alpha_stays_png() {
        let out = remote_thumbnail(handle_for(&png_of(40, 20)).await.as_ref(), 256, LIMIT)
            .await
            .unwrap();
        assert_eq!(dims(&out), (40, 20));
        assert_eq!(&out[..4], [0x89, b'P', b'N', b'G']);
        let rgba = image::load_from_memory(&out).unwrap().to_rgba8();
        assert_eq!(rgba.get_pixel(0, 0).0[3], 128, "alpha is preserved");
    }

    #[tokio::test]
    async fn exif_orientation_is_applied_to_decoded_images() {
        let spec = testutil::Spec {
            orientation: Some(6),
            thumbnail: None,
            gps: false,
        };
        let src = testutil::with_exif(&jpeg_of(400, 300, [10, 200, 10]), &spec);
        let out = remote_thumbnail(handle_for(&src).await.as_ref(), 100, LIMIT)
            .await
            .unwrap();
        assert_eq!(dims(&out), (75, 100), "rotated by 90 degrees");
    }

    #[test]
    fn every_orientation_maps_pixels_correctly() {
        let mut img = RgbImage::new(2, 1);
        img.put_pixel(0, 0, Rgb([255, 0, 0]));
        img.put_pixel(1, 0, Rgb([0, 0, 255]));
        let img = DynamicImage::ImageRgb8(img);
        let px = |o: u8| {
            let out = apply_orientation(img.clone(), o).to_rgb8();
            let first = out.get_pixel(0, 0).0;
            let last = out.get_pixel(out.width() - 1, out.height() - 1).0;
            (out.width(), out.height(), first, last)
        };
        let (red, blue) = ([255, 0, 0], [0, 0, 255]);
        assert_eq!(px(1), (2, 1, red, blue));
        assert_eq!(px(2), (2, 1, blue, red), "mirror");
        assert_eq!(px(3), (2, 1, blue, red), "rotate 180");
        assert_eq!(px(4), (2, 1, red, blue), "flip vertically");
        assert_eq!(px(5), (1, 2, red, blue), "transpose");
        assert_eq!(px(6), (1, 2, red, blue), "90 clockwise: left goes to top");
        assert_eq!(px(7), (1, 2, blue, red), "transverse");
        assert_eq!(
            px(8),
            (1, 2, blue, red),
            "90 counter-clockwise: left goes to bottom"
        );
        assert_eq!(px(0), (2, 1, red, blue));
        let mut tall = RgbImage::new(1, 2);
        tall.put_pixel(0, 0, Rgb(red));
        tall.put_pixel(0, 1, Rgb(blue));
        let flipped = apply_orientation(DynamicImage::ImageRgb8(tall), 4).to_rgb8();
        assert_eq!(
            (flipped.get_pixel(0, 0).0, flipped.get_pixel(0, 1).0),
            (blue, red),
            "flip vertically swaps top and bottom"
        );
    }

    #[test]
    fn a_long_picture_keeps_a_short_side_that_fills_a_tile() {
        let made = |w, h| dims(&render_thumbnail(&png_of(w, h), 100, 1).unwrap());
        for (from, to) in [
            ((400, 400), (100, 100)),
            ((400, 300), (100, 75)),
            ((600, 400), (112, 75)),
            ((800, 200), (300, 75)),
            ((200, 800), (75, 300)),
            ((1600, 200), (400, 50)),
            ((900, 1), (400, 1)),
            ((90, 80), (90, 80)),
        ] {
            assert_eq!(made(from.0, from.1), to, "{from:?}");
        }
    }

    #[test]
    fn thin_lines_stay_clear_when_a_picture_shrinks() {
        let lines = RgbImage::from_fn(512, 512, |x, _| Rgb([if x % 16 < 4 { 255 } else { 0 }; 3]));
        let mut png = Cursor::new(Vec::new());
        lines.write_to(&mut png, ImageFormat::Png).unwrap();
        let small = image::load_from_memory(&render_thumbnail(png.get_ref(), 128, 1).unwrap()).unwrap();
        let row: Vec<u8> = (60..64).map(|x| small.to_luma8().get_pixel(x, 64).0[0]).collect();
        assert!(row[0] > 210 && row[2] < 20, "{row:?}");
    }

    #[test]
    fn a_preview_covers_a_tile_only_when_neither_side_is_much_too_short() {
        let covered = |w, h| covers(&png_of(w, h), 128);
        assert!(covered(160, 120) && covered(128, 64) && covered(64, 128));
        assert!(!covered(127, 127) && !covered(160, 63) && !covered(63, 160));
    }

    #[tokio::test]
    async fn embedded_exif_thumbnail_is_used_without_reading_the_file() {
        let embedded = jpeg_of(160, 120, [250, 250, 0]);
        let spec = testutil::Spec {
            orientation: None,
            thumbnail: Some(embedded),
            gps: false,
        };
        let mut file = testutil::bare_jpeg(&spec);
        file.extend(vec![0u8; 3_000_000]);
        let out = remote_thumbnail(handle_for(&file).await.as_ref(), 80, LIMIT)
            .await
            .unwrap();
        assert_eq!(dims(&out), (80, 60));
        let px = image::load_from_memory(&out)
            .unwrap()
            .to_rgb8()
            .get_pixel(10, 10)
            .0;
        assert!(px[0] > 200 && px[1] > 200 && px[2] < 80, "{px:?}");
    }

    #[tokio::test]
    async fn exif_thumbnail_respects_orientation() {
        let spec = testutil::Spec {
            orientation: Some(8),
            thumbnail: Some(jpeg_of(160, 120, [1, 2, 3])),
            gps: false,
        };
        let file = testutil::bare_jpeg(&spec);
        let out = remote_thumbnail(handle_for(&file).await.as_ref(), 1000, LIMIT)
            .await
            .unwrap();
        assert_eq!(dims(&out), (120, 160));
    }

    fn padded_jpeg(len: usize) -> Vec<u8> {
        let mut file = jpeg_of(64, 64, [9, 9, 9]);
        file.resize(len, 0);
        file
    }

    #[tokio::test]
    async fn files_over_the_size_setting_are_refused() {
        let h = handle_for(&padded_jpeg(6_000_000)).await;
        assert!(
            remote_thumbnail(h.as_ref(), 32, 6_000_000).await.is_ok(),
            "a file of exactly the limit is read"
        );
        let refused = remote_thumbnail(h.as_ref(), 32, 5_999_999).await;
        assert_eq!(refused.err().map(|e| e.kind), Some(ErrorKind::Unsupported));
        let h = handle_for(&padded_jpeg(20_000_001)).await;
        assert!(
            remote_thumbnail(h.as_ref(), 32, LIMIT).await.is_err(),
            "20 MB is the default"
        );
    }

    struct Unsized(Box<dyn ReadHandle>);

    #[async_trait::async_trait]
    impl ReadHandle for Unsized {
        fn size(&self) -> Option<u64> {
            None
        }

        async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
            self.0.read_at(offset, max).await
        }
    }

    #[tokio::test]
    async fn files_of_unknown_size_are_read_one_byte_past_the_limit() {
        let h = Unsized(handle_for(&padded_jpeg(3_000_000)).await);
        remote_thumbnail(&h, 32, 3_000_000).await.unwrap();
        let refused = remote_thumbnail(&h, 32, 2_999_999).await;
        assert_eq!(refused.err().map(|e| e.kind), Some(ErrorKind::Unsupported));
    }

    #[tokio::test]
    async fn non_images_are_an_error() {
        let h = handle_for(b"this is definitely not a picture").await;
        assert_eq!(
            remote_thumbnail(h.as_ref(), 32, LIMIT)
                .await
                .err()
                .map(|e| e.kind),
            Some(ErrorKind::Unsupported)
        );
        let h = handle_for(b"").await;
        remote_thumbnail(h.as_ref(), 32, LIMIT).await.unwrap_err();
    }

    #[test]
    fn decompression_bomb_dimensions_are_refused() {
        let mut img = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(GrayImage::new(1, 1))
            .write_to(&mut img, ImageFormat::Png)
            .unwrap();
        let mut png = img.into_inner();
        png[16..20].copy_from_slice(&20_000u32.to_be_bytes());
        png[20..24].copy_from_slice(&20_000u32.to_be_bytes());
        render_thumbnail(&png, 64, 1).unwrap_err();
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0, 0, 0, 0];
    const LZW_CLEAR_RED_GREEN_BLUE_NO_END: [u8; 2] = [0x18, 0x32];

    fn gif87a(screen: (u16, u16), frame: [u16; 4], interlaced: bool, lzw: &[u8]) -> Vec<u8> {
        let mut gif = b"GIF87a".to_vec();
        gif.extend(screen.0.to_le_bytes());
        gif.extend(screen.1.to_le_bytes());
        gif.extend([0xF2, 0, 0]);
        gif.extend([0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
        gif.extend([0; 12]);
        gif.push(0x2C);
        for v in frame {
            gif.extend(v.to_le_bytes());
        }
        gif.push(if interlaced { 0x40 } else { 0 });
        gif.push(3);
        gif.push(u8::try_from(lzw.len()).unwrap());
        gif.extend(lzw);
        gif.extend([0, 0x3B]);
        gif
    }

    fn thumb_pixels(gif: &[u8]) -> RgbaImage {
        image::load_from_memory(&render_thumbnail(gif, 64, 1).unwrap())
            .unwrap()
            .to_rgba8()
    }

    #[test]
    fn gif_whose_image_data_ends_early_thumbnails_the_pixels_it_has() {
        let gif = gif87a((3, 3), [1, 1, 2, 2], false, &LZW_CLEAR_RED_GREEN_BLUE_NO_END);
        let px = thumb_pixels(&gif);
        assert_eq!(px.dimensions(), (3, 3));
        assert_eq!(px.get_pixel(1, 1).0, RED);
        assert_eq!(px.get_pixel(2, 1).0, GREEN);
        assert_eq!(px.get_pixel(1, 2).0, BLUE);
        assert_eq!(px.get_pixel(2, 2).0, CLEAR, "missing pixel");
        assert_eq!(px.get_pixel(0, 0).0, CLEAR, "outside the frame");
    }

    #[test]
    fn interlaced_gif_whose_image_data_ends_early_keeps_rows_in_place() {
        let gif = gif87a((1, 4), [0, 0, 1, 4], true, &LZW_CLEAR_RED_GREEN_BLUE_NO_END);
        let px = thumb_pixels(&gif);
        let rows: Vec<[u8; 4]> = (0..4).map(|y| px.get_pixel(0, y).0).collect();
        assert_eq!(rows, [RED, BLUE, GREEN, CLEAR]);
    }

    #[test]
    fn complete_gif_decodes_like_the_image_crate() {
        let img = RgbaImage::from_fn(7, 5, |x, y| {
            Rgba([
                (x * 36).to_u8(),
                (y * 60).to_u8(),
                90,
                if x == y { 0 } else { 255 },
            ])
        });
        let mut gif = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut gif)
            .encode(img.as_raw(), 7, 5, image::ExtendedColorType::Rgba8)
            .unwrap();
        let ours = decode_at_least(&gif, 64).unwrap().to_rgba8();
        let theirs = image::load_from_memory(&gif).unwrap().to_rgba8();
        assert_eq!(ours.dimensions(), (7, 5));
        assert_eq!(ours, theirs);
    }

    #[test]
    fn gif_without_an_image_is_refused() {
        decode_at_least(b"GIF87a\x01\x00\x01\x00\x00\x00\x00\x3B\x00", 64).unwrap_err();
    }

    #[test]
    fn gif_frame_over_the_pixel_cap_is_refused() {
        let gif = gif87a(
            (1, 1),
            [0, 0, 8001, 8000],
            false,
            &LZW_CLEAR_RED_GREEN_BLUE_NO_END,
        );
        decode_at_least(&gif, 64).unwrap_err();
    }

    #[test]
    fn jpegs_decode_scaled_down_but_never_below_the_target() {
        let photo = jpeg_of(2000, 1000, [90, 120, 30]);
        let at = |t| {
            let img = decode_at_least(&photo, t).unwrap();
            (img.width(), img.height())
        };
        assert_eq!(at(200), (250, 125), "1/8");
        assert_eq!(at(251), (500, 250), "1/4");
        assert_eq!(at(501), (1000, 500), "1/2");
        assert_eq!(at(1001), (2000, 1000), "full");
        assert_eq!(at(1_000_000), (2000, 1000), "never larger than the file");
        let png = png_of(300, 100);
        let img = decode_at_least(&png, 10).unwrap();
        assert_eq!((img.width(), img.height()), (300, 100), "other formats whole");
        assert_eq!(dims(&render_thumbnail(&photo, 200, 1).unwrap()), (300, 150));
    }

    const GREY16_LOSSLESS: &[u8] = include_bytes!("../tests/fixtures/grey16-16x8-lossless.jpg");
    const CMYK_RED_CYAN_GREY: &[u8] = include_bytes!("../tests/fixtures/cmyk-red-cyan-grey-24x8.jpg");

    fn near(got: &[u8], want: [u8; 3]) -> bool {
        got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 8)
    }

    #[test]
    fn grey_jpegs_stay_grey_at_their_depth() {
        let mut grey8 = Vec::new();
        GrayImage::from_pixel(40, 20, image::Luma([77]))
            .write_with_encoder(JpegEncoder::new_with_quality(&mut grey8, 95))
            .unwrap();
        let img = decode_jpeg_scaled(&grey8, 10).unwrap();
        assert_eq!((img.width(), img.height()), (10, 5), "scaled to 1/4");
        let luma = img.as_luma8().expect("8-bit grey");
        assert!(
            luma.get_pixel(5, 2)[0].abs_diff(77) <= 2,
            "{:?}",
            luma.get_pixel(5, 2)
        );

        let img = decode_jpeg_scaled(GREY16_LOSSLESS, 64).unwrap();
        let luma = img.as_luma16().expect("16-bit grey");
        assert_eq!((luma.width(), luma.height()), (16, 8));
        assert_eq!((luma.get_pixel(2, 4)[0], luma.get_pixel(13, 4)[0]), (1000, 60000));
    }

    #[test]
    fn cmyk_jpegs_decode_to_their_rgb_colours() {
        let img = decode_jpeg_scaled(CMYK_RED_CYAN_GREY, 64).unwrap();
        let rgb = img.as_rgb8().expect("RGB");
        assert_eq!((rgb.width(), rgb.height()), (24, 8));
        assert!(
            near(&rgb.get_pixel(21, 4).0, [127, 127, 127]),
            "half black: {:?}",
            rgb.get_pixel(21, 4)
        );
        assert!(
            near(&rgb.get_pixel(2, 4).0, [255, 0, 0]),
            "{:?}",
            rgb.get_pixel(2, 4)
        );
        assert!(
            near(&rgb.get_pixel(13, 4).0, [0, 255, 255]),
            "{:?}",
            rgb.get_pixel(13, 4)
        );
    }

    #[test]
    fn requests_take_the_smallest_size_that_covers_them() {
        let got: Vec<u32> = [1, 128, 129, 256, 300, 512, 513, 1024, 5000]
            .into_iter()
            .map(thumb_bucket)
            .collect();
        assert_eq!(got, [128, 128, 256, 256, 512, 512, 1024, 1024, 1024]);
    }

    fn photo_with_preview(preview: [u8; 3], photo: [u8; 3]) -> Vec<u8> {
        let spec = testutil::Spec {
            orientation: None,
            thumbnail: Some(jpeg_of(160, 120, preview)),
            gps: false,
        };
        testutil::with_exif(&jpeg_of(2000, 1500, photo), &spec)
    }

    fn centre(bytes: &[u8]) -> [u8; 3] {
        let img = image::load_from_memory(bytes).unwrap().to_rgb8();
        img.get_pixel(img.width() / 2, img.height() / 2).0
    }

    fn near_rgb(got: [u8; 3], want: [u8; 3]) -> bool {
        got.iter().zip(want).all(|(g, w)| g.abs_diff(w) < 40)
    }

    #[tokio::test]
    async fn an_exif_preview_smaller_than_the_target_is_not_used() {
        let file = photo_with_preview([250, 250, 0], [10, 200, 10]);
        for target in [256, 512] {
            let got = remote_thumb(handle_for(&file).await.as_ref(), target, LIMIT)
                .await
                .unwrap();
            assert!(!got.stand_in);
            let out = got.bytes;
            assert_eq!(dims(&out), (target, target * 3 / 4));
            assert!(
                near_rgb(centre(&out), [10, 200, 10]),
                "drawn from the photo: {:?}",
                centre(&out)
            );
        }
    }

    #[tokio::test]
    async fn an_exif_preview_as_big_as_the_target_is_used() {
        let file = photo_with_preview([250, 250, 0], [10, 200, 10]);
        for target in [128, 160] {
            let got = remote_thumb(handle_for(&file).await.as_ref(), target, LIMIT)
                .await
                .unwrap();
            assert!(!got.stand_in);
            let out = got.bytes;
            assert_eq!(dims(&out), (target, target * 3 / 4));
            assert!(
                near_rgb(centre(&out), [250, 250, 0]),
                "drawn from the preview: {:?}",
                centre(&out)
            );
        }
    }

    #[tokio::test]
    async fn a_small_exif_preview_stands_in_when_the_photo_may_not_be_read() {
        let file = photo_with_preview([250, 250, 0], [10, 200, 10]);
        let too_big = file.len() as u64 - 1;
        for max in [0, too_big] {
            let got = remote_thumb(handle_for(&file).await.as_ref(), 512, max)
                .await
                .unwrap();
            assert!(got.stand_in, "max {max}");
            let out = got.bytes;
            assert_eq!(dims(&out), (160, 120), "max {max}");
            assert!(
                near_rgb(centre(&out), [250, 250, 0]),
                "max {max}: {:?}",
                centre(&out)
            );
        }
    }

    #[tokio::test]
    async fn without_a_byte_budget_only_the_embedded_thumbnail_is_used() {
        let spec = testutil::Spec {
            orientation: None,
            thumbnail: Some(jpeg_of(160, 120, [250, 250, 0])),
            gps: false,
        };
        let file = testutil::bare_jpeg(&spec);
        let out = remote_thumbnail(handle_for(&file).await.as_ref(), 80, 0)
            .await
            .unwrap();
        assert_eq!(dims(&out), (80, 60));
        let plain = jpeg_of(64, 64, [9, 9, 9]);
        let refused = remote_thumbnail(handle_for(&plain).await.as_ref(), 32, 0).await;
        assert_eq!(refused.err().map(|e| e.kind), Some(ErrorKind::Unsupported));
    }

    #[test]
    fn keys_differ_per_input_and_are_hex() {
        let base = thumb_key("srv:/a.jpg", 128, Some(5), Some(b"e1"));
        assert_eq!(base.len(), 64);
        assert!(base.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(base, thumb_key("srv:/a.jpg", 128, Some(5), Some(b"e1")));
        assert_ne!(base, thumb_key("srv:/b.jpg", 128, Some(5), Some(b"e1")));
        assert_ne!(base, thumb_key("srv:/a.jpg", 256, Some(5), Some(b"e1")));
        assert_ne!(base, thumb_key("srv:/a.jpg", 128, Some(6), Some(b"e1")));
        assert_ne!(base, thumb_key("srv:/a.jpg", 128, Some(5), Some(b"e2")));
        assert_ne!(base, thumb_key("srv:/a.jpg", 128, None, Some(b"e1")));
        assert_ne!(base, thumb_key("srv:/a.jpg", 128, Some(5), None));
        assert_ne!(thumb_key("a", 1, None, Some(b"")), thumb_key("a", 1, None, None));
    }

    fn file(name: &str, size: Option<u64>) -> Entry {
        let mut e = Entry::new(name.as_bytes(), crate::entry::Kind::File);
        e.size = size;
        e
    }

    fn settings() -> ThumbSettings {
        ThumbSettings::new(&Settings::default())
    }

    #[test]
    fn local_images_videos_and_pdfs_use_the_system_thumbnailer() {
        for name in ["a.jpg", "b.PNG", "c.mp4", "d.pdf", "E.PDF"] {
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), true, true, &settings()),
                ThumbSource::System,
                "{name}"
            );
        }
        let off = ThumbSettings { remote: false };
        assert_eq!(
            thumbnail_source(&file("a.jpg", None), true, true, &off),
            ThumbSource::System,
            "the server switch does not touch local pictures"
        );
        assert_eq!(
            thumbnail_source(&file("a.jpg", None), true, false, &settings()),
            ThumbSource::Icon,
            "Show thumbnails off"
        );
    }

    #[test]
    fn pipes_and_links_to_devices_keep_their_glyph() {
        use crate::entry::Kind;
        for name in ["a.jpg", "b.mp3", "c.txt", "d.pdf"] {
            let mut pipe = file(name, Some(0));
            pipe.kind = Kind::Special;
            let mut link = file(name, Some(9));
            (link.kind, link.target_kind) = (Kind::Symlink, Kind::Special);
            let mut to_file = file(name, Some(9));
            (to_file.kind, to_file.target_kind) = (Kind::Symlink, Kind::File);
            for e in [&pipe, &link] {
                assert_eq!(
                    thumbnail_source(e, true, true, &settings()),
                    ThumbSource::Icon,
                    "{name}"
                );
            }
            assert_ne!(
                thumbnail_source(&to_file, true, true, &settings()),
                ThumbSource::Icon,
                "{name}: a link to a file keeps its thumbnail"
            );
        }
    }

    #[test]
    fn svgs_are_drawn_by_the_app_on_the_phone_and_on_servers() {
        let on = settings();
        for name in ["a.svg", "b.SVGZ"] {
            for local in [true, false] {
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, true, &on),
                    ThumbSource::App,
                    "{name} local {local}"
                );
            }
        }
        let off = ThumbSettings { remote: false };
        assert_eq!(
            thumbnail_source(&file("a.svg", Some(5)), true, true, &off),
            ThumbSource::App,
            "the server switch does not touch local pictures"
        );
        assert_eq!(
            thumbnail_source(&file("a.svg", Some(5)), false, true, &off),
            ThumbSource::Icon
        );
        assert_eq!(
            thumbnail_source(&file("a.svg", Some(5)), true, false, &on),
            ThumbSource::Icon,
            "Show thumbnails off"
        );
    }

    #[test]
    fn pictures_videos_and_songs_lautta_cannot_show_keep_their_glyph() {
        let on = settings();
        for name in [
            "a.cr2", "b.xcf", "c.heic", "d.wmv", "e.ape", "f.kra", "g.prproj", "h.als",
        ] {
            for local in [true, false] {
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, true, &on),
                    ThumbSource::Icon,
                    "{name} local {local}"
                );
            }
        }
        assert_eq!(
            thumbnail_source(&file("f.pgm", Some(5)), false, true, &on),
            ThumbSource::App
        );
    }

    #[test]
    fn files_with_a_saved_preview_get_the_apps_thumbnail_where_pictures_would() {
        let on = settings();
        let off = ThumbSettings { remote: false };
        for name in ["a.psd", "b.epub", "c.docx", "d.odt", "e.pages", "f.xlsm", "g.odg"] {
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), true, true, &off),
                ThumbSource::App,
                "{name} on the phone"
            );
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), false, true, &on),
                ThumbSource::App,
                "{name} on a server"
            );
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), false, true, &off),
                ThumbSource::Icon,
                "{name} on a server, switch off"
            );
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), true, false, &on),
                ThumbSource::Icon,
                "{name} with Show thumbnails off"
            );
            let mut hidden = file(name, Some(5));
            hidden.flags |= EntryFlags::NOT_ACCESSIBLE;
            assert_eq!(
                thumbnail_source(&hidden, true, true, &on),
                ThumbSource::Icon,
                "{name}"
            );
        }
        for name in ["c.doc", "d.fodt", "e.blend", "f.nds", "g.3mf", "h.odb"] {
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), true, true, &on),
                ThumbSource::Icon,
                "{name}"
            );
        }
    }

    #[test]
    fn remote_images_are_the_apps_and_need_the_server_switch() {
        let on = settings();
        assert_eq!(
            thumbnail_source(&file("a.jpg", None), false, true, &on),
            ThumbSource::App
        );
        let off = ThumbSettings { remote: false };
        assert_eq!(
            thumbnail_source(&file("a.jpg", None), false, true, &off),
            ThumbSource::Icon
        );
        assert_eq!(
            thumbnail_source(&file("c.mp4", None), false, true, &on),
            ThumbSource::Icon,
            "no thumbnails of videos on servers"
        );
        assert_eq!(
            thumbnail_source(&file("a.jpg", None), false, false, &on),
            ThumbSource::Icon,
            "Show thumbnails off"
        );
    }

    #[test]
    fn text_code_and_markdown_get_their_first_lines() {
        let on = settings();
        let off = ThumbSettings { remote: false };
        for name in ["notes.txt", "main.rs", "README.md", "data.csv", "run.bat"] {
            for local in [true, false] {
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, true, &on),
                    ThumbSource::Text,
                    "{name} local {local}"
                );
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, false, &on),
                    ThumbSource::Icon,
                    "{name}: Show thumbnails off, local {local}"
                );
            }
            assert_eq!(
                thumbnail_source(&file(name, None), true, true, &off),
                ThumbSource::Text,
                "{name}: the server switch does not touch local files; size unknown"
            );
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), false, true, &off),
                ThumbSource::Icon,
                "{name} on a server needs Thumbnails from servers"
            );
            assert_eq!(
                thumbnail_source(&file(name, Some(0)), true, true, &on),
                ThumbSource::Icon,
                "{name}: an empty file keeps its glyph"
            );
        }
        for name in ["a.doc", "a.zip", "unknown"] {
            assert_eq!(
                thumbnail_source(&file(name, Some(5)), true, true, &on),
                ThumbSource::Icon,
                "{name}"
            );
        }
    }

    #[test]
    fn pdfs_follow_the_switches_of_their_place() {
        let on = settings();
        let pdf = file("a.pdf", Some(1_000));
        assert_eq!(
            thumbnail_source(&pdf, true, true, &on),
            ThumbSource::System,
            "local: the system thumbnailer, in a process of its own"
        );
        assert_eq!(
            thumbnail_source(&pdf, false, true, &on),
            ThumbSource::App,
            "on a server: the app"
        );
        for local in [true, false] {
            assert_eq!(
                thumbnail_source(&pdf, local, false, &on),
                ThumbSource::Icon,
                "Show thumbnails off, local {local}"
            );
        }
        let no_servers = ThumbSettings { remote: false };
        assert_eq!(
            thumbnail_source(&pdf, true, true, &no_servers),
            ThumbSource::System,
            "the server switch does not touch local PDFs"
        );
        assert_eq!(
            thumbnail_source(&pdf, false, true, &no_servers),
            ThumbSource::Icon,
            "a PDF on a server needs Thumbnails from servers"
        );
        let by_type = Entry {
            content_type: Some("application/pdf".into()),
            ..file("download", Some(1_000))
        };
        assert_eq!(thumbnail_source(&by_type, false, true, &on), ThumbSource::App);
    }

    #[test]
    fn server_pdfs_over_the_limit_have_no_thumbnail() {
        let on = settings();
        let local = |size| thumbnail_source(&file("a.pdf", size), true, true, &on);
        assert_eq!(
            local(Some(lautta_pdf::MAX_PDF_BYTES + 1)),
            ThumbSource::System,
            "a local PDF has no limit: the app reads none of it"
        );
        let remote = |size, set: &ThumbSettings| thumbnail_source(&file("a.pdf", size), false, true, set);
        assert_eq!(
            remote(None, &on),
            ThumbSource::App,
            "an unknown size is checked when read"
        );
        assert_eq!(
            remote(Some(20_000_000), &on),
            ThumbSource::App,
            "the server limit is 20 MB"
        );
        assert_eq!(remote(Some(20_000_001), &on), ThumbSource::Icon);
    }

    #[test]
    fn audio_is_the_apps_locally_and_on_servers_with_the_server_switch() {
        let on = settings();
        for name in ["a.mp3", "b.FLAC", "c.m4a", "d.ogg"] {
            for local in [true, false] {
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, true, &on),
                    ThumbSource::App,
                    "{name} local {local}"
                );
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, false, &on),
                    ThumbSource::Icon,
                    "Show thumbnails off"
                );
            }
        }
        let off = ThumbSettings { remote: false };
        assert_eq!(
            thumbnail_source(&file("a.mp3", None), false, true, &off),
            ThumbSource::Icon
        );
        assert_eq!(
            thumbnail_source(&file("a.mp3", None), true, true, &off),
            ThumbSource::App,
            "the server switch does not touch local audio"
        );
        assert_eq!(
            thumbnail_source(&file("big.mp3", Some(u64::MAX)), false, true, &on),
            ThumbSource::App,
            "only tags are read: no size limit"
        );
    }

    const WEBP_LOSSY: &[u8] = include_bytes!("../tests/fixtures/green-red-64x48.webp");
    const WEBP_LOSSLESS_ALPHA: &[u8] = include_bytes!("../tests/fixtures/blue-half-clear-32x16.webp");
    const WEBP_LOSSY_ALPHA: &[u8] = include_bytes!("../tests/fixtures/yellow-half-clear-lossy-32x16.webp");
    const WEBP_CLAIMS_20_MEGAPIXELS: [u8; 52] = [
        0x52, 0x49, 0x46, 0x46, 0x3a, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x20, 0x2e,
        0x00, 0x00, 0x00, 0xb0, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x2b, 0xa6, 0x06, 0x08, 0x2e, 0xff, 0x00, 0x72,
        0xf2, 0x72, 0x72, 0x72, 0x72, 0x00, 0xdd, 0xd0, 0x82, 0xff, 0xdd, 0x82, 0x05, 0x01, 0x38, 0x73, 0x00,
        0x00,
    ];

    fn webp_claiming_268_megapixels() -> Vec<u8> {
        let mut bytes = WEBP_CLAIMS_20_MEGAPIXELS.to_vec();
        bytes[26..30].copy_from_slice(&[0xd2, 0xff, 0xff, 0xff]);
        bytes
    }

    #[test]
    fn the_webp_size_check_reads_only_the_header() {
        let mut header_only = WEBP_CLAIMS_20_MEGAPIXELS[..30].to_vec();
        header_only[4..8].copy_from_slice(&22u32.to_le_bytes());
        header_only[16..20].copy_from_slice(&10u32.to_le_bytes());
        assert_eq!(dimensions(&header_only).unwrap(), (9771, 2054));
    }

    #[test]
    fn a_lossy_webp_thumbnail_keeps_its_shape_and_colours() {
        let thumb = image::load_from_memory(&render_thumbnail(WEBP_LOSSY, 32, 1).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(thumb.dimensions(), (32, 24));
        let left = thumb.get_pixel(4, 12).0;
        let right = thumb.get_pixel(28, 12).0;
        assert!(left[1] > 150 && left[0] < 80, "{left:?}");
        assert!(right[0] > 150 && right[1] < 80, "{right:?}");
    }

    #[test]
    fn a_webp_with_alpha_keeps_its_clear_half_lossless_and_lossy() {
        for (bytes, colour) in [
            (WEBP_LOSSLESS_ALPHA, [20, 40, 220]),
            (WEBP_LOSSY_ALPHA, [220, 200, 20]),
        ] {
            let thumb = image::load_from_memory(&render_thumbnail(bytes, 64, 1).unwrap()).unwrap();
            assert!(thumb.color().has_alpha());
            let thumb = thumb.to_rgba8();
            assert_eq!(thumb.dimensions(), (32, 16));
            let solid = thumb.get_pixel(4, 8).0;
            assert!(solid[3] > 240, "{solid:?}");
            assert!(
                solid[..3]
                    .iter()
                    .zip(colour)
                    .all(|(got, want)| got.abs_diff(want) < 30),
                "{solid:?}"
            );
            assert!(thumb.get_pixel(28, 8).0[3] < 15, "{:?}", thumb.get_pixel(28, 8));
        }
    }

    #[test]
    fn a_52_byte_webp_claiming_20_megapixels_is_refused_not_decoded() {
        let err = render_thumbnail(&WEBP_CLAIMS_20_MEGAPIXELS, 128, 1).unwrap_err();
        assert!(err.message.contains("not a decodable image"), "{}", err.message);
        render_glow(&WEBP_CLAIMS_20_MEGAPIXELS).unwrap_err();
    }

    #[test]
    fn a_webp_claiming_more_than_the_pixel_limit_is_refused_as_too_large() {
        let bytes = webp_claiming_268_megapixels();
        assert_eq!(dimensions(&bytes).unwrap(), (16338, 16383));
        let err = render_thumbnail(&bytes, 128, 1).unwrap_err();
        assert!(err.message.contains("too large"), "{}", err.message);
        assert!(matches!(decode_webp(&bytes), Err(image::ImageError::Limits(_))));
    }

    #[test]
    fn a_webp_cover_claiming_a_hundred_megapixels_is_refused_before_decoding() {
        let mut bytes = WEBP_CLAIMS_20_MEGAPIXELS.to_vec();
        bytes[26..30].copy_from_slice(&[0x10, 0x27, 0x10, 0x27]);
        assert_eq!(dimensions(&bytes).unwrap(), (10_000, 10_000));
        assert!(matches!(
            decode_at_least(&bytes, GLOW_SIDE),
            Err(image::ImageError::Limits(_))
        ));
    }

    #[test]
    fn the_glow_of_a_webp_cover_keeps_its_colour() {
        let glow = image::load_from_memory(&render_glow(WEBP_LOSSY).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(glow.dimensions(), (GLOW_SIDE, GLOW_SIDE));
        let p = glow.get_pixel(4, GLOW_SIDE / 2).0;
        assert!(p[1] > 150 && p[0] < 80, "{p:?}");
    }

    #[test]
    fn the_glow_is_small_and_keeps_the_colour() {
        let mut cover = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(128, 128, Rgb([30, 200, 60])))
            .write_to(&mut cover, ImageFormat::Png)
            .unwrap();
        let glow = image::load_from_memory(&render_glow(cover.get_ref()).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(glow.dimensions(), (GLOW_SIDE, GLOW_SIDE));
        let p = glow.get_pixel(GLOW_SIDE / 2, GLOW_SIDE / 2).0;
        assert!(p[1] > 150 && p[0] < 80 && p[2] < 110, "{p:?}");
        render_glow(b"not an image").unwrap_err();
    }

    #[test]
    fn the_glow_is_soft_near_edges_and_keeps_far_colours() {
        let img = image::RgbImage::from_fn(128, 128, |x, _| {
            if x < 64 {
                Rgb([220, 20, 20])
            } else {
                Rgb([20, 20, 220])
            }
        });
        let mut cover = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut cover, ImageFormat::Png)
            .unwrap();
        let glow = image::load_from_memory(&render_glow(cover.get_ref()).unwrap())
            .unwrap()
            .to_rgb8();
        let far = glow.get_pixel(0, GLOW_SIDE / 2).0;
        let near = glow.get_pixel(GLOW_SIDE / 2 - 3, GLOW_SIDE / 2).0;
        assert!(far[0] > 180 && far[2] < 60, "far side stays red: {far:?}");
        assert!(
            near[2] > 50 && near[0] > near[2],
            "blurred across the edge: {near:?}"
        );
    }

    #[test]
    fn other_files_and_unreachable_ones_have_none() {
        let on = settings();
        for local in [true, false] {
            for name in ["a.zip", "noext"] {
                assert_eq!(
                    thumbnail_source(&file(name, Some(5)), local, true, &on),
                    ThumbSource::Icon,
                    "{name}"
                );
            }
            let dir = Entry::new(b"photos.jpg", crate::entry::Kind::Dir);
            assert_eq!(thumbnail_source(&dir, local, true, &on), ThumbSource::Icon);
            for name in ["a.jpg", "a.pdf", "a.txt", "a.mp3"] {
                let mut e = file(name, Some(5));
                e.flags |= EntryFlags::NOT_ACCESSIBLE;
                assert_eq!(
                    thumbnail_source(&e, local, true, &on),
                    ThumbSource::Icon,
                    "{name} behind a link out of the sandbox, local {local}"
                );
            }
        }
    }

    #[test]
    fn app_thumbnails_are_asked_from_the_provider_by_uri() {
        let uri = Uri::parse("lautta://nv-a/p/a%20b.pdf").unwrap();
        assert_eq!(
            app_thumbnail_url(&uri),
            "image://lautta-thumb/lautta://nv-a/p/a%20b.pdf"
        );
    }

    fn cache(max: u64) -> (tempfile::TempDir, ThumbnailCache) {
        let tmp = tempfile::tempdir().unwrap();
        let c = ThumbnailCache::new(tmp.path().join("thumbs"), max).unwrap();
        (tmp, c)
    }

    #[test]
    fn cache_stores_and_returns_bytes() {
        let (_tmp, c) = cache(1000);
        assert!(c.is_empty());
        c.put("aa", b"hello").unwrap();
        assert!(!c.is_empty());
        assert_eq!(c.get("aa").as_deref(), Some(&b"hello"[..]));
        assert_eq!((c.len(), c.total_bytes()), (1, 5));
        assert!(c.contains("aa") && !c.contains("bb"));
        assert_eq!(c.get("bb"), None);
        c.put("aa", b"hi").unwrap();
        assert_eq!((c.len(), c.total_bytes()), (1, 2), "replacing adjusts the total");
        c.remove("aa");
        assert!(c.is_empty() && c.get("aa").is_none());
        assert_eq!(std::fs::read_dir(c.dir()).unwrap().count(), 0);
    }

    #[test]
    fn cache_evicts_least_recently_used_first() {
        let (_tmp, c) = cache(30);
        c.put("k1", &[1; 10]).unwrap();
        c.put("k2", &[2; 10]).unwrap();
        c.put("k3", &[3; 10]).unwrap();
        assert_eq!(c.total_bytes(), 30);
        assert!(c.get("k1").is_some(), "k1 becomes the most recently used");
        c.put("k4", &[4; 10]).unwrap();
        assert!(!c.contains("k2"), "k2 was the oldest");
        assert!(c.contains("k1") && c.contains("k3") && c.contains("k4"));
        assert!(!c.dir().join("k2.thumb").exists(), "evicted from disk too");
        c.put("k5", &[5; 25]).unwrap();
        assert_eq!(c.len(), 1, "a big item pushes out several small ones");
        assert!(c.contains("k5"));
        assert!(c.total_bytes() <= c.max_bytes());
    }

    #[test]
    fn cache_ignores_items_larger_than_the_budget() {
        let (_tmp, c) = cache(10);
        c.put("big", &[0; 11]).unwrap();
        assert!(c.is_empty());
        c.put("fits", &[0; 10]).unwrap();
        assert_eq!(c.total_bytes(), 10);
    }

    #[test]
    fn cache_rejects_keys_that_could_escape_the_directory() {
        let (_tmp, c) = cache(100);
        for bad in ["", "../x", "a/b", "a.b", "k\0"] {
            assert_eq!(
                c.put(bad, b"x").err().map(|e| e.kind),
                Some(ErrorKind::InvalidArgument),
                "{bad:?}"
            );
            assert_eq!(c.get(bad), None);
        }
    }

    #[test]
    fn cache_survives_a_restart_and_enforces_a_smaller_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("t");
        {
            let c = ThumbnailCache::new(&dir, 1000).unwrap();
            let epoch = std::time::SystemTime::UNIX_EPOCH;
            for (age, (key, byte)) in [("old", 1), ("mid", 2), ("new", 3)].into_iter().enumerate() {
                c.put(key, &[byte; 40]).unwrap();
                let file = std::fs::File::options()
                    .write(true)
                    .open(dir.join(format!("{key}.thumb")))
                    .unwrap();
                file.set_modified(epoch + Duration::from_secs(1000 + age as u64))
                    .unwrap();
            }
        }
        let c = ThumbnailCache::new(&dir, 1000).unwrap();
        assert_eq!((c.len(), c.total_bytes()), (3, 120));
        let c = ThumbnailCache::new(&dir, 90).unwrap();
        assert!(!c.contains("old"), "oldest file goes first");
        assert!(c.contains("mid") && c.contains("new"));
    }

    #[test]
    fn stray_temp_files_are_removed_on_start() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("t");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("abc.tmp"), b"half a thumbnail").unwrap();
        std::fs::write(dir.join("kept.thumb"), b"whole").unwrap();
        let c = ThumbnailCache::new(&dir, 1000).unwrap();
        assert!(!dir.join("abc.tmp").exists());
        assert!(c.contains("kept"));
        assert_eq!(c.total_bytes(), 5);
    }

    #[test]
    fn a_failed_write_leaves_no_temp_file() {
        let (_tmp, c) = cache(1000);
        std::fs::create_dir_all(c.dir().join("busy.thumb/inside")).unwrap();
        assert!(c.put("busy", b"data").is_err());
        assert!(!c.dir().join("busy.tmp").exists());
        assert!(!c.contains("busy"));
        assert_eq!(c.total_bytes(), 0);
    }

    #[test]
    fn clear_forgets_every_entry() {
        let (_tmp, c) = cache(1000);
        c.put("a", &[1; 40]).unwrap();
        c.put("b", &[2; 30]).unwrap();
        c.clear();
        assert_eq!((c.len(), c.total_bytes()), (0, 0));
        assert!(!c.contains("a") && !c.contains("b"));
        c.put("c", &[3; 10]).unwrap();
        assert_eq!((c.len(), c.total_bytes()), (1, 10));
    }

    #[test]
    fn cache_drops_entries_whose_file_vanished() {
        let (_tmp, c) = cache(100);
        c.put("gone", b"data").unwrap();
        std::fs::remove_file(c.dir().join("gone.thumb")).unwrap();
        assert_eq!(c.get("gone"), None);
        assert!(!c.contains("gone"));
        assert_eq!(c.total_bytes(), 0);
    }

    struct Probe {
        running: AtomicUsize,
        peak: AtomicUsize,
        started: Mutex<Vec<String>>,
    }

    fn probe() -> Arc<Probe> {
        Arc::new(Probe {
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            started: Mutex::new(Vec::new()),
        })
    }

    fn gated(p: &Arc<Probe>, name: &str, gate: Arc<Notify>) -> impl Future<Output = ()> + Send + 'static {
        let p = Arc::clone(p);
        let name = name.to_owned();
        async move {
            p.started.lock().unwrap().push(name);
            let now = p.running.fetch_add(1, Ordering::SeqCst) + 1;
            p.peak.fetch_max(now, Ordering::SeqCst);
            gate.notified().await;
            p.running.fetch_sub(1, Ordering::SeqCst);
        }
    }

    async fn finish_all(jobs: &ThumbJobs, gate: &Notify, loc: &str) {
        eventually("every job done", || {
            gate.notify_waiters();
            jobs.running(loc) + jobs.queued(loc) == 0
        })
        .await;
    }

    fn started(p: &Probe) -> Vec<String> {
        p.started.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn at_most_two_in_flight_per_location_and_newest_first() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let p = probe();
        let gate = Arc::new(Notify::new());
        for name in ["a", "b", "c", "d", "e"] {
            assert!(jobs.request(name, "loc", gated(&p, name, Arc::clone(&gate))));
        }
        eventually("two started", || started(&p).len() >= 2).await;
        assert_eq!(started(&p), ["a", "b"], "the first two start at once");
        assert_eq!((jobs.running("loc"), jobs.queued("loc")), (2, 3));
        gate.notify_one();
        eventually("a third started", || started(&p).len() >= 3).await;
        assert_eq!(
            started(&p).last().map(String::as_str),
            Some("e"),
            "the newest request goes next"
        );
        finish_all(&jobs, &gate, "loc").await;
        assert_eq!(started(&p).len(), 5);
        assert!(p.peak.load(Ordering::SeqCst) <= 2);
        assert_eq!((jobs.running("loc"), jobs.queued("loc")), (0, 0));
    }

    #[tokio::test]
    async fn locations_do_not_block_each_other() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let p = probe();
        let gate = Arc::new(Notify::new());
        for (i, loc) in ["one", "one", "one", "two", "two"].iter().enumerate() {
            jobs.request(
                &format!("k{i}"),
                loc,
                gated(&p, &format!("k{i}"), Arc::clone(&gate)),
            );
        }
        eventually("four started", || started(&p).len() >= 4).await;
        assert_eq!((jobs.running("one"), jobs.queued("one")), (2, 1));
        assert_eq!((jobs.running("two"), jobs.queued("two")), (2, 0));
        finish_all(&jobs, &gate, "one").await;
        finish_all(&jobs, &gate, "two").await;
    }

    #[tokio::test]
    async fn duplicate_keys_are_ignored_until_the_job_finishes() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let p = probe();
        let gate = Arc::new(Notify::new());
        assert!(jobs.request("k", "loc", gated(&p, "k", Arc::clone(&gate))));
        assert!(!jobs.request("k", "loc", gated(&p, "dup", Arc::clone(&gate))));
        eventually("k started", || !started(&p).is_empty()).await;
        assert!(
            !jobs.request("k", "loc", gated(&p, "dup", Arc::clone(&gate))),
            "still running"
        );
        gate.notify_waiters();
        eventually("k done", || jobs.running("loc") == 0).await;
        assert!(
            jobs.request("k", "loc", gated(&p, "again", Arc::clone(&gate))),
            "free again"
        );
        eventually("again started", || started(&p).len() >= 2).await;
        assert_eq!(started(&p), ["k", "again"]);
        finish_all(&jobs, &gate, "loc").await;
    }

    #[tokio::test]
    async fn cancel_removes_queued_jobs_before_they_run() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let p = probe();
        let gate = Arc::new(Notify::new());
        for name in ["a", "b", "c", "d"] {
            jobs.request(name, "loc", gated(&p, name, Arc::clone(&gate)));
        }
        eventually("two started", || started(&p).len() >= 2).await;
        assert!(jobs.cancel("c"));
        assert!(!jobs.cancel("c"), "already gone");
        assert!(!jobs.cancel("never-requested"));
        assert_eq!(jobs.queued("loc"), 1);
        finish_all(&jobs, &gate, "loc").await;
        assert_eq!(started(&p), ["a", "b", "d"], "c never ran");
    }

    #[tokio::test]
    async fn cancelling_a_running_job_frees_its_slot() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let p = probe();
        let gate = Arc::new(Notify::new());
        for name in ["a", "b", "c"] {
            jobs.request(name, "loc", gated(&p, name, Arc::clone(&gate)));
        }
        eventually("two started", || started(&p).len() >= 2).await;
        assert_eq!(started(&p), ["a", "b"]);
        assert!(jobs.cancel("a"));
        eventually("a third started", || started(&p).len() >= 3).await;
        assert_eq!(
            started(&p),
            ["a", "b", "c"],
            "the waiting job took the freed slot"
        );
        assert_eq!(jobs.running("loc"), 2);
        finish_all(&jobs, &gate, "loc").await;
    }

    #[tokio::test]
    async fn cancelling_a_job_before_it_first_runs_frees_its_slot() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let p = probe();
        let gate = Arc::new(Notify::new());
        jobs.request("a", "loc", gated(&p, "a", Arc::clone(&gate)));
        assert_eq!(jobs.running("loc"), 1, "started, not yet run");
        assert!(jobs.cancel("a"));
        eventually("the slot freed", || jobs.running("loc") == 0).await;
        assert!(started(&p).is_empty(), "a never ran");
    }

    #[test]
    fn a_runtime_dropped_with_jobs_running_and_queued_shuts_down() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let jobs = ThumbJobs::new(rt.handle().clone());
        let p = probe();
        let gate = Arc::new(Notify::new());
        rt.block_on(async {
            for name in ["a", "b", "c"] {
                jobs.request(name, "loc", gated(&p, name, Arc::clone(&gate)));
            }
            eventually("two started", || started(&p).len() >= 2).await;
        });
        drop(rt);
        assert_eq!(started(&p), ["a", "b"], "c never ran");
    }

    #[tokio::test]
    async fn finished_jobs_report_through_their_own_channel() {
        let jobs = ThumbJobs::new(tokio::runtime::Handle::current());
        let (tx, rx) = oneshot::channel();
        jobs.request("k", "loc", async move {
            tx.send(42).ok();
        });
        assert_eq!(rx.await.unwrap(), 42);
        eventually("the slot freed", || jobs.running("loc") == 0).await;
    }
}
