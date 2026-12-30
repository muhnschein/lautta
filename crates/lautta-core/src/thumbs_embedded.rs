// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::Entry;
use crate::error::{Error, ErrorKind, Result};
use crate::mime::mime_of;
use crate::provider::archive::ArchiveProvider;
use crate::provider::{read_all, Lane, Provider};
use crate::room::Room;
use crate::thumbs::{render_thumbnail, HEAD_BYTES};
use crate::vpath::VPath;
use std::path::PathBuf;
use std::sync::Arc;

pub const MAX_PSD_RESOURCE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_EPUB_CONTAINER_BYTES: u64 = 64 * 1024;
pub const MAX_EPUB_PACKAGE_BYTES: u64 = 1024 * 1024;
pub const MAX_EPUB_COVER_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_PACKAGE_RELS_BYTES: u64 = 64 * 1024;
pub const MAX_PACKAGE_PICTURE_BYTES: u64 = 8 * 1024 * 1024;

const OPEN_DOCUMENT_PICTURES: &[&str] = &["Thumbnails/thumbnail.png"];
const OFFICE_PICTURES: &[&str] = &["docProps/thumbnail.jpeg", "docProps/thumbnail.png"];
const IWORK_PICTURES: &[&str] = &["preview.jpg", "QuickLook/Thumbnail.jpg"];
const OFFICE_THUMBNAIL_RELATION: &str = "/metadata/thumbnail";

const PSD_HEADER: usize = 26;
const PSD_THUMBNAIL_ID: u16 = 1036;
const PSD_THUMBNAIL_HEADER: usize = 28;
const PSD_JPEG_FORMAT: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedPreview {
    Photoshop,
    EpubCover,
    OpenDocument,
    OfficeOpenXml,
    IWork,
}

#[must_use]
pub fn embedded_preview(entry: &Entry) -> Option<EmbeddedPreview> {
    let mime = mime_of(entry)?;
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match base.as_str() {
        "image/vnd.adobe.photoshop" => Some(EmbeddedPreview::Photoshop),
        "application/epub+zip" => Some(EmbeddedPreview::EpubCover),
        "application/vnd.apple.pages" | "application/vnd.apple.numbers" => Some(EmbeddedPreview::IWork),
        m if is_open_document_package(m) => Some(EmbeddedPreview::OpenDocument),
        m if is_office_package(m) => Some(EmbeddedPreview::OfficeOpenXml),
        _ => None,
    }
}

fn is_open_document_package(mime: &str) -> bool {
    mime.strip_prefix("application/vnd.oasis.opendocument.")
        .is_some_and(|kind| !kind.ends_with("flat-xml") && kind != "database")
}

fn is_office_package(mime: &str) -> bool {
    mime.starts_with("application/vnd.openxmlformats-officedocument.")
        || mime == "application/vnd.ms-officetheme"
        || (mime.starts_with("application/vnd.ms-") && mime.contains(".macroenabled."))
}

fn no_preview() -> Error {
    Error::new(ErrorKind::Unsupported, "file has no preview picture")
}

fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn psd_lengths_at(head: &[u8]) -> Option<u64> {
    if !head.starts_with(b"8BPS") || !matches!(be_u16(head, 4)?, 1 | 2) {
        return None;
    }
    Some(
        (PSD_HEADER as u64)
            .saturating_add(4)
            .saturating_add(u64::from(be_u32(head, PSD_HEADER)?)),
    )
}

fn psd_resources(file: &[u8]) -> Option<(u64, u64)> {
    let lengths_at = psd_lengths_at(file)?;
    let resources_len = u64::from(be_u32(file, usize::try_from(lengths_at).ok()?)?);
    let start = lengths_at.saturating_add(4);
    Some((start, start.saturating_add(resources_len)))
}

#[must_use]
pub fn psd_bytes_needed(head: &[u8]) -> Option<u64> {
    let needed = match psd_resources(head) {
        Some((_, end)) => end,
        None => (psd_lengths_at(head)?).saturating_add(4),
    };
    (needed <= MAX_PSD_RESOURCE_BYTES).then_some(needed)
}

fn even(n: usize) -> Option<usize> {
    n.checked_add(n % 2)
}

