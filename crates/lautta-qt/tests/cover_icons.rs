// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::float_cmp)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::path::PathBuf;

fn cover_file(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qml/cover")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn attributes<'a>(svg: &'a str, name: &str) -> Vec<&'a str> {
    let key = format!(" {name}=\"");
    svg.split(key.as_str())
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap())
        .collect()
}

fn numbers(text: &str) -> Vec<f64> {
    text.split([' ', ','])
        .filter(|n| !n.is_empty())
        .map(|n| n.parse().unwrap_or_else(|_| panic!("not a number: {n}")))
        .collect()
}

fn path_points(d: &str) -> Vec<(Option<f64>, Option<f64>)> {
    let mut points = Vec::new();
    let mut rest = d.trim();
    while let Some(command) = rest.chars().next() {
        let body = rest.get(command.len_utf8()..).unwrap();
        let end = body.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(body.len());
        let values = numbers(body.get(..end).unwrap());
        match command {
            'M' | 'L' | 'C' => points.extend(values.chunks(2).map(|p| (Some(p[0]), Some(p[1])))),
            'H' => points.extend(values.iter().map(|x| (Some(*x), None))),
            'V' => points.extend(values.iter().map(|y| (None, Some(*y)))),
            'Z' => {}
            other => panic!("path command {other} is not one this test reads: {d}"),
        }
        rest = body.get(end..).unwrap().trim_start();
    }
    points
}

fn extent(svg: &str) -> (f64, f64, f64, f64) {
    let mut points = Vec::new();
    for d in attributes(svg, "d") {
        points.extend(path_points(d));
    }
    for rect in svg.split("<rect").skip(1) {
        let rect = rect.split('>').next().unwrap();
        let value = |name: &str| numbers(attributes(rect, name)[0])[0];
        let (x, y) = (value("x"), value("y"));
        points.push((Some(x), Some(y)));
        points.push((Some(x + value("width")), Some(y + value("height"))));
    }
    let xs: Vec<f64> = points.iter().filter_map(|p| p.0).collect();
    let ys: Vec<f64> = points.iter().filter_map(|p| p.1).collect();
    assert!(!xs.is_empty() && !ys.is_empty(), "nothing drawn: {svg}");
    let span = |v: &[f64]| {
        (
            v.iter().copied().fold(f64::INFINITY, f64::min),
            v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        )
    };
    let ((left, right), (top, bottom)) = (span(&xs), span(&ys));
    (left, top, right, bottom)
}

#[test]
fn the_cover_house_fills_its_icon_box_like_the_themes_cover_icons() {
    for name in ["home-filled-white.svg", "home-filled-black.svg"] {
        let svg = cover_file(name);
        assert!(
            !svg.contains("stroke"),
            "{name} is drawn with lines, thinner than the theme's filled cover icons"
        );
        let view = numbers(attributes(&svg, "viewBox")[0]);
        let (width, height) = (view[2], view[3]);
        assert_eq!(width, height, "{name} is not square");
        let (left, top, right, bottom) = extent(&svg);
        assert!(
            left >= view[0] && top >= view[1] && right <= view[0] + width && bottom <= view[1] + height,
            "{name} draws outside its box: {left},{top} to {right},{bottom}"
        );
        assert!(
            right - left >= 0.85 * width && bottom - top >= 0.85 * height,
            "{name} leaves too much of its box empty: {} by {} of {width}",
            right - left,
            bottom - top
        );
    }
}

#[test]
fn the_cover_house_is_the_same_drawing_in_white_and_in_black() {
    let white = cover_file("home-filled-white.svg");
    let black = cover_file("home-filled-black.svg");
    assert!(
        white.contains("#ffffff") && !white.contains("#000000"),
        "white house has other ink"
    );
    assert_eq!(
        black,
        white.replace("#ffffff", "#000000"),
        "black house is not the white one inked black"
    );
}
