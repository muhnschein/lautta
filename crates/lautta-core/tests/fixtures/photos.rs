// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]
use lautta_pdf::num::Num as _;

pub fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30])));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

pub fn photo_with_preview(w: u32, h: u32, preview: &[u8]) -> Vec<u8> {
    let mut tiff = vec![b'I', b'I', 0x2a, 0, 8, 0, 0, 0, 0, 0, 14, 0, 0, 0, 3, 0];
    let entry = |tag: u16, typ: u16, value: u32| {
        let mut e = tag.to_le_bytes().to_vec();
        e.extend_from_slice(&typ.to_le_bytes());
        e.extend_from_slice(&1u32.to_le_bytes());
        e.extend_from_slice(&value.to_le_bytes());
        e
    };
    tiff.extend(entry(0x0103, 3, 6));
    tiff.extend(entry(0x0201, 4, 56));
    tiff.extend(entry(0x0202, 4, preview.len().to_u32()));
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    tiff.extend_from_slice(preview);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&(tiff.len() + 8).to_u16().to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend(tiff);
    let photo = jpeg(w, h);
    let mut out = photo[..2].to_vec();
    out.extend(app1);
    out.extend_from_slice(&photo[2..]);
    out
}

pub fn width_of(bytes: &[u8]) -> u32 {
    image::load_from_memory(bytes).unwrap().width()
}
