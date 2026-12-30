// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{Point, Quad};
use crate::num::At as _;
use crate::num::Num as _;
use image::imageops::{self, FilterType};
use image::RgbImage;
use std::f32::consts::PI;

const SCALES: [u32; 2] = [320, 640];
const BLUR_SIGMA: f32 = 1.0;
const MIN_EDGE: f32 = 24.0;
const ANGLES: usize = 180;
const SPREAD: i32 = 5;
const MAX_LINES: usize = 48;
const MATCH: f32 = 10.0 * PI / 180.0;
const MAX_LEAN: f32 = 35.0 * PI / 180.0;
const MIN_CORNER: f32 = 40.0 * PI / 180.0;
const MIN_COVER: f32 = 0.03;
const MIN_SIDE: f32 = 0.6;
const MIN_MEAN: f32 = 0.75;
const END: f32 = 0.2;
const MIN_END: f32 = 0.35;
const PROBES: usize = 24;
const REACH: f32 = 1.5;
const OUTER: f32 = 0.5;
const MIN_RISE: f32 = 12.0;

type V = (f32, f32);

fn dot(a: V, b: V) -> f32 {
    a.0 * b.0 + a.1 * b.1
}

fn add(a: V, b: V, k: f32) -> V {
    (a.0 + b.0 * k, a.1 + b.1 * k)
}

