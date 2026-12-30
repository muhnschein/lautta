// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used
)]

use lautta_core::app::Core;
use lautta_core::app_viewers::Previews;
use lautta_core::locations::{Location, LocationKind, LocationRegistry};
use lautta_core::paths::AppPaths;
use lautta_core::provider::memory::MemoryProvider;
use lautta_core::{ErrorKind, Uri};
use std::io::Write;
use std::sync::Arc;

struct Home {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    core: Arc<Core>,
    nas: MemoryProvider,
    previews: Arc<Previews>,
}

async fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["Documents", "Pictures"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let paths = AppPaths::new(&root);
    let registry = LocationRegistry::with_media_root(paths.clone(), root.join("media"));
    let core = Core::open_with(paths, registry).await.unwrap();
    let nas = MemoryProvider::default();
    let loc = Location::remote(
        "nv-nas",
        LocationKind::Server {
            provider: "sftp".into(),
        },
        "NAS",
        Some("sftp://nas.home".into()),
    );
    core.locations.register(loc, Arc::new(nas.clone()));
    let previews = core.previews(&tokio::runtime::Handle::current()).unwrap();
    Home {
        _dir: dir,
        root,
        core,
        nas,
        previews,
    }
}

async fn thumbnail(h: &Home, uri: &str, size: u32) -> Result<image::RgbImage, lautta_core::Error> {
    let t = h
        .previews
        .request(Arc::clone(&h.core), Uri::parse(uri).unwrap(), size);
    t.rx.await
        .unwrap()
        .map(|b| image::load_from_memory(&b).unwrap().to_rgb8())
}

fn picture(w: u32, h: u32, colour: [u8; 3], format: image::ImageFormat) -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb(colour)));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn jpeg(w: u32, h: u32, colour: [u8; 3]) -> Vec<u8> {
    picture(w, h, colour, image::ImageFormat::Jpeg)
}

fn be32(n: usize) -> [u8; 4] {
    u32::try_from(n).unwrap().to_be_bytes()
}

fn photoshop(colour_data: usize, thumb: &[u8]) -> Vec<u8> {
    let mut res = b"8BIM".to_vec();
    res.extend_from_slice(&1036u16.to_be_bytes());
    res.extend_from_slice(&[0, 0]);
    res.extend_from_slice(&be32(28 + thumb.len()));
    res.extend_from_slice(&be32(1));
    for v in [160, 120, 480, 57_600, thumb.len()] {
        res.extend_from_slice(&be32(v));
    }
    res.extend_from_slice(&[0, 24, 0, 1]);
    res.extend_from_slice(thumb);
    if res.len() % 2 == 1 {
        res.push(0);
    }
    let mut out = b"8BPS\x00\x01\x00\x00\x00\x00\x00\x00\x00\x03".to_vec();
    out.extend_from_slice(&be32(120));
    out.extend_from_slice(&be32(160));
    out.extend_from_slice(&[0, 8, 0, 3]);
    out.extend_from_slice(&be32(colour_data));
    out.resize(out.len() + colour_data, 9);
    out.extend_from_slice(&be32(res.len()));
    out.extend_from_slice(&res);
    out.extend_from_slice(&[0; 64]);
    out
}

fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

const CONTAINER: &[u8] = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

const PACKAGE: &[u8] = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <manifest>
    <item id="t" href="text/one.xhtml" media-type="application/xhtml+xml"/>
    <item id="c" href="images/cover.png" media-type="image/png" properties="cover-image"/>
  </manifest>
</package>"#;

fn book(cover: &[u8]) -> Vec<u8> {
    package(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", PACKAGE),
        ("OEBPS/text/one.xhtml", b"<html/>"),
        ("OEBPS/images/cover.png", cover),
    ])
}

fn open_reads(nas: &MemoryProvider) -> usize {
    nas.calls().iter().filter(|c| c.starts_with("open_read")).count()
}

fn is_colour(img: &image::RgbImage, want: [u8; 3]) -> bool {
    let p = img.get_pixel(img.width() / 2, img.height() / 2).0;
    p.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 24)
}

#[tokio::test]
async fn a_photoshop_file_shows_the_picture_saved_inside_it() {
    let h = home().await;
    std::fs::write(
        h.root.join("Pictures/a.psd"),
        photoshop(768, &jpeg(160, 120, [20, 160, 40])),
    )
    .unwrap();
    let img = thumbnail(&h, "lautta://user-pictures/a.psd", 128).await.unwrap();
    assert_eq!(img.dimensions(), (128, 96), "shrunk, shape kept");
    assert!(is_colour(&img, [20, 160, 40]));

    h.nas
        .add_file("far.psb", &photoshop(200_000, &jpeg(160, 120, [200, 30, 30])), 0);
    let img = thumbnail(&h, "lautta://nv-nas/far.psb", 256).await.unwrap();
    assert_eq!(img.dimensions(), (160, 120), "never enlarged");
    assert!(is_colour(&img, [200, 30, 30]), "found past the first 64 KiB");
}

