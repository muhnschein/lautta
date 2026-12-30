// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::sample::{
    build, page, Spec, LOCKED_AES256, LOCKED_OWNER_PASSWORD, LOCKED_PASSWORD, LOCKED_RC4, RED_SQUARE,
};
use super::*;

fn pixel(p: &RenderedPage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * p.width + x) * 4) as usize;
    [p.rgba[i], p.rgba[i + 1], p.rgba[i + 2], p.rgba[i + 3]]
}

const RED: [u8; 4] = [255, 0, 0, 255];
const WHITE_PX: [u8; 4] = [255, 255, 255, 255];

#[test]
fn pages_and_sizes_are_read() {
    let doc = PdfDocument::open(build(&[page(100, 200, ""), page(300, 150, "")])).unwrap();
    assert_eq!(doc.page_count(), 2);
    assert_eq!(
        doc.page_sizes(),
        [
            PageSize {
                width: 100.0,
                height: 200.0
            },
            PageSize {
                width: 300.0,
                height: 150.0
            }
        ]
    );
    assert_eq!(format!("{doc:?}"), "PdfDocument { pages: 2, .. }");
}

#[test]
fn a_page_renders_at_the_asked_width_on_white() {
    let doc = PdfDocument::open(build(&[page(100, 200, RED_SQUARE)])).unwrap();
    let r = doc.render(0, 200).unwrap();
    assert_eq!((r.width, r.height), (200, 400), "twice the points, aspect kept");
    assert_eq!(r.rgba.len(), 200 * 400 * 4);
    assert_eq!(pixel(&r, 20, 380), RED);
    assert_eq!(pixel(&r, 180, 20), WHITE_PX, "the background is white");
    assert_eq!(pixel(&r, 120, 380), WHITE_PX, "the square ends at 50 pt");
}

#[test]
fn annotations_are_drawn_like_the_page() {
    let mut doc = sample::Doc::new(vec![page(100, 100, "")]);
    let appearance = doc.ahead(1);
    let annot = doc.object(&format!(
        "<< /Type /Annot /Subtype /Square /Rect [0 0 50 50] /AP << /N {appearance} >> >>"
    ));
    doc.object(&format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 50 50] /Length {} >>\nstream\n{RED_SQUARE}\nendstream",
        RED_SQUARE.len()
    ));
    doc.page_entry(0, &format!("/Annots [{annot}]"));
    let r = PdfDocument::open(doc.build()).unwrap().render(0, 100).unwrap();
    assert_eq!(pixel(&r, 20, 80), RED);
    assert_eq!(pixel(&r, 80, 20), WHITE_PX);
}

const BLACK_LEFT_HALF: &str = "0 g 0 0 50 100 re f";
const YELLOW_PAGE: &str = "1 1 0 rg 0 0 100 100 re f";
const BLACK: [u8; 4] = [0, 0, 0, 255];
const YELLOW: [u8; 4] = [255, 255, 0, 255];

fn form(entries: &str, content: &str) -> String {
    format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] {entries} /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
}

fn state(entries: &str) -> String {
    format!("/Resources << /ExtGState << /G << {entries} >> >> >>")
}

fn drawn_over_black_left_half(content: &str, state: &str, group: &str) -> [[u8; 4]; 2] {
    let mut doc = super::sample::Doc::new(vec![page(
        100,
        100,
        &format!("{BLACK_LEFT_HALF} {content} /X Do"),
    )]);
    let group = doc.object(group);
    doc.page_resource(
        0,
        &format!("/XObject << /X {group} >> /ExtGState << /G << {state} >> >>"),
    );
    let r = PdfDocument::open(doc.build()).unwrap().render(0, 100).unwrap();
    [pixel(&r, 25, 50), pixel(&r, 75, 50)]
}