#[must_use]
pub fn psd_thumbnail(file: &[u8]) -> Option<Vec<u8>> {
    let (start, end) = psd_resources(file)?;
    let end = usize::try_from(end).ok()?.min(file.len());
    let mut at = usize::try_from(start).ok()?;
    while at < end {
        if file.get(at..at.saturating_add(4))? != b"8BIM" {
            return None;
        }
        let id = be_u16(file, at.saturating_add(4))?;
        let name_len = usize::from(*file.get(at.saturating_add(6))?);
        let size_at = at.saturating_add(6).saturating_add(even(1 + name_len)?);
        let size = usize::try_from(be_u32(file, size_at)?).ok()?;
        let data_at = size_at.saturating_add(4);
        let data = file.get(data_at..data_at.checked_add(size)?.min(end))?;
        if id == PSD_THUMBNAIL_ID {
            return psd_jpeg(data);
        }
        at = data_at.checked_add(even(size)?)?;
    }
    None
}

fn psd_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    if be_u32(data, 0)? != PSD_JPEG_FORMAT {
        return None;
    }
    let len = usize::try_from(be_u32(data, 20)?).ok()?;
    let jpeg = data.get(PSD_THUMBNAIL_HEADER..PSD_THUMBNAIL_HEADER.checked_add(len)?)?;
    jpeg.starts_with(b"\xff\xd8").then(|| jpeg.to_vec())
}

struct Tag<'a> {
    name: &'a str,
    attrs: &'a str,
}

impl Tag<'_> {
    fn attr(&self, wanted: &str) -> Option<String> {
        let mut rest = self.attrs;
        while let Some(eq) = rest.find('=') {
            let name = rest.get(..eq).unwrap_or_default().trim();
            let value = rest.get(eq.saturating_add(1)..).unwrap_or_default().trim_start();
            let quote = value.chars().next().filter(|q| *q == '"' || *q == '\'')?;
            let close = (value.get(1..).unwrap_or_default().find(quote)?).saturating_add(1);
            if local_name(name) == wanted {
                return Some(unescape(value.get(1..close).unwrap_or_default()));
            }
            rest = value.get(close.saturating_add(1)..).unwrap_or_default();
        }
        None
    }
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn start_tags(xml: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut rest = xml;
    std::iter::from_fn(move || loop {
        let open = rest.find('<')?;
        rest = rest.get(open.saturating_add(1)..).unwrap_or_default();
        if let Some(after) = rest.strip_prefix("!--") {
            rest = after
                .get((after.find("-->")?).saturating_add(3)..)
                .unwrap_or_default();
            continue;
        }
        let close = rest.find('>')?;
        let body = rest.get(..close).unwrap_or_default();
        rest = rest.get(close.saturating_add(1)..).unwrap_or_default();
        if body.starts_with(['/', '?', '!']) {
            continue;
        }
        let body = body.strip_suffix('/').unwrap_or(body);
        let split = body.find(char::is_whitespace).unwrap_or(body.len());
        return Some(Tag {
            name: local_name(body.get(..split).unwrap_or_default()),
            attrs: body.get(split..).unwrap_or_default(),
        });
    })
}

fn text_of(bytes: &[u8]) -> Option<&str> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    std::str::from_utf8(bytes).ok()
}

#[must_use]
pub fn epub_package_path(container: &[u8]) -> Option<String> {
    start_tags(text_of(container)?)
        .find(|t| t.name == "rootfile")
        .and_then(|t| t.attr("full-path"))
        .and_then(|p| resolve("", &p))
}

#[must_use]
pub fn epub_cover_path(package: &[u8], package_path: &str) -> Option<String> {
    let xml = text_of(package)?;
    let items: Vec<Tag<'_>> = start_tags(xml).filter(|t| t.name == "item").collect();
    let declared = || {
        items.iter().find(|t| {
            t.attr("properties")
                .is_some_and(|p| p.split_whitespace().any(|w| w == "cover-image"))
        })
    };
    let named = || {
        let id = start_tags(xml)
            .find(|t| t.name == "meta" && t.attr("name").as_deref() == Some("cover"))?
            .attr("content")?;
        items
            .iter()
            .find(|t| t.attr("id").as_deref() == Some(id.as_str()))
    };
    let guessed = || {
        items.iter().find(|t| {
            t.attr("media-type").is_some_and(|m| m.starts_with("image/"))
                && t.attr("id")
                    .is_some_and(|id| id.to_ascii_lowercase().contains("cover"))
        })
    };
    let item = declared().or_else(named).or_else(guessed)?;
    let href = item.attr("href")?;
    let dir = package_path.rsplit_once('/').map_or("", |(d, _)| d);
    resolve(dir, &href)
}