fn angle_gap(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(PI);
    d.min(PI - d)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Line {
    n: V,
    rho: f32,
}

impl Line {
    fn from_angle(angle: f32, rho: f32) -> Self {
        Self {
            n: (angle.cos(), angle.sin()),
            rho,
        }
    }

    fn angle(&self) -> f32 {
        self.n.1.atan2(self.n.0).rem_euclid(PI)
    }

    fn along(&self) -> V {
        (-self.n.1, self.n.0)
    }

    fn meet(&self, other: &Self) -> Option<V> {
        let det = self.n.0 * other.n.1 - self.n.1 * other.n.0;
        if det.abs() < 1e-6 {
            return None;
        }
        Some((
            (self.rho * other.n.1 - other.rho * self.n.1) / det,
            (self.n.0 * other.rho - other.n.0 * self.rho) / det,
        ))
    }

    fn off(&self, p: V) -> f32 {
        dot(self.n, p) - self.rho
    }

    fn fit(points: &[V], towards: V) -> Option<Self> {
        if points.len() < 2 {
            return None;
        }
        let k = points.len().to_f32();
        let m = points.iter().fold((0.0, 0.0), |s, p| add(s, *p, 1.0 / k));
        let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
        for p in points {
            let (dx, dy) = (p.0 - m.0, p.1 - m.1);
            xx += dx * dx;
            yy += dy * dy;
            xy += dx * dy;
        }
        let along = 0.5 * (2.0 * xy).atan2(xx - yy);
        let mut n = (-along.sin(), along.cos());
        if dot(n, towards) < 0.0 {
            n = (-n.0, -n.1);
        }
        Some(Self { n, rho: dot(n, m) })
    }

    #[allow(clippy::many_single_char_names)]
    fn span(&self, w: f32, h: f32) -> Option<(V, f32)> {
        let foot = (self.n.0 * self.rho, self.n.1 * self.rho);
        let d = self.along();
        let (mut lo, mut hi) = (f32::NEG_INFINITY, f32::INFINITY);
        for (c, dc, most) in [(foot.0, d.0, w), (foot.1, d.1, h)] {
            if dc.abs() < 1e-6 {
                if !(0.0..=most).contains(&c) {
                    return None;
                }
            } else {
                let (a, b) = (-c / dc, (most - c) / dc);
                lo = lo.max(a.min(b));
                hi = hi.min(a.max(b));
            }
        }
        (hi - lo >= 1.0).then(|| (add(foot, d, lo), hi - lo))
    }
}

struct Edges {
    w: usize,
    h: usize,
    angle: Vec<f32>,
}

impl Edges {
    fn new(img: &RgbImage) -> Self {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut planes = [
            vec![0.0f32; w.saturating_mul(h)],
            vec![0.0f32; w.saturating_mul(h)],
            vec![0.0f32; w.saturating_mul(h)],
        ];
        for (i, p) in img.pixels().enumerate() {
            for (c, plane) in planes.iter_mut().enumerate() {
                plane.put(i, f32::from(p[c]));
            }
        }
        let mut mag = vec![0.0f32; w.saturating_mul(h)];
        let mut dir = vec![0.0f32; w.saturating_mul(h)];
        for y in 1..h.saturating_sub(1) {
            for x in 1..w.saturating_sub(1) {
                let (i, up, down) = (
                    y.saturating_mul(w).saturating_add(x),
                    y.saturating_sub(1).saturating_mul(w).saturating_add(x),
                    y.saturating_add(1).saturating_mul(w).saturating_add(x),
                );
                let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
                for v in &planes {
                    let gx = v.at(up.saturating_add(1))
                        + 2.0 * v.at(i.saturating_add(1))
                        + v.at(down.saturating_add(1))
                        - v.at(up.saturating_sub(1))
                        - 2.0 * v.at(i.saturating_sub(1))
                        - v.at(down.saturating_sub(1));
                    let gy = v.at(down.saturating_sub(1)) + 2.0 * v.at(down) + v.at(down.saturating_add(1))
                        - v.at(up.saturating_sub(1))
                        - 2.0 * v.at(up)
                        - v.at(up.saturating_add(1));
                    xx += gx * gx;
                    yy += gy * gy;
                    xy += gx * gy;
                }
                let half = 0.5 * (xx - yy);
                mag.put(i, (0.5 * (xx + yy) + (half * half + xy * xy).sqrt()).sqrt());
                dir.put(i, (0.5 * (2.0 * xy).atan2(xx - yy)).rem_euclid(PI));
            }
        }
        let mut angle = vec![f32::NAN; w.saturating_mul(h)];
        for y in 1..h.saturating_sub(1) {
            for x in 1..w.saturating_sub(1) {
                let i = y.saturating_mul(w).saturating_add(x);
                if mag.at(i) < MIN_EDGE {
                    continue;
                }
                let step = match (dir.at(i) / (PI / 4.0)).round().to_usize() % 4 {
                    0 => 1,
                    1 => w.saturating_add(1),
                    2 => w,
                    _ => w.saturating_sub(1),
                };
                if mag.at(i) > mag.at(i.saturating_add(step)) && mag.at(i) >= mag.at(i.saturating_sub(step)) {
                    angle.put(i, dir.at(i));
                }
            }
        }
        Self { w, h, angle }
    }

    fn on(&self, p: V, angle: f32) -> bool {
        let (x, y) = (p.0.floor(), p.1.floor());
        if x < 0.0 || y < 0.0 || x >= self.w.to_f32() || y >= self.h.to_f32() {
            return false;
        }
        angle_gap(
            self.angle
                .at(y.to_usize().saturating_mul(self.w).saturating_add(x.to_usize())),
            angle,
        ) <= MATCH
    }

    fn lines(&self) -> Vec<Line> {
        let reach = self.w.to_f32().hypot(self.h.to_f32()).ceil().to_i32();
        let rows = reach.saturating_mul(2).saturating_add(1).to_usize();
        let unit: Vec<V> = (0..ANGLES)
            .map(|t| {
                let a = t.to_f32() * PI / ANGLES.to_f32();
                (a.cos(), a.sin())
            })
            .collect();
        let mut votes = vec![0u32; ANGLES.saturating_mul(rows)];
        for (i, a) in self.angle.iter().enumerate() {
            if a.is_nan() {
                continue;
            }
            let (column, line) = cell(i, self.w);
            let p = (column.to_f32() + 0.5, line.to_f32() + 0.5);
            let own = (a * ANGLES.to_f32() / PI).round().to_i32();
            for t in own.saturating_sub(SPREAD)..=own.saturating_add(SPREAD) {
                let t = t.rem_euclid(ANGLES.to_i32()) as usize;
                let r = dot(p, unit.at(t)).round().to_i32().saturating_add(reach);
                if let Some(count) = votes.get_mut(t.saturating_mul(rows).saturating_add(r.to_usize())) {
                    *count = count.saturating_add(1);
                }
            }
        }
        let at = |t: i32, r: i32| -> (u32, usize) {
            let (t, r) = if (0..ANGLES.to_i32()).contains(&t) {
                (t, r)
            } else {
                (
                    t.rem_euclid(ANGLES.to_i32()),
                    reach.saturating_mul(2).saturating_sub(r),
                )
            };
            if !(0..rows.to_i32()).contains(&r) {
                return (0, 0);
            }
            let i = t.to_usize().saturating_mul(rows).saturating_add(r.to_usize());
            (votes.at(i), i)
        };
        let least = (0.04 * self.w.max(self.h).to_f32()).max(8.0).to_u32();
        let mut peaks: Vec<(u32, usize)> = Vec::new();
        for t in 0..ANGLES.to_i32() {
            for r in 0..rows.to_i32() {
                let own = at(t, r);
                if own.0 < least {
                    continue;
                }
                let top = (-2..=2)
                    .flat_map(|dt| (-2..=2).map(move |dr| (dt, dr)))
                    .all(|(dt, dr)| {
                        (dt, dr) == (0, 0) || at(t.saturating_add(dt), r.saturating_add(dr)) < own
                    });
                if top {
                    peaks.push(own);
                }
            }
        }
        peaks.sort_unstable_by(|a, b| b.cmp(a));
        let mut kept: Vec<Line> = Vec::new();
        for (_, i) in peaks {
            let (r, t) = cell(i, rows);
            let coarse = Line::from_angle(t.to_f32() * PI / ANGLES.to_f32(), r.to_f32() - reach.to_f32());
            let Some(line) = self.settle(coarse) else {
                continue;
            };
            let twin = kept.iter().any(|k| {
                angle_gap(k.angle(), line.angle()) < 2f32.to_radians()
                    && (dot(k.n, line.n) * line.rho - k.rho).abs() < 3.0
            });
            if !twin {
                kept.push(line);
                if kept.len() == MAX_LINES {
                    break;
                }
            }
        }
        kept
    }

    fn settle(&self, mut line: Line) -> Option<Line> {
        for width in [2.0, 1.0] {
            let (start, len) = line.span(self.w.to_f32(), self.h.to_f32())?;
            let (d, angle) = (line.along(), line.angle());
            let mut points = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for k in 0..len.to_usize() {
                let p = add(start, d, k.to_f32() + 0.5);
                for o in [-width, -width / 2.0, 0.0, width / 2.0, width] {
                    let q = add(p, line.n, o);
                    let pixel = (q.0.floor(), q.1.floor());
                    if self.on(q, angle) && seen.insert((pixel.0.to_i32(), pixel.1.to_i32())) {
                        points.push((pixel.0 + 0.5, pixel.1 + 0.5));
                    }
                }
            }
            if points.len() < 8 {
                return None;
            }
            line = Line::fit(&points, line.n)?;
        }
        Some(line)
    }
}

struct Track {
    line: Line,
    start: V,
    hits: Vec<u32>,
}

impl Track {
    fn new(edges: &Edges, line: Line) -> Option<Self> {
        let (start, len) = line.span(edges.w.to_f32(), edges.h.to_f32())?;
        let (d, angle) = (line.along(), line.angle());
        let mut hits = vec![0u32];
        for k in 0..len.to_usize() {
            let p = add(start, d, k.to_f32() + 0.5);
            let found = [0.0, -1.0, 1.0]
                .iter()
                .any(|o| edges.on(add(p, line.n, *o), angle));
            hits.push(hits.at(k).saturating_add(u32::from(found)));
        }
        Some(Self { line, start, hits })
    }

    #[allow(clippy::many_single_char_names)]
    fn between(&self, a: V, b: V) -> (f32, u32) {
        let d = self.line.along();
        let last = self.hits.len().saturating_sub(1);
        let step = |p: V| {
            dot((p.0 - self.start.0, p.1 - self.start.1), d)
                .round()
                .max(0.0)
                .to_usize()
                .min(last)
        };
        let (i, j) = (step(a), step(b));
        let length = (a.0 - b.0).hypot(a.1 - b.1).max(1.0);
        (
            length,
            self.hits.at(i.max(j)).saturating_sub(self.hits.at(i.min(j))),
        )
    }
}

fn clockwise(mut corners: [V; 4]) -> Option<[V; 4]> {
    let turn = |c: &[V; 4], i: usize| {
        let (a, b, p) = (c.at(i), c.at(around(i, 1)), c.at(around(i, 2)));
        (b.0 - a.0) * (p.1 - b.1) - (b.1 - a.1) * (p.0 - b.0)
    };
    if (0..4).all(|i| turn(&corners, i) < 0.0) {
        corners.reverse();
    }
    if !(0..4).all(|i| turn(&corners, i) > 0.0) {
        return None;
    }
    let key = |p: V| (p.0 + p.1, p.1);
    let first = (0..4)
        .min_by(|&i, &j| {
            key(corners.at(i))
                .partial_cmp(&key(corners.at(j)))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(0);
    Some([0, 1, 2, 3].map(|i| corners.at(first.saturating_add(i).checked_rem(4).unwrap_or(0))))
}

fn area(c: &[V; 4]) -> f32 {
    let twice: f32 = (0..4)
        .map(|i| {
            let (a, b) = (c.at(i), c.at(around(i, 1)));
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    twice.abs() / 2.0
}

fn cell(i: usize, width: usize) -> (usize, usize) {
    (
        i.checked_rem(width).unwrap_or(0),
        i.checked_div(width).unwrap_or(0),
    )
}

const fn around(corner: usize, step: usize) -> usize {
    corner.saturating_add(step) & 3
}

#[allow(clippy::many_single_char_names)]
fn square_enough(c: &[V; 4]) -> bool {
    (0..4).all(|i| {
        let (a, p, b) = (c.at(around(i, 3)), c.at(i), c.at(around(i, 1)));
        let (u, v) = ((a.0 - p.0, a.1 - p.1), (b.0 - p.0, b.1 - p.1));
        let cos = dot(u, v) / (u.0.hypot(u.1) * v.0.hypot(v.1)).max(1e-6);
        cos.abs() <= MIN_CORNER.cos()
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Miss {
    Open,
    Small,
    Slanted,
    Crossed,
    BareEnd,
    BareSide,
    Sparse,
}

fn side<'a>(sides: &[&'a Track; 4], at: usize) -> &'a Track {
    let [first, second, third, last] = *sides;
    match at & 3 {
        0 => first,
        1 => second,
        2 => third,
        _ => last,
    }
}

fn judge(sides: [&Track; 4], w: f32, h: f32) -> Result<([V; 4], f32), Miss> {
    let inside = |p: &V| (-1.0..=w + 1.0).contains(&p.0) && (-1.0..=h + 1.0).contains(&p.1);
    let mut corners = [(0.0, 0.0); 4];
    for k in 0..4 {
        corners.put(
            k,
            side(&sides, k)
                .line
                .meet(&side(&sides, around(k, 1)).line)
                .filter(inside)
                .ok_or(Miss::Open)?,
        );
    }
    let size = area(&corners);
    if size < MIN_COVER * w * h {
        return Err(Miss::Small);
    }
    if !square_enough(&corners) {
        return Err(Miss::Slanted);
    }
    clockwise(corners).ok_or(Miss::Crossed)?;
    let (mut total, mut hits) = (0.0, 0u32);
    for k in 0..4 {
        let (a, b) = (corners.at(around(k, 3)), corners.at(k));
        let at = |f: f32| add(a, (b.0 - a.0, b.1 - a.1), f);
        for (p, q) in [(a, at(END)), (at(1.0 - END), b)] {
            let (len, found) = side(&sides, k).between(p, q);
            if found.to_f32() < MIN_END * len {
                return Err(Miss::BareEnd);
            }
        }
        let (len, found) = side(&sides, k).between(a, b);
        if found.to_f32() < MIN_SIDE * len {
            return Err(Miss::BareSide);
        }
        total += len;
        hits = hits.saturating_add(found);
    }
    if hits.to_f32() < MIN_MEAN * total {
        return Err(Miss::Sparse);
    }
    Ok((corners, size))
}

fn opposite(a: &Line, b: &Line, w: f32, h: f32) -> bool {
    let inside = |p: V| (0.0..=w).contains(&p.0) && (0.0..=h).contains(&p.1);
    angle_gap(a.angle(), b.angle()) <= MAX_LEAN && !a.meet(b).is_some_and(inside)
}

struct Outline<'a> {
    sides: [&'a Track; 4],
    corners: [V; 4],
    size: f32,
}

impl<'a> Outline<'a> {
    fn bare_beyond(&self, k: usize, corners: &[V; 4]) -> bool {
        [(around(k, 3), around(k, 3)), (around(k, 1), k)]
            .into_iter()
            .all(|(at, corner)| {
                let (len, found) = side(&self.sides, at).between(self.corners.at(corner), corners.at(corner));
                found.to_f32() < MIN_END * len
            })
    }

    fn closer(&self, tracks: &'a [Track], w: f32, h: f32) -> Option<Self> {
        (0..4)
            .flat_map(|k| tracks.iter().map(move |track| (k, track)))
            .filter(|(k, track)| opposite(&track.line, &side(&self.sides, around(*k, 2)).line, w, h))
            .filter_map(|(k, track)| {
                let mut sides = self.sides;
                *sides.get_mut(k)? = track;
                let (corners, size) = judge(sides, w, h).ok()?;
                (size < self.size && self.bare_beyond(k, &corners)).then_some(Outline {
                    sides,
                    corners,
                    size,
                })
            })
            .max_by(|a, b| a.size.total_cmp(&b.size))
    }
}

fn best_quad(edges: &Edges) -> Option<[V; 4]> {
    let tracks: Vec<Track> = edges
        .lines()
        .into_iter()
        .filter_map(|l| Track::new(edges, l))
        .collect();
    let (w, h) = (edges.w.to_f32(), edges.h.to_f32());
    let mut pairs = Vec::new();
    for (i, first) in tracks.iter().enumerate() {
        for (j, second) in tracks.iter().enumerate().skip(i.saturating_add(1)) {
            if opposite(&first.line, &second.line, w, h) {
                pairs.push(([i, j], [first, second]));
            }
        }
    }
    let mut best: Option<Outline> = None;
    for (x, (used, [a, b])) in pairs.iter().enumerate() {
        for (others, [c, d]) in pairs.iter().skip(x.saturating_add(1)) {
            if used.iter().any(|k| others.contains(k)) {
                continue;
            }
            let sides = [*a, *c, *b, *d];
            if let Ok((corners, size)) = judge(sides, w, h) {
                if best.as_ref().is_none_or(|top| size > top.size) {
                    best = Some(Outline { sides, corners, size });
                }
            }
        }
    }
    let mut found = best?;
    while let Some(closer) = found.closer(&tracks, w, h) {
        found = closer;
    }
    Some(found.corners)
}

#[allow(clippy::many_single_char_names)]
fn sample(img: &RgbImage, p: V) -> [f32; 3] {
    let (w, h) = (img.width().to_f32(), img.height().to_f32());
    let x = (p.0 - 0.5).clamp(0.0, w - 1.0);
    let y = (p.1 - 0.5).clamp(0.0, h - 1.0);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x1, y1) = ((x0 + 1.0).min(w - 1.0), (y0 + 1.0).min(h - 1.0));
    let get = |x: f32, y: f32| img.get_pixel(x.to_u32(), y.to_u32()).0.map(f32::from);
    let (a, b, c, d) = (get(x0, y0), get(x1, y0), get(x0, y1), get(x1, y1));
    [0, 1, 2].map(|k| {
        (a.at(k) * (1.0 - fx) + b.at(k) * fx) * (1.0 - fy) + (c.at(k) * (1.0 - fx) + d.at(k) * fx) * fy
    })
}

#[allow(clippy::many_single_char_names)]
fn refine(photo: &RgbImage, a: V, b: V, centre: V, reach: f32) -> Option<Line> {
    let len = (b.0 - a.0).hypot(b.1 - a.1);
    let d = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    let mut n = (-d.1, d.0);
    if dot(n, (a.0 - centre.0, a.1 - centre.1)) < 0.0 {
        n = (-n.0, -n.1);
    }
    let steps = reach.ceil().to_i32();
    let mut points = Vec::with_capacity(PROBES);
    for j in 0..PROBES {
        let p = add(
            a,
            (b.0 - a.0, b.1 - a.1),
            0.15 + 0.7 * j.to_f32() / (PROBES - 1).to_f32(),
        );
        let colour = |o: f32| {
            [-2.0, 0.0, 2.0].iter().fold([0.0f32; 3], |sum, s| {
                let c = sample(photo, add(add(p, d, *s), n, o));
                [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]]
            })
        };
        let rise = |o: i32| {
            let (u, v) = (colour(o.to_f32() - 1.0), colour(o.to_f32() + 1.0));
            (0..3).map(|k| (v.at(k) - u.at(k)).powi(2)).sum::<f32>().sqrt()
        };
        let profile: Vec<f32> = (steps.saturating_neg().saturating_sub(1)..=steps.saturating_add(1))
            .map(rise)
            .collect();
        let inner = 1..profile.len().saturating_sub(1);
        let most = inner.clone().map(|i| profile.at(i)).fold(0.0, f32::max);
        if most < MIN_RISE {
            continue;
        }
        let Some(top) = inner
            .filter(|&i| {
                profile.at(i) >= OUTER * most
                    && profile.at(i) >= profile.at(i.saturating_sub(1))
                    && profile.at(i) >= profile.at(i.saturating_add(1))
            })
            .max()
        else {
            continue;
        };
        let (l, c, r) = (
            profile.at(top.saturating_sub(1)),
            profile.at(top),
            profile.at(top.saturating_add(1)),
        );
        let bend = l - 2.0 * c + r;
        let shift = if bend < 0.0 { 0.5 * (l - r) / bend } else { 0.0 };
        points.push(add(p, n, top.to_f32() - steps.saturating_add(1).to_f32() + shift));
    }
    let line = Line::fit(&points, n)?;
    let mut off: Vec<f32> = points.iter().map(|p| line.off(*p).abs()).collect();
    off.sort_unstable_by(f32::total_cmp);
    let limit = (3.0 * 1.4826 * off.at(off.len() / 2)).max(1.0);
    let kept: Vec<V> = points
        .into_iter()
        .filter(|p| line.off(*p).abs() <= limit)
        .collect();
    if kept.len() < PROBES / 2 {
        return None;
    }
    Line::fit(&kept, n)
}

fn coarse(photo: &RgbImage, side: u32) -> Option<([V; 4], f32)> {
    let long = photo.width().max(photo.height());
    let k = side.to_f32() / long.to_f32();
    let (w, h) = (
        (photo.width().to_f32() * k).round().to_u32().max(8),
        (photo.height().to_f32() * k).round().to_u32().max(8),
    );
    let small = imageops::blur(&imageops::resize(photo, w, h, FilterType::Triangle), BLUR_SIGMA);
    let corners = best_quad(&Edges::new(&small))?;
    let (sx, sy) = (
        photo.width().to_f32() / w.to_f32(),
        photo.height().to_f32() / h.to_f32(),
    );
    Some((corners.map(|p| (p.0 * sx, p.1 * sy)), sx.max(sy)))
}

fn settled(sides: &[Line], was: &[V; 4], reach: f32) -> Option<[V; 4]> {
    let mut c = [(0.0, 0.0); 4];
    for k in 0..4 {
        c.put(k, sides.get(k)?.meet(sides.get(around(k, 1))?)?);
        if (c.at(k).0 - was.at(k).0).hypot(c.at(k).1 - was.at(k).1) > 2.0 * reach {
            return None;
        }
    }
    Some(c)
}

#[must_use]
pub fn find_page(photo: &RgbImage) -> Option<Quad> {
    let long = photo.width().max(photo.height());
    let mut sides = SCALES.map(|s| s.min(long)).to_vec();
    sides.dedup();
    let (corners, scale) = sides
        .into_iter()
        .filter_map(|side| coarse(photo, side))
        .max_by(|a, b| area(&a.0).total_cmp(&area(&b.0)))?;
    let centre = corners.iter().fold((0.0, 0.0), |s, p| add(s, *p, 0.25));
    let reach = REACH * scale + 2.0;
    let moved = (0..4)
        .map(|k| refine(photo, corners.at(around(k, 3)), corners.at(k), centre, reach))
        .collect::<Option<Vec<Line>>>()
        .and_then(|lines| settled(&lines, &corners, reach));
    let (w, h) = (photo.width().to_f32(), photo.height().to_f32());
    let found = clockwise(moved.unwrap_or(corners))?;
    let quad = Quad(found.map(|p| Point::new((p.0 / w).clamp(0.0, 1.0), (p.1 / h).clamp(0.0, 1.0))));
    quad.is_page().then_some(quad)
}

#[cfg(test)]
mod tests;