#[test]
fn a_highlight_keeps_the_text_under_it() {
    let multiply = state("/BM /Multiply");
    let highlight = format!("/G gs {YELLOW_PAGE}");
    for group in [
        "",
        "/Group << /S /Transparency >>",
        "/Group << /S /Transparency /K true >>",
    ] {
        let mut doc = super::sample::Doc::new(vec![page(100, 100, BLACK_LEFT_HALF)]);
        let appearance = doc.object(&form(&format!("{group} {multiply}"), &highlight));
        let annot = doc.object(&format!(
            "<< /Type /Annot /Subtype /Highlight /Rect [0 0 100 100] /AP << /N {appearance} >> >>"
        ));
        doc.page_entry(0, &format!("/Annots [{annot}]"));
        let r = PdfDocument::open(doc.build()).unwrap().render(0, 100).unwrap();
        assert_eq!(pixel(&r, 25, 50), BLACK, "{group}");
        assert_eq!(pixel(&r, 75, 50), YELLOW, "{group}");
    }
}

#[test]
fn a_group_in_the_page_blends_with_what_is_under_it() {
    let inside = form(
        &format!("/Group << /S /Transparency >> {}", state("/BM /Multiply")),
        &format!("/G gs {YELLOW_PAGE}"),
    );
    assert_eq!(drawn_over_black_left_half("", "", &inside), [BLACK, YELLOW]);
    let plain = form("/Group << /S /Transparency >>", YELLOW_PAGE);
    assert_eq!(
        drawn_over_black_left_half("/G gs", "/BM /Multiply", &plain),
        [BLACK, YELLOW],
        "the blend mode of the group itself"
    );
}

#[test]
fn an_isolated_group_does_not_blend_with_the_page() {
    let group = form(
        &format!("/Group << /S /Transparency /I true >> {}", state("/BM /Multiply")),
        &format!("/G gs {YELLOW_PAGE}"),
    );
    assert_eq!(drawn_over_black_left_half("", "", &group), [YELLOW, YELLOW]);
}

#[test]
fn a_see_through_group_fades_as_one() {
    let group = form(
        "/Group << /S /Transparency >>",
        &format!("{BLACK_LEFT_HALF} {YELLOW_PAGE}"),
    );
    let [left, right] = drawn_over_black_left_half("1 g 0 0 100 100 re f /G gs", "/ca 0.5", &group);
    assert_eq!(left, right, "the black inside the group stays hidden");
    assert!((126..=129).contains(&right[2]), "half of the yellow: {right:?}");
}

#[test]
fn groups_inside_groups_each_end_where_they_should() {
    const PLAIN: &str = "/X Do";
    const HALF: &str = "/G gs /X Do";
    let half = "/ExtGState << /G << /ca 0.5 >> >>";
    let group = "/Group << /S /Transparency >>";
    for (outer, inner) in [(HALF, PLAIN), (PLAIN, HALF)] {
        let mut doc = super::sample::Doc::new(vec![page(
            100,
            100,
            &format!("q {outer} Q 1 0 0 rg 0 0 100 20 re f"),
        )]);
        let innermost = doc.object(&form(group, YELLOW_PAGE));
        let around = doc.object(&form(
            &format!("{group} /Resources << /XObject << /X {innermost} >> {half} >>"),
            &format!("q {inner} Q 0 g 0 80 100 20 re f"),
        ));
        doc.page_resource(0, &format!("/XObject << /X {around} >> {half}"));
        let r = PdfDocument::open(doc.build()).unwrap().render(0, 100).unwrap();
        let black = if outer == HALF { 126..=129 } else { 0..=0 };
        assert!(
            black.contains(&pixel(&r, 50, 10)[0]),
            "{outer}: after the inner group"
        );
        assert!(
            (126..=129).contains(&pixel(&r, 50, 50)[2]),
            "{outer}: the inner group"
        );
        assert_eq!(pixel(&r, 50, 90), RED, "{outer}: after both groups");
    }
}