#[tokio::test]
async fn a_photoshop_file_without_a_saved_picture_keeps_its_glyph() {
    let h = home().await;
    let mut file = photoshop(0, &jpeg(16, 16, [0, 0, 0]));
    file[38] = 0;
    std::fs::write(h.root.join("Pictures/a.psd"), &file).unwrap();
    let err = thumbnail(&h, "lautta://user-pictures/a.psd", 128)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(h.previews.cache().is_empty());
}

#[tokio::test]
async fn an_ebook_shows_its_cover() {
    let h = home().await;
    let cover = picture(60, 90, [30, 60, 200], image::ImageFormat::Png);
    std::fs::write(h.root.join("Documents/b.epub"), book(&cover)).unwrap();
    let img = thumbnail(&h, "lautta://user-documents/b.epub", 128)
        .await
        .unwrap();
    assert_eq!(img.dimensions(), (60, 90));
    assert!(is_colour(&img, [30, 60, 200]));

    h.nas.add_file("b.epub", &book(&cover), 0);
    let img = thumbnail(&h, "lautta://nv-nas/b.epub", 32).await.unwrap();
    assert_eq!(img.dimensions(), (60, 90), "already small");
    assert_eq!(h.previews.cache().len(), 2);
}

#[tokio::test]
async fn an_ebook_without_a_readable_cover_keeps_its_glyph() {
    let h = home().await;
    let no_cover = package(&[
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", br"<package><manifest/></package>"),
    ]);
    let broken_cover = book(b"not a picture");
    let big_cover = book(&vec![0u8; 8 * 1024 * 1024 + 1]);
    for (name, data) in [
        ("none.epub", no_cover),
        ("broken.epub", broken_cover),
        ("big.epub", big_cover),
        ("zip.epub", b"not a zip".to_vec()),
    ] {
        std::fs::write(h.root.join("Documents").join(name), data).unwrap();
        let err = thumbnail(&h, &format!("lautta://user-documents/{name}"), 64)
            .await
            .unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::Unsupported | ErrorKind::ProtocolError),
            "{name}: {err:?}"
        );
    }
    assert!(h.previews.cache().is_empty());
}

#[tokio::test]
async fn server_files_are_not_read_for_previews_in_battery_saving_or_with_the_switch_off() {
    let h = home().await;
    let cover = picture(8, 8, [1, 2, 3], image::ImageFormat::Png);
    h.nas.add_file("b.epub", &book(&cover), 0);
    h.nas
        .add_file("a.psd", &photoshop(0, &jpeg(16, 16, [9, 9, 9])), 0);
    h.core.set_power_save(true);
    for u in ["lautta://nv-nas/b.epub", "lautta://nv-nas/a.psd"] {
        let err = thumbnail(&h, u, 64).await.unwrap_err();
        assert_eq!(err.message, "battery saving: server files not read", "{u}");
    }
    assert_eq!(open_reads(&h.nas), 0);
    h.core.set_power_save(false);
    let mut s = h.core.settings();
    s.thumbnails_remote = false;
    h.core.apply_settings(s);
    for u in ["lautta://nv-nas/b.epub", "lautta://nv-nas/a.psd"] {
        let err = thumbnail(&h, u, 64).await.unwrap_err();
        assert_eq!(err.message, "no app thumbnail for this file", "{u}");
    }
    assert_eq!(open_reads(&h.nas), 0);

    std::fs::write(h.root.join("Documents/b.epub"), book(&cover)).unwrap();
    h.core.set_power_save(true);
    assert!(
        thumbnail(&h, "lautta://user-documents/b.epub", 64).await.is_ok(),
        "files on the phone are cheap to read"
    );
}

fn png(colour: [u8; 3]) -> Vec<u8> {
    picture(40, 30, colour, image::ImageFormat::Png)
}

async fn colour_of(h: &Home, name: &str, data: &[u8]) -> Result<[u8; 3], lautta_core::Error> {
    std::fs::write(h.root.join("Documents").join(name), data).unwrap();
    let img = thumbnail(h, &format!("lautta://user-documents/{name}"), 64).await?;
    Ok(img.get_pixel(img.width() / 2, img.height() / 2).0)
}

fn near(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 24)
}

const GREEN: [u8; 3] = [20, 160, 40];
const BLUE: [u8; 3] = [30, 60, 200];
const RED: [u8; 3] = [200, 30, 30];

