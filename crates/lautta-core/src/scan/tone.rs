// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::num::At as _;
use crate::num::Num as _;
use image::{GrayImage, Luma, RgbImage};

const CLIP: f64 = 0.01;
const INK: u64 = 15;
const WINDOW_DIVISOR: u32 = 8;

fn luma(p: image::Rgb<u8>) -> u8 {
    let [r, g, b] = p.0.map(u32::from);
    (r.saturating_mul(299)
        .saturating_add(g.saturating_mul(587))
        .saturating_add(b.saturating_mul(114))
        .saturating_add(500)
        .checked_div(1000)
        .unwrap_or(0))
    .to_u8()
}

fn levels(hist: &[u64; 256], total: u64) -> (u8, u8) {
    let cut = (total.to_f64() * CLIP).to_u64();
    let edge = |levels: Box<dyn Iterator<Item = usize>>| {
        let mut seen = 0_u64;
        let mut levels = levels;
        levels
            .find(|&i| {
                seen = seen.saturating_add(hist.at(i));
                seen > cut
            })
            .unwrap_or(0)
            .to_u8()
    };
    (edge(Box::new(0..256)), edge(Box::new((0..256).rev())))
}

#[must_use]
pub fn grayscale(src: &RgbImage) -> GrayImage {
    let mut out = GrayImage::from_fn(src.width(), src.height(), |x, y| {
        Luma([luma(*src.get_pixel(x, y))])
    });
    let mut hist = [0u64; 256];
    for p in out.pixels() {
        if let Some(count) = hist.get_mut(usize::from(p[0])) {
            *count = count.saturating_add(1);
        }
    }
    let (low, high) = levels(
        &hist,
        u64::from(src.width()).saturating_mul(u64::from(src.height())),
    );
    if high > low {
        let span = u32::from(high.saturating_sub(low));
        for p in out.pixels_mut() {
            let v = u32::from(p[0].clamp(low, high).saturating_sub(low));
            p[0] = v
                .saturating_mul(255)
                .saturating_add(span / 2)
                .checked_div(span)
                .unwrap_or(0)
                .to_u8();
        }
    }
    out
}

fn integral(gray: &GrayImage) -> Vec<u64> {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let line = w.saturating_add(1);
    let mut sums = vec![0u64; line.saturating_mul(h.saturating_add(1))];
    for y in 0..h {
        let mut row = 0u64;
        for x in 0..w {
            row = row.saturating_add(u64::from(gray.as_raw().at(y.saturating_mul(w).saturating_add(x))));
            let above = y.saturating_mul(line).saturating_add(x).saturating_add(1);
            let sum = sums.at(above).saturating_add(row);
            sums.put(above.saturating_add(line), sum);
        }
    }
    sums
}

#[must_use]
pub fn black_white(gray: &GrayImage) -> GrayImage {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let sums = integral(gray);
    let half = (gray.width().max(gray.height()) / WINDOW_DIVISOR / 2).max(1) as usize;
    GrayImage::from_fn(gray.width(), gray.height(), |x, y| {
        let (x, y) = (x as usize, y as usize);
        let (x0, y0) = (x.saturating_sub(half), y.saturating_sub(half));
        let (x1, y1) = (
            x.saturating_add(half).saturating_add(1).min(w),
            y.saturating_add(half).saturating_add(1).min(h),
        );
        let at = |px: usize, py: usize| sums.at(py.saturating_mul(w.saturating_add(1)).saturating_add(px));
        let sum = at(x1, y1)
            .saturating_add(at(x0, y0))
            .saturating_sub(at(x1, y0))
            .saturating_sub(at(x0, y1));
        let count = x1.saturating_sub(x0).saturating_mul(y1.saturating_sub(y0)) as u64;
        let value = u64::from(gray.as_raw().at(y.saturating_mul(w).saturating_add(x)));
        Luma([
            if value.saturating_mul(count).saturating_mul(100) < sum.saturating_mul(100 - INK) {
                0
            } else {
                255
            },
        ])
    })
}