#[test]
fn a_mask_hides_parts_of_a_group() {
    let mut doc = super::sample::Doc::new(vec![page(100, 100, "/G gs /X Do")]);
    let group = doc.object(&form("/Group << /S /Transparency >>", YELLOW_PAGE));
    let mask = doc.object(&form(
        "/Group << /S /Transparency /CS /DeviceGray >>",
        "1 g 50 0 50 100 re f",
    ));
    doc.page_resource(
        0,
        &format!("/XObject << /X {group} >> /ExtGState << /G << /SMask << /S /Luminosity /G {mask} >> >> >>"),
    );
    let r = PdfDocument::open(doc.build()).unwrap().render(0, 100).unwrap();
    assert_eq!(pixel(&r, 25, 50), WHITE_PX);
    assert_eq!(pixel(&r, 75, 50), YELLOW);
}

#[test]
fn rotated_pages_are_shown_upright() {
    let rotated = Spec {
        w: 100,
        h: 200,
        rotate: 90,
        content: RED_SQUARE.to_owned(),
    };
    let doc = PdfDocument::open(build(&[rotated])).unwrap();
    assert_eq!(
        doc.page_sizes()[0],
        PageSize {
            width: 200.0,
            height: 100.0
        }
    );
    let r = doc.render(0, 200).unwrap();
    assert_eq!((r.width, r.height), (200, 100));
    assert_eq!(pixel(&r, 10, 10), RED);
    assert_eq!(pixel(&r, 10, 90), WHITE_PX);
}

#[test]
fn page_numbers_out_of_range_fail() {
    let doc = PdfDocument::open(build(&[page(100, 100, "")])).unwrap();
    assert_eq!(doc.render(1, 100), Err(PdfError::NoSuchPage));
    assert_eq!(doc.render(usize::MAX, 100), Err(PdfError::NoSuchPage));
}

#[test]
fn garbage_and_empty_documents_are_refused() {
    assert_eq!(
        PdfDocument::open(b"this is not a pdf".to_vec()).unwrap_err(),
        PdfError::Invalid
    );
    assert_eq!(PdfDocument::open(Vec::new()).unwrap_err(), PdfError::Invalid);
    assert_eq!(PdfDocument::open(build(&[])).unwrap_err(), PdfError::Empty);
}

#[test]
fn a_damaged_cross_reference_table_is_repaired() {
    let mut bytes = build(&[page(100, 200, RED_SQUARE)]);
    let at = bytes.windows(9).position(|w| w == b"startxref").unwrap();
    bytes.truncate(at);
    bytes.extend_from_slice(b"startxref\n999999\n%%EOF\n");
    let doc = PdfDocument::open(bytes).unwrap();
    assert_eq!(pixel(&doc.render(0, 100).unwrap(), 10, 190), RED);
}

#[test]
fn password_protected_documents_are_named_as_such() {
    let mut bytes = build(&[page(100, 100, RED_SQUARE)]);
    let at = bytes.windows(7).position(|w| w == b"trailer").unwrap();
    let tail = String::from_utf8(bytes.split_off(at)).unwrap();
    let enc = format!(
        "/Encrypt << /Filter /Standard /V 2 /R 3 /Length 128 /P -4 /O <{o}> /U <{u}> >> /ID [<{id}> <{id}>]",
        o = "11".repeat(32),
        u = "22".repeat(32),
        id = "33".repeat(16)
    );
    bytes.extend_from_slice(
        tail.replace("/Root 1 0 R", &format!("/Root 1 0 R {enc}"))
            .as_bytes(),
    );
    assert_eq!(PdfDocument::open(bytes).unwrap_err(), PdfError::Encrypted);
}

#[test]
fn oversized_files_are_refused_before_parsing() {
    let big = vec![b' '; MAX_PDF_BYTES.to_usize() + 1];
    assert_eq!(PdfDocument::open(big).unwrap_err(), PdfError::TooLarge);
}