#[tokio::test]
async fn an_opendocument_file_shows_the_preview_saved_inside_it() {
    let h = home().await;
    for name in ["a.odt", "b.ods", "c.odp", "d.odg"] {
        let file = package(&[
            ("mimetype", b"application/vnd.oasis.opendocument.text"),
            ("content.xml", b"<office:document-content/>"),
            ("Thumbnails/thumbnail.png", &png(GREEN)),
        ]);
        let got = colour_of(&h, name, &file).await.unwrap();
        assert!(near(got, GREEN), "{name}: {got:?}");
    }
    let without = package(&[("content.xml", b"<office:document-content/>")]);
    let err = colour_of(&h, "e.odt", &without).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

const RELS: &[u8] = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" Target="docProps/custom.jpeg"/>
</Relationships>"#;

#[tokio::test]
async fn an_office_file_shows_the_preview_its_package_names() {
    let h = home().await;
    let named = package(&[
        ("_rels/.rels", RELS),
        ("docProps/thumbnail.jpeg", &jpeg(40, 30, RED)),
        ("docProps/custom.jpeg", &jpeg(40, 30, BLUE)),
    ]);
    assert!(near(colour_of(&h, "a.docx", &named).await.unwrap(), BLUE));
    let usual_place = package(&[
        ("_rels/.rels", RELS),
        ("docProps/thumbnail.jpeg", &jpeg(40, 30, RED)),
    ]);
    assert!(
        near(colour_of(&h, "b.xlsx", &usual_place).await.unwrap(), RED),
        "the named picture is missing"
    );
    let no_rels = package(&[("docProps/thumbnail.png", &png(GREEN))]);
    assert!(near(colour_of(&h, "c.pptm", &no_rels).await.unwrap(), GREEN));
    for (name, file) in [
        (
            "d.pptx",
            package(&[("_rels/.rels", RELS), ("ppt/presentation.xml", b"<p/>")]),
        ),
        (
            "e.docx",
            package(&[
                ("_rels/.rels", RELS),
                ("docProps/thumbnail.wmf", b"\xd7\xcd\xc6\x9a"),
            ]),
        ),
        ("f.docx", b"\xd0\xcf\x11\xe0 an encrypted document".to_vec()),
    ] {
        let err = colour_of(&h, name, &file).await.unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::Unsupported | ErrorKind::ProtocolError),
            "{name}: {err:?}"
        );
    }
    assert_eq!(h.previews.cache().len(), 3);
}

fn padded(data: &[u8], len: usize) -> Vec<u8> {
    let mut padded = data.to_vec();
    padded.resize(len, b' ');
    padded
}

#[tokio::test]
async fn parts_just_under_their_size_caps_still_give_a_preview() {
    let h = home().await;
    let cover = padded(&jpeg(40, 30, BLUE), 8_000_000);
    let big_book = package(&[
        ("META-INF/container.xml", &padded(CONTAINER, 60_000)),
        ("OEBPS/content.opf", &padded(PACKAGE, 1_000_000)),
        ("OEBPS/images/cover.png", &cover),
    ]);
    assert!(near(colour_of(&h, "a.epub", &big_book).await.unwrap(), BLUE));
    let office = package(&[
        ("_rels/.rels", &padded(RELS, 60_000)),
        ("docProps/custom.jpeg", &cover),
    ]);
    assert!(near(colour_of(&h, "b.docx", &office).await.unwrap(), BLUE));
}

#[tokio::test]
async fn a_container_of_exactly_sixty_four_kib_is_read_to_its_last_byte() {
    let h = home().await;
    let rootfile = br#"<rootfile full-path="OEBPS/content.opf"/>"#;
    let mut container = vec![b' '; 64 * 1024 - rootfile.len()];
    container.extend_from_slice(rootfile);
    let exact = package(&[
        ("META-INF/container.xml", &container),
        ("OEBPS/content.opf", PACKAGE),
        ("OEBPS/images/cover.png", &jpeg(40, 30, BLUE)),
    ]);
    assert!(near(colour_of(&h, "a.epub", &exact).await.unwrap(), BLUE));
    container.insert(0, b' ');
    let over = package(&[
        ("META-INF/container.xml", &container),
        ("OEBPS/content.opf", PACKAGE),
        ("OEBPS/images/cover.png", &jpeg(40, 30, BLUE)),
    ]);
    let err = colour_of(&h, "b.epub", &over).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

#[tokio::test]
async fn an_iwork_file_shows_its_preview() {
    let h = home().await;
    let both = package(&[
        ("Index/Document.iwa", b"\x00"),
        ("QuickLook/Thumbnail.jpg", &jpeg(40, 30, RED)),
        ("preview.jpg", &jpeg(40, 30, BLUE)),
    ]);
    assert!(near(colour_of(&h, "a.pages", &both).await.unwrap(), BLUE));
    let older = package(&[("QuickLook/Thumbnail.jpg", &jpeg(40, 30, RED))]);
    assert!(near(colour_of(&h, "b.numbers", &older).await.unwrap(), RED));
}
