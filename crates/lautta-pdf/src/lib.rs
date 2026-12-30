// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::num::Num as _;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{render_into, RenderCache, RenderSettings};
use std::fmt;

mod nav;
pub mod num;
pub use nav::{Link, LinkTarget, OutlineItem};

pub const MAX_PDF_BYTES: u64 = 200_000_000;
pub const MAX_EDGE: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfError {
    Invalid,
    Encrypted,
    Empty,
    NoSuchPage,
    TooLarge,
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "not a readable PDF",
            Self::Encrypted => "the PDF is protected with a password",
            Self::Empty => "the PDF has no pages",
            Self::NoSuchPage => "no such page",
            Self::TooLarge => "the PDF is too large to show",
        })
    }
}

impl std::error::Error for PdfError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct PdfDocument {
    pdf: Pdf,
    sizes: Vec<PageSize>,
}

impl fmt::Debug for PdfDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdfDocument")
            .field("pages", &self.sizes.len())
            .finish_non_exhaustive()
    }
}

impl PdfDocument {
    pub fn open(bytes: Vec<u8>) -> Result<Self, PdfError> {
        Self::load(bytes, Pdf::new)
    }

    pub fn open_with_password(bytes: Vec<u8>, password: &str) -> Result<Self, PdfError> {
        Self::load(bytes, |b| Pdf::new_with_password(b, password))
    }

    fn load(
        bytes: Vec<u8>,
        parse: impl FnOnce(Vec<u8>) -> Result<Pdf, LoadPdfError>,
    ) -> Result<Self, PdfError> {
        if bytes.len() as u64 > MAX_PDF_BYTES {
            return Err(PdfError::TooLarge);
        }
        let pdf = parse(bytes).map_err(|e| match e {
            LoadPdfError::Decryption(_) => PdfError::Encrypted,
            LoadPdfError::Invalid => PdfError::Invalid,
        })?;
        let sizes: Vec<PageSize> = pdf
            .pages()
            .iter()
            .map(|p| {
                let (width, height) = p.render_dimensions();
                PageSize { width, height }
            })
            .collect();
        if sizes.is_empty() {
            return Err(PdfError::Empty);
        }
        Ok(Self { pdf, sizes })
    }

    #[must_use]
    pub fn page_count(&self) -> usize {
        self.sizes.len()
    }

    #[must_use]
    pub fn page_sizes(&self) -> &[PageSize] {
        &self.sizes
    }

    pub fn render(&self, index: usize, width: u32) -> Result<RenderedPage, PdfError> {
        let size = *self.sizes.get(index).ok_or(PdfError::NoSuchPage)?;
        let scale = render_scale(size, width);
        let w = (size.width * scale).to_u16();
        let h = (size.height * scale).to_u16();
        self.draw(index, scale, w, h)
    }

    pub fn render_top_left_square(&self, index: usize, edge: u32) -> Result<RenderedPage, PdfError> {
        let size = *self.sizes.get(index).ok_or(PdfError::NoSuchPage)?;
        let (scale, drawn) = square_scale(size, edge);
        self.draw(index, scale, drawn, drawn)
    }

    fn draw(&self, index: usize, scale: f32, width: u16, height: u16) -> Result<RenderedPage, PdfError> {
        let page = self.pdf.pages().get(index).ok_or(PdfError::NoSuchPage)?;
        let cache = RenderCache::new();
        let mut ctx = RenderContext::new(width, height);
        let transform = Affine::scale(f64::from(scale)) * page.initial_transform(true).to_kurbo();
        render_into(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &mut ctx,
            transform,
        );
        ctx.flush();
        let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
        ctx.render_with(
            &mut pixmap,
            &mut Resources::default(),
            RasterizerSettings {
                target_init: TargetInit::Clear(WHITE),
                ..Default::default()
            },
        );
        Ok(RenderedPage {
            width: u32::from(pixmap.width()),
            height: u32::from(pixmap.height()),
            rgba: pixmap.data_as_u8_slice().to_vec(),
        })
    }
}

#[must_use]
pub fn render_scale(size: PageSize, width: u32) -> f32 {
    let w = f64::from(size.width.max(1.0));
    let h = f64::from(size.height.max(1.0));
    let want = f64::from(width.clamp(1, MAX_EDGE)) / w;
    let edge = f64::from(MAX_EDGE) / w.max(h);
    want.min(edge).to_f32()
}

fn square_scale(page: PageSize, side: u32) -> (f32, u16) {
    let short = page.width.min(page.height).max(1.0);
    let long = page.width.max(page.height).max(1.0);
    let want = side.clamp(1, MAX_EDGE).to_f32() / short;
    let scale = want.min(MAX_EDGE.to_f32() / long);
    let edge = (short * scale).round().to_u16();
    (scale, edge.max(1))
}

mod text;
pub use text::{TextHit, MAX_PAGE_CHARS, MAX_PAGE_HITS};

#[cfg(test)]
mod nav_tests;
#[cfg(any(test, feature = "sample"))]
pub mod sample;
#[cfg(test)]
mod tests;