#[test]
fn renders_stay_within_the_edge_limit() {
    let a4 = PageSize {
        width: 595.0,
        height: 842.0,
    };
    assert!((render_scale(a4, 1190) - 2.0).abs() < 1e-6, "fit to width");
    assert!(
        (render_scale(a4, 0) - 1.0 / 595.0).abs() < 1e-9,
        "at least one pixel"
    );
    assert!((render_scale(a4, 100_000) * 842.0 - MAX_EDGE.to_f32()).abs() < 0.01);
    let strip = PageSize {
        width: 100.0,
        height: 10_000.0,
    };
    assert!((render_scale(strip, 1000) * 10_000.0 - MAX_EDGE.to_f32()).abs() < 0.01);
    let zero = PageSize {
        width: 0.0,
        height: 0.0,
    };
    assert!((render_scale(zero, 10) - 10.0).abs() < 1e-6);
}

#[test]
fn a_huge_page_renders_within_the_limits() {
    let doc = PdfDocument::open(build(&[page(14_400, 14_400, RED_SQUARE)])).unwrap();
    let r = doc.render(0, 100_000).unwrap();
    assert_eq!((r.width, r.height), (MAX_EDGE, MAX_EDGE));
}

#[test]
fn a_landscape_page_gives_its_left_square_as_tall_as_asked() {
    let content = "1 0 0 rg 0 100 50 50 re f 0 0 1 rg 150 0 150 150 re f";
    let doc = PdfDocument::open(build(&[page(300, 150, content)])).unwrap();
    let r = doc.render_top_left_square(0, 75).unwrap();
    assert_eq!((r.width, r.height), (75, 75), "half the points");
    assert_eq!(r.rgba.len(), 75 * 75 * 4);
    assert_eq!(pixel(&r, 1, 1), RED, "top left corner");
    assert_eq!(pixel(&r, 30, 30), WHITE_PX);
    assert_eq!(pixel(&r, 73, 1), WHITE_PX, "the blue right half is not in it");
    assert_eq!(pixel(&r, 73, 73), WHITE_PX);
}

#[test]
fn a_portrait_page_gives_its_top_square_as_wide_as_asked() {
    let content = "1 0 0 rg 0 150 50 50 re f 0 0 1 rg 0 0 100 100 re f";
    let doc = PdfDocument::open(build(&[page(100, 200, content)])).unwrap();
    let r = doc.render_top_left_square(0, 200).unwrap();
    assert_eq!((r.width, r.height), (200, 200), "twice the points");
    assert_eq!(pixel(&r, 2, 2), RED, "top left corner");
    assert_eq!(pixel(&r, 150, 2), WHITE_PX);
    assert_eq!(pixel(&r, 2, 197), WHITE_PX, "the blue bottom half is not in it");
}

#[test]
fn square_renders_stay_within_the_edge_limit() {
    let size = |width, height| PageSize { width, height };
    assert_eq!(square_scale(size(300.0, 150.0), 75), (0.5, 75));
    assert_eq!(square_scale(size(150.0, 300.0), 300), (2.0, 300));
    assert_eq!(
        square_scale(size(300.0, 150.0), 0),
        (1.0 / 150.0, 1),
        "at least one pixel"
    );
    assert_eq!(
        square_scale(size(100.0, 100.0), 100_000),
        (MAX_EDGE.to_f32() / 100.0, 4096)
    );
    for strip in [size(100.0, 10_000.0), size(10_000.0, 100.0)] {
        let (scale, edge) = square_scale(strip, 64);
        assert!((scale * 10_000.0 - MAX_EDGE.to_f32()).abs() < 0.01, "{scale}");
        assert_eq!(edge, 41, "the long edge stays within the limit");
    }
    assert_eq!(square_scale(size(1.0, 14_400.0), 64).1, 1, "at least one pixel");
    assert_eq!(
        square_scale(size(0.0, 0.0), 10),
        (10.0, 10),
        "one point per edge at least"
    );
}