#[must_use]
pub fn pack_bits(bw: &GrayImage) -> Vec<u8> {
    let (w, h) = (bw.width() as usize, bw.height() as usize);
    let stride = w.div_ceil(8);
    let mut out = vec![0u8; stride.saturating_mul(h)];
    for (i, v) in bw.as_raw().iter().enumerate() {
        if *v >= 128 {
            let (x, y) = (i.checked_rem(w).unwrap_or(0), i.checked_div(w).unwrap_or(0));
            if let Some(byte) = out.get_mut(y.saturating_mul(stride).saturating_add(x / 8)) {
                *byte |= 0x80 >> (x % 8);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn luma_weighs_green_most() {
        assert_eq!(luma(Rgb([255, 255, 255])), 255);
        assert_eq!(luma(Rgb([0, 0, 0])), 0);
        assert_eq!(luma(Rgb([255, 0, 0])), 76);
        assert_eq!(luma(Rgb([0, 255, 0])), 150);
        assert_eq!(luma(Rgb([0, 0, 255])), 29);
    }

    #[test]
    fn gray_page_is_stretched_to_full_contrast() {
        let src = RgbImage::from_fn(10, 10, |x, _| {
            let v = 100 + x.to_u8() * 10;
            Rgb([v, v, v])
        });
        let out = grayscale(&src);
        assert_eq!(out.get_pixel(0, 0)[0], 0);
        assert_eq!(out.get_pixel(9, 0)[0], 255);
        assert_eq!(out.get_pixel(3, 0)[0], 85);
        assert_eq!(out.get_pixel(5, 5)[0], 142);
    }

    #[test]
    fn a_few_stray_pixels_do_not_set_the_range() {
        let src = RgbImage::from_fn(100, 10, |x, y| {
            let v = match (x, y) {
                (0..=4, 0) => 0,
                (5..=9, 0) => 255,
                (_, _) if x < 50 => 100,
                _ => 200,
            };
            Rgb([v, v, v])
        });
        let out = grayscale(&src);
        assert_eq!(out.get_pixel(20, 5)[0], 0);
        assert_eq!(out.get_pixel(80, 5)[0], 255);
        assert_eq!(out.get_pixel(0, 0)[0], 0);
        assert_eq!(out.get_pixel(5, 0)[0], 255);
    }

    #[test]
    fn levels_cut_one_percent_each_end() {
        let mut hist = [0u64; 256];
        hist[10] = 10;
        hist[50] = 1;
        hist[120] = 978;
        hist[200] = 1;
        hist[250] = 10;
        assert_eq!(levels(&hist, 1000), (50, 200));
        hist[10] = 9;
        hist[250] = 11;
        assert_eq!(levels(&hist, 1000), (120, 250));
    }

    #[test]
    fn flat_page_stays_as_it_is() {
        let src = RgbImage::from_pixel(4, 4, Rgb([90, 90, 90]));
        assert!(grayscale(&src).pixels().all(|p| p[0] == 90));
        assert_eq!(grayscale(&RgbImage::new(0, 0)).len(), 0);
    }

    #[test]
    fn integral_sums_rectangles() {
        let gray = GrayImage::from_fn(3, 2, |x, y| Luma([(1 + x + 3 * y).to_u8()]));
        let sums = integral(&gray);
        assert_eq!(sums.len(), 12);
        assert_eq!(&sums[..4], &[0, 0, 0, 0]);
        assert_eq!(&sums[4..8], &[0, 1, 3, 6]);
        assert_eq!(&sums[8..], &[0, 5, 12, 21]);
    }

    #[test]
    fn ink_stays_ink_in_light_and_shadow() {
        let gray = GrayImage::from_fn(160, 80, |x, y| {
            let ink = y % 16 < 2 && x % 80 > 10 && x % 80 < 70;
            Luma([match (x < 80, ink) {
                (true, false) => 220,
                (true, true) => 120,
                (false, false) => 110,
                (false, true) => 40,
            }])
        });
        let out = black_white(&gray);
        for (x, y) in [(20, 16), (40, 33), (100, 16), (140, 49)] {
            assert_eq!(out.get_pixel(x, y)[0], 0, "ink at {x},{y}");
        }
        for (x, y) in [(20, 8), (40, 40), (100, 8), (140, 60), (2, 2), (158, 78)] {
            assert_eq!(out.get_pixel(x, y)[0], 255, "paper at {x},{y}");
        }
    }

    #[test]
    fn ink_must_be_fifteen_percent_darker() {
        let page = |ink: u8| {
            let mut gray = GrayImage::from_pixel(64, 64, Luma([200]));
            gray.put_pixel(32, 32, Luma([ink]));
            black_white(&gray).get_pixel(32, 32)[0]
        };
        assert_eq!(page(169), 0);
        assert_eq!(page(171), 255);
    }

    #[test]
    fn window_reaches_right_and_down_too() {
        let mut gray = GrayImage::from_pixel(16, 16, Luma([200]));
        gray.put_pixel(0, 0, Luma([155]));
        assert_eq!(black_white(&gray).get_pixel(0, 0)[0], 0);
    }

    #[test]
    fn window_is_an_eighth_of_the_longer_side() {
        let gray = GrayImage::from_fn(320, 80, |x, y| {
            Luma([if (140..180).contains(&x) && (20..60).contains(&y) {
                60
            } else {
                220
            }])
        });
        let out = black_white(&gray);
        assert_eq!(out.get_pixel(160, 40)[0], 255);
        assert_eq!(out.get_pixel(141, 40)[0], 0);
        assert_eq!(out.get_pixel(160, 21)[0], 0);
        assert_eq!(out.get_pixel(100, 40)[0], 255);
    }

    #[test]
    fn bits_are_packed_high_bit_first_with_padded_rows() {
        let bw = GrayImage::from_fn(10, 2, |x, y| Luma([if (x + y) % 2 == 0 { 255 } else { 0 }]));
        assert_eq!(
            pack_bits(&bw),
            vec![0b1010_1010, 0b1000_0000, 0b0101_0101, 0b0100_0000]
        );
        let exact = GrayImage::from_pixel(8, 1, Luma([255]));
        assert_eq!(pack_bits(&exact), vec![0xff]);
        assert_eq!(pack_bits(&GrayImage::from_pixel(3, 1, Luma([127]))), vec![0]);
        assert_eq!(
            pack_bits(&GrayImage::from_pixel(3, 1, Luma([128]))),
            vec![0b1110_0000]
        );
    }
}
