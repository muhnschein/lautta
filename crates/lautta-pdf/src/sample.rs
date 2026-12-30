// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]

use std::fmt::Write as _;
#[derive(Clone, Debug)]
pub struct Spec {
    pub w: u32,
    pub h: u32,
    pub rotate: u32,
    pub content: String,
}

pub const RED_SQUARE: &str = "1 0 0 rg 0 0 50 50 re f";

#[must_use]
pub fn page(w: u32, h: u32, content: &str) -> Spec {
    Spec {
        w,
        h,
        rotate: 0,
        content: content.to_owned(),
    }
}

#[must_use]
pub fn text(x: u32, y: u32, s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| match c {
            '\\' | '(' | ')' => format!("\\{c}"),
            _ if c.is_ascii() => c.to_string(),
            _ => format!("\\{:03o}", u32::from(c) & 0xff),
        })
        .collect();
    format!("BT /F1 12 Tf {x} {y} Td ({s}) Tj ET\n")
}

const FONT: &str =
    "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >>";

#[must_use]
pub fn build(pages: &[Spec]) -> Vec<u8> {
    Doc::new(pages.to_vec()).build()
}

#[must_use]
pub fn page_ref(index: usize) -> String {
    format!("{} 0 R", 3 + 2 * index)
}

#[must_use]
pub fn link(rect: [i32; 4], target: &str) -> String {
    let [x0, y0, x1, y1] = rect;
    format!("<< /Type /Annot /Subtype /Link /Rect [{x0} {y0} {x1} {y1}] {target} >>")
}

#[derive(Debug)]
pub struct Doc {
    pages: Vec<Spec>,
    catalog: String,
    page_entries: Vec<String>,
    page_resources: Vec<String>,
    objects: Vec<String>,
}

impl Doc {
    #[must_use]
    pub fn new(pages: Vec<Spec>) -> Self {
        let page_entries = vec![String::new(); pages.len()];
        let page_resources = page_entries.clone();
        Self {
            pages,
            catalog: String::new(),
            page_entries,
            page_resources,
            objects: Vec::new(),
        }
    }

    pub fn catalog(&mut self, entry: &str) -> &mut Self {
        self.catalog.push(' ');
        self.catalog.push_str(entry);
        self
    }

    pub fn page_entry(&mut self, index: usize, entry: &str) -> &mut Self {
        self.page_entries[index].push(' ');
        self.page_entries[index].push_str(entry);
        self
    }

    pub fn page_resource(&mut self, index: usize, entry: &str) -> &mut Self {
        self.page_resources[index].push(' ');
        self.page_resources[index].push_str(entry);
        self
    }

    #[must_use]
    pub fn ahead(&self, k: usize) -> String {
        format!("{} 0 R", 3 + 2 * self.pages.len() + self.objects.len() + k)
    }

    pub fn object(&mut self, body: &str) -> String {
        let r = self.ahead(0);
        self.objects.push(body.to_owned());
        r
    }

    pub fn outline(&mut self, items: &[(&str, u32, &str)]) -> &mut Self {
        let root = self.ahead(0);
        let refs: Vec<String> = (0..items.len()).map(|k| self.ahead(1 + k)).collect();
        self.catalog(&format!("/Outlines {root}"));
        self.object(&format!("<< /Type /Outlines /First {} >>", refs[0]));
        for (k, &(title, level, target)) in items.iter().enumerate() {
            let later = &items[k + 1..];
            let mut item = format!("<< /Title {title} {target}");
            if later.first().is_some_and(|i| i.1 == level + 1) {
                write!(item, " /First {}", refs[k + 1]).ok();
            }
            let next = later.iter().position(|i| i.1 <= level);
            if let Some(j) = next.filter(|&j| later[j].1 == level) {
                write!(item, " /Next {}", refs[k + 1 + j]).ok();
            }
            item.push_str(" >>");
            self.object(&item);
        }
        self
    }

    pub fn build(&self) -> Vec<u8> {
        let n = self.pages.len();
        let mut objects = vec![
            format!("<< /Type /Catalog /Pages 2 0 R{} >>", self.catalog),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {n} >>",
                (0..n).map(page_ref).collect::<Vec<_>>().join(" ")
            ),
        ];
        for (i, p) in self.pages.iter().enumerate() {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Rotate {} /Resources << {FONT}{} >> /Contents {} 0 R{} >>",
                p.w,
                p.h,
                p.rotate,
                self.page_resources[i],
                4 + 2 * i,
                self.page_entries[i]
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                p.content.len(),
                p.content
            ));
        }
        objects.extend(self.objects.iter().cloned());
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

pub const LOCKED_PASSWORD: &str = "sesame";
pub const LOCKED_OWNER_PASSWORD: &str = "owner-key";
pub const LOCKED_AES256: &[u8] = include_bytes!("fixtures/locked-aes256.pdf");
pub const LOCKED_RC4: &[u8] = include_bytes!("fixtures/locked-rc4.pdf");