fn resolve(dir: &str, href: &str) -> Option<String> {
    let href = href.split(['#', '?']).next().unwrap_or_default();
    let href = percent_encoding::percent_decode_str(href).decode_utf8().ok()?;
    let mut parts: Vec<&str> = if href.starts_with('/') {
        Vec::new()
    } else {
        dir.split('/').filter(|p| !p.is_empty()).collect()
    };
    for part in href.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[must_use]
pub fn office_thumbnail_path(rels: &[u8]) -> Option<String> {
    start_tags(text_of(rels)?)
        .filter(|t| t.name == "Relationship")
        .find(|t| {
            t.attr("Type")
                .is_some_and(|ty| ty.ends_with(OFFICE_THUMBNAIL_RELATION))
        })
        .and_then(|t| t.attr("Target"))
        .and_then(|target| resolve("", &target))
}

pub async fn embedded_thumbnail(
    source: Arc<dyn Provider>,
    path: &VPath,
    preview: EmbeddedPreview,
    size: u32,
    archive_cache: PathBuf,
) -> Result<Vec<u8>> {
    let picture = match preview {
        EmbeddedPreview::Photoshop => photoshop_picture(source.as_ref(), path).await?,
        EmbeddedPreview::EpubCover => epub_cover(&open_package(source, path, archive_cache).await?).await?,
        EmbeddedPreview::OpenDocument => {
            first_picture(
                &open_package(source, path, archive_cache).await?,
                OPEN_DOCUMENT_PICTURES,
            )
            .await?
        }
        EmbeddedPreview::OfficeOpenXml => {
            office_picture(&open_package(source, path, archive_cache).await?).await?
        }
        EmbeddedPreview::IWork => {
            first_picture(&open_package(source, path, archive_cache).await?, IWORK_PICTURES).await?
        }
    };
    tokio::task::spawn_blocking(move || render_thumbnail(&picture, size, 1))
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, format!("thumbnail worker failed: {e}")))?
}

async fn photoshop_picture(source: &dyn Provider, path: &VPath) -> Result<Vec<u8>> {
    let handle = source.open_read(path, Lane::Interactive).await?;
    let mut file = read_all(handle.as_ref(), HEAD_BYTES).await?;
    for _ in 0..2 {
        let needed = psd_bytes_needed(&file).ok_or_else(no_preview)?;
        if needed <= file.len() as u64 {
            break;
        }
        file = read_all(handle.as_ref(), needed).await?;
    }
    psd_thumbnail(&file).ok_or_else(no_preview)
}

async fn open_package(
    source: Arc<dyn Provider>,
    path: &VPath,
    archive_cache: PathBuf,
) -> Result<ArchiveProvider> {
    tokio::fs::create_dir_all(&archive_cache).await?;
    ArchiveProvider::open(source, path.clone(), archive_cache, Room::default(), None).await
}

async fn epub_cover(book: &ArchiveProvider) -> Result<Vec<u8>> {
    let container = member(book, "META-INF/container.xml", MAX_EPUB_CONTAINER_BYTES).await?;
    let package_path = epub_package_path(&container).ok_or_else(no_preview)?;
    let package = member(book, &package_path, MAX_EPUB_PACKAGE_BYTES).await?;
    let cover = epub_cover_path(&package, &package_path).ok_or_else(no_preview)?;
    member(book, &cover, MAX_EPUB_COVER_BYTES).await
}

async fn office_picture(package: &ArchiveProvider) -> Result<Vec<u8>> {
    let named = match member(package, "_rels/.rels", MAX_PACKAGE_RELS_BYTES).await {
        Ok(rels) => office_thumbnail_path(&rels),
        Err(_) => None,
    };
    if let Some(name) = named {
        if let Ok(picture) = member(package, &name, MAX_PACKAGE_PICTURE_BYTES).await {
            return Ok(picture);
        }
    }
    first_picture(package, OFFICE_PICTURES).await
}

async fn first_picture(package: &ArchiveProvider, names: &[&str]) -> Result<Vec<u8>> {
    for name in names {
        if let Ok(picture) = member(package, name, MAX_PACKAGE_PICTURE_BYTES).await {
            return Ok(picture);
        }
    }
    Err(no_preview())
}