#[test]
fn a_huge_page_square_renders_within_the_limits() {
    let doc = PdfDocument::open(build(&[page(14_400, 7_200, RED_SQUARE)])).unwrap();
    let r = doc.render_top_left_square(0, 100_000).unwrap();
    assert_eq!((r.width, r.height), (2048, 2048));
}

#[test]
fn a_missing_page_has_no_square() {
    let doc = PdfDocument::open(build(&[page(100, 100, "")])).unwrap();
    assert_eq!(
        doc.render_top_left_square(1, 10).unwrap_err(),
        PdfError::NoSuchPage
    );
}

#[test]
fn errors_read_as_sentences() {
    for (e, text) in [
        (PdfError::Invalid, "not a readable PDF"),
        (PdfError::Encrypted, "the PDF is protected with a password"),
        (PdfError::Empty, "the PDF has no pages"),
        (PdfError::NoSuchPage, "no such page"),
        (PdfError::TooLarge, "the PDF is too large to show"),
    ] {
        assert_eq!(e.to_string(), text);
    }
}

#[test]
fn encrypted_documents_open_with_their_password() {
    for bytes in [LOCKED_AES256, LOCKED_RC4] {
        for wrong in ["", "Sesame", "sesame "] {
            assert_eq!(
                PdfDocument::open_with_password(bytes.to_vec(), wrong).unwrap_err(),
                PdfError::Encrypted,
                "{wrong:?}"
            );
        }
        assert_eq!(
            PdfDocument::open(bytes.to_vec()).unwrap_err(),
            PdfError::Encrypted
        );
        let doc = PdfDocument::open_with_password(bytes.to_vec(), LOCKED_PASSWORD).unwrap();
        assert_eq!(doc.page_count(), 2);
        assert_eq!(
            pixel(&doc.render(0, 100).unwrap(), 10, 190),
            RED,
            "decrypted content"
        );
    }
    let doc = PdfDocument::open_with_password(LOCKED_AES256.to_vec(), LOCKED_OWNER_PASSWORD).unwrap();
    assert_eq!(doc.page_count(), 2);
}

const BOUNDED_CHILD: &str = "LAUTTA_PDF_BOUNDED_CHILD";
const BOUNDED_TEST: &str = "tests::a_tiling_pattern_with_huge_steps_is_drawn_in_bounded_memory";

fn huge_step_tiling_pattern() -> Vec<u8> {
    let mut doc = sample::Doc::new(vec![page(4000, 400, "/Pattern cs /P1 scn 50 50 3900 300 re f")]);
    let cell = "1 0 0 rg 50 50 3850 250 re f";
    let pattern = doc.object(&format!(
        "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 3950 350] /XStep 90000 /YStep 90000 /Resources << >> /Length {} >>\nstream\n{cell}\nendstream",
        cell.len()
    ));
    doc.page_resource(0, &format!("/Pattern << /P1 {pattern} >>"));
    doc.build()
}

#[test]
fn a_tiling_pattern_with_huge_steps_is_drawn_in_bounded_memory() {
    if std::env::var_os(BOUNDED_CHILD).is_some() {
        let doc = PdfDocument::open(huge_step_tiling_pattern()).unwrap();
        let r = doc.render(0, 1000).unwrap();
        assert_eq!((r.width, r.height), (1000, 100));
        assert_eq!(pixel(&r, 500, 50), RED, "the pattern cell is drawn");
        assert_eq!(pixel(&r, 5, 50), WHITE_PX, "the fill ends at 50 pt");
        return;
    }
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg("ulimit -v 1048576 && exec \"$0\" --exact \"$1\" --test-threads 1")
        .arg(std::env::current_exe().unwrap())
        .arg(BOUNDED_TEST)
        .env(BOUNDED_CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{:?}\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