async fn member(book: &ArchiveProvider, name: &str, max: u64) -> Result<Vec<u8>> {
    let path = VPath::from_str_lossless(name)?;
    let handle = book.open_read(&path, Lane::Interactive).await?;
    if handle.size().is_some_and(|s| s > max) {
        return Err(no_preview());
    }
    let bytes = read_all(handle.as_ref(), max.saturating_add(1)).await?;
    if bytes.len() as u64 > max {
        return Err(no_preview());
    }
    Ok(bytes)
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::entry::Kind;

    fn resource(id: u16, name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"8BIM".to_vec();
        out.extend_from_slice(&id.to_be_bytes());
        out.push(u8::try_from(name.len()).unwrap());
        out.extend_from_slice(name);
        if (1 + name.len()) % 2 == 1 {
            out.push(0);
        }
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn thumbnail_resource(format: u32, jpeg: &[u8]) -> Vec<u8> {
        let mut data = format.to_be_bytes().to_vec();
        for v in [160u32, 120, 480, 57_600, u32::try_from(jpeg.len()).unwrap()] {
            data.extend_from_slice(&v.to_be_bytes());
        }
        data.extend_from_slice(&24u16.to_be_bytes());
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(jpeg);
        resource(PSD_THUMBNAIL_ID, b"", &data)
    }

    fn psd(version: u16, colour: &[u8], resources: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"8BPS".to_vec();
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&120u32.to_be_bytes());
        out.extend_from_slice(&160u32.to_be_bytes());
        out.extend_from_slice(&8u16.to_be_bytes());
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&u32::try_from(colour.len()).unwrap().to_be_bytes());
        out.extend_from_slice(colour);
        let all = resources.concat();
        out.extend_from_slice(&u32::try_from(all.len()).unwrap().to_be_bytes());
        out.extend_from_slice(&all);
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(b"layer and image data");
        out
    }

    const JPEG: &[u8] = b"\xff\xd8\xff\xe0 small jpeg \xff\xd9";

    #[test]
    fn photoshop_thumbnail_is_found_past_other_resources() {
        let file = psd(
            1,
            &[7; 768],
            &[
                resource(1005, b"odd", b"abc"),
                resource(1039, b"", &[1; 5]),
                thumbnail_resource(1, JPEG),
            ],
        );
        assert_eq!(psd_thumbnail(&file).as_deref(), Some(JPEG));
        let large = psd(2, &[], &[thumbnail_resource(1, JPEG)]);
        assert_eq!(psd_thumbnail(&large).as_deref(), Some(JPEG), "PSB");
    }

    #[test]
    fn photoshop_bytes_needed_reach_the_end_of_the_resources() {
        let file = psd(1, &[7; 10], &[thumbnail_resource(1, JPEG)]);
        let lengths_at = PSD_HEADER + 4 + 10;
        let res_len = file.len() - (lengths_at + 4) - 4 - 20;
        assert_eq!(psd_bytes_needed(&file), Some((lengths_at + 4 + res_len) as u64));
        assert_eq!(
            psd_bytes_needed(&file[..lengths_at + 3]),
            Some(lengths_at as u64 + 4),
            "the resource length comes first"
        );
        assert_eq!(psd_bytes_needed(&file[..PSD_HEADER + 3]), None);
        assert_eq!(psd_bytes_needed(b"8BPS\x00\x03"), None);
        let mut far = psd(1, &[], &[]);
        let at = PSD_HEADER + 4;
        let fits = MAX_PSD_RESOURCE_BYTES - (PSD_HEADER as u64 + 8);
        far[at..at + 4].copy_from_slice(&u32::try_from(fits + 1).unwrap().to_be_bytes());
        assert_eq!(psd_bytes_needed(&far), None, "over the cap");
        far[at..at + 4].copy_from_slice(&u32::try_from(fits).unwrap().to_be_bytes());
        assert_eq!(psd_bytes_needed(&far), Some(MAX_PSD_RESOURCE_BYTES), "at the cap");
        let eight_million = 8_000_000 - (PSD_HEADER as u64 + 8);
        far[at..at + 4].copy_from_slice(&u32::try_from(eight_million).unwrap().to_be_bytes());
        assert_eq!(psd_bytes_needed(&far), Some(8_000_000), "eight million bytes fit");
        let mut colour = psd(1, &[], &[]);
        colour[PSD_HEADER..PSD_HEADER + 4]
            .copy_from_slice(&u32::try_from(MAX_PSD_RESOURCE_BYTES).unwrap().to_be_bytes());
        assert_eq!(
            psd_bytes_needed(&colour[..PSD_HEADER + 4]),
            None,
            "colour data over the cap"
        );
    }

    #[test]
    fn photoshop_files_without_a_usable_thumbnail_have_none() {
        let good = psd(1, &[], &[thumbnail_resource(1, JPEG)]);
        let mut not_psd = good.clone();
        not_psd[0] = b'9';
        let mut version = good.clone();
        version[5] = 3;
        let mut wrong_sig = good.clone();
        let at = PSD_HEADER + 8;
        wrong_sig[at] = b'X';
        let cases = [
            ("not a Photoshop file", not_psd),
            ("unknown version", version),
            ("resource without 8BIM", wrong_sig),
            ("raw thumbnail", psd(1, &[], &[thumbnail_resource(0, JPEG)])),
            ("not a JPEG", psd(1, &[], &[thumbnail_resource(1, b"GIF89a....")])),
            ("no thumbnail", psd(1, &[], &[resource(1005, b"", &[0; 16])])),
            ("cut short", good[..good.len() - 40].to_vec()),
            ("empty", Vec::new()),
        ];
        for (what, file) in cases {
            assert_eq!(psd_thumbnail(&file), None, "{what}");
        }
    }

    #[test]
    fn a_thumbnail_past_the_resource_section_is_not_read() {
        let first = resource(1005, b"", &[0; 4]);
        let mut file = psd(1, &[], &[first.clone(), thumbnail_resource(1, JPEG)]);
        assert_eq!(psd_thumbnail(&file).as_deref(), Some(JPEG));
        let at = PSD_HEADER + 4;
        file[at..at + 4].copy_from_slice(&u32::try_from(first.len()).unwrap().to_be_bytes());
        assert_eq!(psd_thumbnail(&file), None);
    }

    const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <!-- <rootfile full-path="wrong.opf"/> -->
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

    #[test]
    fn the_package_is_where_the_container_points() {
        assert_eq!(
            epub_package_path(CONTAINER.as_bytes()).as_deref(),
            Some("OEBPS/content.opf")
        );
        let bom = [b"\xEF\xBB\xBF".as_slice(), CONTAINER.as_bytes()].concat();
        assert_eq!(epub_package_path(&bom).as_deref(), Some("OEBPS/content.opf"));
        assert_eq!(epub_package_path(b"<container/>"), None);
        assert_eq!(epub_package_path(b"\xff\xfe<"), None);
        assert_eq!(
            epub_package_path(b"<rootfile full-path='../x.opf'/>"),
            None,
            "outside the book"
        );
    }

    #[test]
    fn empty_comments_and_stray_brackets_do_not_hide_the_package() {
        for container in [
            "<!----><rootfile full-path='a.opf'/>",
            "<!--x--><rootfile full-path='a.opf'/>",
            "<><rootfile full-path='a.opf'/>",
            "<t \u{e9}><rootfile full-path='a.opf'/>",
        ] {
            assert_eq!(
                epub_package_path(container.as_bytes()).as_deref(),
                Some("a.opf"),
                "{container}"
            );
        }
    }

    fn package(manifest: &str, metadata: &str) -> String {
        format!(
            r#"<package xmlns="http://www.idpf.org/2007/opf"><metadata>{metadata}</metadata><manifest>{manifest}</manifest></package>"#
        )
    }

    #[test]
    fn epub3_cover_is_the_item_marked_cover_image() {
        let opf = package(
            r#"<item id="a" href="text/one.xhtml" media-type="application/xhtml+xml"/>
               <item id="b" properties="nav cover-image" href="../Images/Cover%20Art.jpg" media-type="image/jpeg"/>"#,
            r#"<meta name="cover" content="a"/>"#,
        );
        assert_eq!(
            epub_cover_path(opf.as_bytes(), "OEBPS/content.opf").as_deref(),
            Some("Images/Cover Art.jpg")
        );
    }

    #[test]
    fn epub2_cover_is_named_in_the_metadata() {
        let opf = package(
            r#"<opf:item id="x" href="p.png" media-type="image/png"/>
               <opf:item href='images/c&amp;d.jpg' id='the-pic' media-type='image/jpeg'/>"#,
            r#"<opf:meta content="the-pic" name="cover"/>"#,
        );
        assert_eq!(
            epub_cover_path(opf.as_bytes(), "content.opf").as_deref(),
            Some("images/c&d.jpg")
        );
    }

    #[test]
    fn only_the_meta_called_cover_names_the_cover() {
        let opf = package(
            r#"<item id="pic" href="p.png" media-type="image/png"/>"#,
            r#"<meta name="generator" content="none"/><meta property="x" content="none"/><meta name="cover" content="pic"/>"#,
        );
        assert_eq!(
            epub_cover_path(opf.as_bytes(), "content.opf").as_deref(),
            Some("p.png")
        );
    }

    #[test]
    fn an_image_called_cover_is_the_last_guess() {
        let opf = package(
            r#"<item id="page" href="cover.xhtml" media-type="application/xhtml+xml"/>
               <item id="CoverImage" href="/img/front.jpg#x" media-type="image/jpeg"/>"#,
            "",
        );
        assert_eq!(
            epub_cover_path(opf.as_bytes(), "a/b/content.opf").as_deref(),
            Some("img/front.jpg")
        );
    }

    #[test]
    fn books_without_a_cover_have_none() {
        for (what, opf) in [
            (
                "no cover",
                package(r#"<item id="p" href="p.jpg" media-type="image/jpeg"/>"#, ""),
            ),
            (
                "meta names a missing item",
                package(
                    r#"<item id="p" href="p.jpg" media-type="image/jpeg"/>"#,
                    r#"<meta name="cover" content="gone"/>"#,
                ),
            ),
            (
                "unquoted attribute",
                package(r"<item properties=cover-image href=c.jpg/>", ""),
            ),
            (
                "outside the book",
                package(r#"<item properties="cover-image" href="../../c.jpg"/>"#, ""),
            ),
            ("no href", package(r#"<item properties="cover-image"/>"#, "")),
            (
                "unclosed tag",
                "<package><item properties=\"cover-image\" href=\"c.jpg\"".into(),
            ),
        ] {
            assert_eq!(
                epub_cover_path(opf.as_bytes(), "OEBPS/content.opf"),
                None,
                "{what}"
            );
        }
    }

    #[test]
    fn office_thumbnail_is_the_package_relation_of_that_type() {
        let rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" Target="/docProps/Thumb%201.jpeg"/>
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
        assert_eq!(
            office_thumbnail_path(rels).as_deref(),
            Some("docProps/Thumb 1.jpeg")
        );
        let none = br#"<Relationships><Relationship Type="x/officeDocument" Target="word/document.xml"/>
<Thumbnail Type="a/metadata/thumbnail" Target="t.jpeg"/></Relationships>"#;
        assert_eq!(office_thumbnail_path(none), None);
        assert_eq!(
            office_thumbnail_path(br#"<Relationship Type="a/metadata/thumbnail" Target="../t.jpeg"/>"#),
            None
        );
        assert_eq!(
            office_thumbnail_path(br#"<Relationship Type="a/metadata/thumbnail"/>"#),
            None
        );
        assert_eq!(office_thumbnail_path(b"\xff"), None);
    }

    #[test]
    fn files_that_save_a_preview_inside_are_known_by_their_type() {
        let preview = |name: &str| embedded_preview(&Entry::new(name.as_bytes(), Kind::File));
        assert_eq!(preview("a.psd"), Some(EmbeddedPreview::Photoshop));
        assert_eq!(preview("a.PSB"), Some(EmbeddedPreview::Photoshop));
        assert_eq!(preview("a.epub"), Some(EmbeddedPreview::EpubCover));
        for name in [
            "a.odt", "a.ods", "a.odp", "a.odg", "a.ott", "a.ots", "a.otp", "a.otg", "a.oth", "a.odm",
        ] {
            assert_eq!(preview(name), Some(EmbeddedPreview::OpenDocument), "{name}");
        }
        for name in [
            "a.docx", "a.docm", "a.dotx", "a.dotm", "a.xlsx", "a.xlsm", "a.xlsb", "a.xltx", "a.xltm",
            "a.pptx", "a.pptm", "a.ppsx", "a.ppsm", "a.potx", "a.potm", "a.thmx",
        ] {
            assert_eq!(preview(name), Some(EmbeddedPreview::OfficeOpenXml), "{name}");
        }
        assert_eq!(preview("a.pages"), Some(EmbeddedPreview::IWork));
        assert_eq!(preview("a.Numbers"), Some(EmbeddedPreview::IWork));
        for name in [
            "a.xcf", "a.kra", "a.blend", "a.nds", "a.jpg", "noext", "a.doc", "a.xls", "a.ppt", "a.xlam",
            "a.fodt", "a.fods", "a.fodg", "a.odb", "a.vsdx",
        ] {
            assert_eq!(preview(name), None, "{name}");
        }
        let mut served = Entry::new(b"book", Kind::File);
        served.content_type = Some("application/epub+zip; charset=binary".into());
        assert_eq!(embedded_preview(&served), Some(EmbeddedPreview::EpubCover));
    }
}
