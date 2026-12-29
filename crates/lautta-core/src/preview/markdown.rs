// SPDX-License-Identifier: LGPL-2.1-or-later

use super::highlight::{self, ColouredText, Palette};
use crate::num::Num as _;
use crate::vpath::VPath;
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Instant;

const PRE: &str = "<pre style=\"white-space: pre-wrap; margin: 0px; ";

const MONO: &str = "font-family: 'JetBrains Mono'";

const MAX_PX: u32 = 400;

const DEFAULT_GAP: u32 = 12;

pub const BLOCK_BYTES: usize = 8 * 1024;

const MAX_NESTING: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Style {
    heading: Option<String>,
    accent: Option<String>,
    secondary: Option<String>,
    tint: Option<String>,
    rule: Option<String>,
    gap: u32,
    code_px: Option<u32>,
    syntax: Palette,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            heading: None,
            accent: None,
            secondary: None,
            tint: None,
            rule: None,
            gap: DEFAULT_GAP,
            code_px: None,
            syntax: Palette::default(),
        }
    }
}

impl Style {
    #[must_use]
    pub fn parse(spec: &str) -> Self {
        let mut style = Self {
            syntax: Palette::parse(spec),
            ..Self::default()
        };
        for (key, value) in spec.split(',').filter_map(|item| item.split_once('=')) {
            let value = value.trim();
            let colour = highlight::is_hex_colour(value).then(|| value.to_owned());
            let px = value.parse::<u32>().ok().filter(|n| *n <= MAX_PX);
            match key.trim() {
                "md-heading" => style.heading = colour,
                "md-accent" => style.accent = colour,
                "md-secondary" => style.secondary = colour,
                "md-tint" => style.tint = colour,
                "md-rule" => style.rule = colour,
                "md-gap" => style.gap = px.unwrap_or(DEFAULT_GAP),
                "md-code" => style.code_px = px,
                _ => {}
            }
        }
        style
    }
}

#[must_use]
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_escaped(&mut out, text);
    out
}

fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Web,
    Mail,
    Heading(String),
    File { path: VPath, folder: bool },
    Nowhere,
}

fn scheme_of(url: &str) -> Option<String> {
    let end = url.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))?;
    (end > 0 && url.get(end..).unwrap_or_default().starts_with(':'))
        .then(|| url.get(..end).unwrap_or_default().to_ascii_lowercase())
}

#[must_use]
pub fn link_target(doc: &VPath, href: &str) -> LinkTarget {
    let href = href.trim();
    if let Some(scheme) = scheme_of(href) {
        return match scheme.as_str() {
            "http" | "https" => LinkTarget::Web,
            "mailto" => LinkTarget::Mail,
            _ => LinkTarget::Nowhere,
        };
    }
    if let Some(fragment) = href.strip_prefix('#') {
        return LinkTarget::Heading(percent_decode_str(fragment).decode_utf8_lossy().into_owned());
    }
    let rel = href.split(['#', '?']).next().unwrap_or_default();
    if rel.is_empty() || rel.starts_with('/') {
        return LinkTarget::Nowhere;
    }
    let rel: Vec<u8> = percent_decode_str(rel).collect();
    let folder = doc.parent().unwrap_or_default();
    let mut parts: Vec<&[u8]> = folder.components().collect();
    for part in rel.split(|b| *b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                if parts.pop().is_none() {
                    return LinkTarget::Nowhere;
                }
            }
            name => parts.push(name),
        }
    }
    match VPath::parse(&parts.join(&b'/')) {
        Ok(path) if !path.is_root() => LinkTarget::File {
            path,
            folder: rel.ends_with(b"/"),
        },
        _ => LinkTarget::Nowhere,
    }
}

fn followable(url: &str) -> bool {
    let url = url.trim();
    if let Some(scheme) = scheme_of(url) {
        matches!(scheme.as_str(), "http" | "https" | "mailto")
    } else {
        let rel = url.split(['#', '?']).next().unwrap_or_default();
        url.len() > 1 && url.starts_with('#') || !rel.is_empty() && !rel.starts_with('/')
    }
}

#[must_use]
pub fn heading_slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

fn heading_number(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn align_attr(a: Alignment) -> &'static str {
    match a {
        Alignment::Left => " align=\"left\"",
        Alignment::Center => " align=\"center\"",
        Alignment::Right => " align=\"right\"",
        Alignment::None => "",
    }
}

fn color(c: Option<&str>) -> String {
    c.map(|c| format!("color: {c}; ")).unwrap_or_default()
}

fn bgcolor(c: Option<&str>) -> String {
    c.map(|c| format!(" bgcolor=\"{c}\"")).unwrap_or_default()
}

fn task_lists(events: &[Event<'_>]) -> HashSet<usize> {
    let mut open = Vec::new();
    let mut tasks = HashSet::new();
    for (i, event) in events.iter().enumerate() {
        match event {
            Event::Start(Tag::List(_)) => open.push(i),
            Event::End(TagEnd::List(_)) => {
                open.pop();
            }
            Event::TaskListMarker(_) => tasks.extend(open.last().copied()),
            _ => {}
        }
    }
    tasks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum List {
    Bullets,
    Numbers,
    Tasks,
}

struct Code {
    language: String,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Text,
    Heading,
    Quote,
    Code,
}

impl BlockKind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Heading => "heading",
            Self::Quote => "quote",
            Self::Code => "code",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub html: String,
    pub kind: BlockKind,
    pub joined: bool,
    pub anchor: Option<String>,
}

const NUMBER: &str = "<td width=\"40\" align=\"right\" style=\"white-space: nowrap\">";
const STEP_GOES_ON: &str = "<tr><td></td><td>";

fn numbered_list(margins: &str) -> String {
    format!("<table cellspacing=\"0\" cellpadding=\"0\"{margins}>")
}

enum Open {
    Quote(String),
    Bullets(String),
    Numbers { next: u64, margins: String },
    Item,
    Step,
    Table(String),
    Paragraph(String),
}

impl Open {
    fn reopen(&self) -> String {
        match self {
            Self::Quote(html) | Self::Bullets(html) | Self::Table(html) | Self::Paragraph(html) => {
                html.clone()
            }
            Self::Numbers { margins, .. } => numbered_list(margins),
            Self::Item => "<li>".to_owned(),
            Self::Step => STEP_GOES_ON.to_owned(),
        }
    }

    fn shows_when_empty(&self) -> bool {
        !matches!(self, Self::Numbers { .. } | Self::Step | Self::Paragraph(_))
    }

    fn close(&self) -> &'static str {
        match self {
            Self::Quote(_) => "</blockquote>",
            Self::Bullets(_) => "</ul>",
            Self::Item => "</li>",
            Self::Step => "</td></tr>",
            Self::Numbers { .. } | Self::Table(_) => "</table>",
            Self::Paragraph(_) => "</p>",
        }
    }
}

struct Renderer<'s> {
    style: &'s Style,
    block_bytes: usize,
    blocks: Vec<Block>,
    out: String,
    kind: BlockKind,
    depth: usize,
    open: Vec<Open>,
    flat: usize,
    inline: usize,
    deadline: Instant,
    lists: Vec<List>,
    task_line: bool,
    done_span: bool,
    task_paragraphs: u32,
    code: Option<Code>,
    aligns: Vec<Alignment>,
    column: usize,
    in_head: bool,
    body_rows: usize,
    image_alt: Option<String>,
    refused_links: Vec<bool>,
    heading: Option<String>,
    anchor: Option<String>,
    slugs: HashMap<String, usize>,
}

impl<'s> Renderer<'s> {
    fn new(style: &'s Style) -> Self {
        Renderer {
            style,
            block_bytes: BLOCK_BYTES,
            blocks: Vec::new(),
            out: String::new(),
            kind: BlockKind::Text,
            depth: 0,
            open: Vec::new(),
            flat: 0,
            inline: 0,
            deadline: crate::sys::later(Instant::now(), highlight::LIMITS.budget),
            lists: Vec::new(),
            task_line: false,
            done_span: false,
            task_paragraphs: 0,
            code: None,
            aligns: Vec::new(),
            column: 0,
            in_head: false,
            body_rows: 0,
            image_alt: None,
            refused_links: Vec::new(),
            heading: None,
            anchor: None,
            slugs: HashMap::new(),
        }
    }

    fn unique_slug(&mut self, text: &str) -> String {
        let slug = heading_slug(text);
        let seen = self.slugs.entry(slug.clone()).or_insert(0);
        let unique = if *seen == 0 {
            slug
        } else {
            format!("{slug}-{seen}")
        };
        *seen = (*seen).saturating_add(1);
        unique
    }

    fn text(&mut self, t: &str) {
        if let Some(heading) = &mut self.heading {
            heading.push_str(t);
        }
        if let Some(code) = &mut self.code {
            code.text.push_str(t);
        } else if let Some(alt) = &mut self.image_alt {
            alt.push_str(t);
        } else {
            for piece in pieces(t, self.block_bytes) {
                push_escaped(&mut self.out, piece);
                if self.inline == 0 && matches!(self.open.last(), Some(Open::Paragraph(_))) {
                    self.split_if_full();
                }
            }
        }
    }

    fn split_if_full(&mut self) {
        if self.out.len() < self.block_bytes || self.task_line || self.image_alt.is_some() {
            return;
        }
        self.end_block(true);
        for open in &self.open {
            self.out.push_str(&open.reopen());
        }
    }

    fn end_block(&mut self, joined: bool) {
        for open in self.open.iter().rev() {
            self.out.push_str(open.close());
        }
        if !self.out.is_empty() {
            self.blocks.push(Block {
                html: std::mem::take(&mut self.out),
                kind: self.kind,
                joined,
                anchor: self.anchor.take(),
            });
        } else if !joined {
            if let Some(last) = self.blocks.last_mut() {
                last.joined = false;
            }
        }
    }

    fn top_level(&self) -> bool {
        self.depth == 1
    }

    fn push_open(&mut self, open: Open) {
        self.out.push_str(&open.reopen());
        self.open.push(open);
    }

    fn pop_open(&mut self) {
        let Some(open) = self.open.pop() else { return };
        let start = open.reopen();
        if open.shows_when_empty() || !self.out.ends_with(&start) {
            self.out.push_str(open.close());
        } else {
            self.out.truncate(self.out.len().saturating_sub(start.len()));
        }
    }

    fn nest(&mut self, html: &str, open: Open) {
        let item = matches!(open, Open::Item | Open::Step);
        if self.flat > 0 || (!item && self.nesting() >= MAX_NESTING) {
            self.flat = self.flat.saturating_add(1);
            if item && !self.out.ends_with('>') {
                self.out.push_str("<br/>");
            }
        } else {
            self.out.push_str(html);
            self.open.push(open);
        }
    }

    fn nesting(&self) -> usize {
        self.open
            .iter()
            .filter(|open| !matches!(open, Open::Item | Open::Step))
            .count()
    }

    fn unnest(&mut self) {
        if self.flat > 0 {
            self.flat = self.flat.saturating_sub(1);
        } else {
            self.pop_open();
        }
    }

    fn in_tasks(&self) -> bool {
        self.lists.last() == Some(&List::Tasks)
    }

    fn close_done_span(&mut self) {
        if self.done_span {
            self.out.push_str("</span>");
            self.done_span = false;
        }
    }

    fn close_task_line(&mut self) {
        self.close_done_span();
        if self.task_line {
            self.out.push_str("</p>");
            self.task_line = false;
        }
    }

    #[allow(clippy::match_same_arms)]
    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.start_paragraph(),
            Tag::Heading { level, .. } => self.start_heading(level),
            Tag::BlockQuote(_) => self.start_quote(),
            Tag::CodeBlock(kind) => self.start_code(&kind),
            Tag::List(first) => self.start_list(first, false),
            Tag::Item => self.start_item(),
            Tag::Table(aligns) => self.start_table(aligns),
            Tag::TableHead => {
                self.in_head = true;
                self.column = 0;
                self.out.push_str("<tr>");
            }
            Tag::TableRow => self.start_row(),
            Tag::TableCell => self.start_cell(),
            Tag::FootnoteDefinition(_) => self.start_paragraph(),
            Tag::HtmlBlock => {}
            inline => self.start_inline(inline),
        }
    }

    fn start_inline(&mut self, tag: Tag<'_>) {
        self.inline = self.inline.saturating_add(1);
        match tag {
            Tag::Emphasis => self.out.push_str("<em>"),
            Tag::Strong => self.out.push_str("<strong>"),
            Tag::Strikethrough => self.out.push_str("<s>"),
            Tag::Link { dest_url, .. } => self.start_link(&dest_url),
            Tag::Image { .. } => self.image_alt = Some(String::new()),
            _ => {}
        }
    }

    fn start_paragraph(&mut self) {
        if self.task_line {
            if self.task_paragraphs > 0 {
                self.out.push_str("<br/>");
            }
            self.task_paragraphs = self.task_paragraphs.saturating_add(1);
            return;
        }
        let gap = self.style.gap;
        self.push_open(Open::Paragraph(format!(
            "<p style=\"margin-top: 0px; margin-bottom: {gap}px\">"
        )));
    }

    fn start_heading(&mut self, level: HeadingLevel) {
        self.close_task_line();
        let n = heading_number(level);
        let gap = self.style.gap;
        let top = if self.out.is_empty() { 0 } else { gap };
        let colour = color(self.style.heading.as_deref());
        if self.top_level() {
            self.heading = Some(String::new());
        }
        write!(
            self.out,
            "<h{n} style=\"{colour}font-weight: normal; margin-top: {top}px; margin-bottom: {}px\">",
            gap / 2
        )
        .ok();
    }

    fn start_quote(&mut self) {
        self.close_task_line();
        if self.top_level() {
            return;
        }
        let gap = self.style.gap;
        let html = format!(
            "<blockquote style=\"{}margin-top: 0px; margin-bottom: {gap}px; margin-left: {gap}px; margin-right: 0px\">",
            color(self.style.secondary.as_deref())
        );
        self.nest(&html, Open::Quote(html.clone()));
    }

    fn start_code(&mut self, kind: &CodeBlockKind<'_>) {
        self.close_task_line();
        let language = match kind {
            CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or_default().to_owned(),
            CodeBlockKind::Indented => String::new(),
        };
        self.code = Some(Code {
            language,
            text: String::new(),
        });
    }

    fn end_code(&mut self) {
        let Some(Code { language, text }) = self.code.take() else {
            return;
        };
        let text = text.strip_suffix('\n').map(str::to_owned).unwrap_or(text);
        let coloured = highlight::colour_fenced(&language, text, self.deadline);
        let half = self.block_bytes / 2;
        let lines = coloured.line_count();
        let mut body = String::new();
        let mut in_body = 0_usize;
        for index in 0..lines {
            let line = coloured.line(index).unwrap_or_default();
            let last = index.saturating_add(1) == lines;
            if line.len() < half {
                if in_body > 0 {
                    body.push('\n');
                }
                push_coloured(&mut body, &coloured, index, &self.style.syntax);
                in_body = in_body.saturating_add(1);
                if body.len() >= half && !last {
                    self.code_panel(&std::mem::take(&mut body), false);
                    in_body = 0;
                }
                continue;
            }
            if in_body > 0 {
                self.code_panel(&std::mem::take(&mut body), false);
                in_body = 0;
            }
            self.long_code_line(line, last);
        }
        if in_body > 0 {
            self.code_panel(&body, true);
        }
    }

    fn long_code_line(&mut self, line: &str, last_line: bool) {
        let mut parts = pieces(line, self.block_bytes / 2).peekable();
        while let Some(part) = parts.next() {
            self.code_panel(&escape_html(part), last_line && parts.peek().is_none());
        }
    }

    fn code_panel(&mut self, body: &str, last: bool) {
        if self.top_level() {
            let size = self
                .style
                .code_px
                .map(|px| format!("; font-size: {px}px"))
                .unwrap_or_default();
            write!(self.out, "{PRE}{MONO}{size}\">{body}</pre>").ok();
            if !last {
                self.end_block(true);
            }
            return;
        }
        let gap = self.style.gap;
        let bottom = if last { gap } else { 0 };
        let size = self
            .style
            .code_px
            .map(|px| format!("; font-size: {px}px"))
            .unwrap_or_default();
        write!(self.out,
            "<table width=\"100%\" cellspacing=\"0\" cellpadding=\"{}\"{} style=\"margin-bottom: {bottom}px\"><tr><td>{PRE}{MONO}{size}\">{body}</pre></td></tr></table>",
            gap / 2,
            bgcolor(self.style.tint.as_deref()),
        ).ok();
        self.split_if_full();
    }

    fn start_list(&mut self, first: Option<u64>, tasks: bool) {
        self.close_task_line();
        let kind = match first {
            _ if tasks => List::Tasks,
            None => List::Bullets,
            Some(_) => List::Numbers,
        };
        let bottom = if self.lists.is_empty() { self.style.gap } else { 0 };
        let margins = format!(" style=\"margin-top: 0px; margin-bottom: {bottom}px\"");
        match (kind, first) {
            (List::Tasks, _) => {}
            (List::Bullets, _) => {
                let html = format!("<ul{margins}>");
                self.nest(&html, Open::Bullets(html.clone()));
            }
            _ => self.nest(
                &numbered_list(&margins),
                Open::Numbers {
                    next: first.unwrap_or(1),
                    margins,
                },
            ),
        }
        self.lists.push(kind);
    }

    fn end_list(&mut self) {
        if self.lists.pop() != Some(List::Tasks) {
            self.unnest();
        }
    }

    fn start_item(&mut self) {
        if !self.in_tasks() {
            if let Some(Open::Numbers { next, .. }) = self.open.last_mut() {
                let number = *next;
                *next = (*next).saturating_add(1);
                self.nest(&format!("<tr>{NUMBER}{number}.&nbsp;</td><td>"), Open::Step);
            } else {
                self.nest("<li>", Open::Item);
            }
            return;
        }
        let gap = self.style.gap;
        let indent = self
            .lists
            .len()
            .saturating_sub(1)
            .to_u32()
            .saturating_mul(gap)
            .saturating_mul(2);
        write!(
            self.out,
            "<p style=\"margin-top: 0px; margin-bottom: {}px; margin-left: {indent}px\">",
            gap / 4
        )
        .ok();
        self.task_line = true;
        self.task_paragraphs = 0;
    }

    fn end_item(&mut self) {
        if self.in_tasks() {
            self.close_task_line();
        } else {
            self.unnest();
        }
    }

    fn task_marker(&mut self, done: bool) {
        let glyph = if done { "\u{2611}" } else { "\u{2610}" };
        match &self.style.accent {
            Some(c) => {
                write!(self.out, "<font color=\"{c}\">{glyph}</font>").ok();
            }
            None => self.out.push_str(glyph),
        }
        self.out.push_str("&nbsp;&nbsp;");
        if done && !self.done_span {
            write!(
                self.out,
                "<span style=\"{}\">",
                color(self.style.secondary.as_deref())
            )
            .ok();
            self.done_span = true;
        }
    }

    fn start_link(&mut self, url: &str) {
        let ok = followable(url);
        self.refused_links.push(!ok);
        if ok {
            self.out.push_str("<a href=\"");
            push_escaped(&mut self.out, url.trim());
            match &self.style.accent {
                Some(accent) => {
                    write!(self.out, "\" style=\"color: {accent}\">").ok();
                }
                None => self.out.push_str("\">"),
            }
        }
    }

    fn start_table(&mut self, aligns: Vec<Alignment>) {
        self.close_task_line();
        self.aligns = aligns;
        self.body_rows = 0;
        let gap = self.style.gap;
        self.push_open(Open::Table(format!(
            "<table width=\"100%\" cellspacing=\"0\" cellpadding=\"{}\" style=\"margin-bottom: {gap}px\">",
            gap / 4
        )));
    }

    fn rule_row(&mut self, colour: Option<&str>) {
        if colour.is_some() {
            write!(
                self.out,
                "<tr style=\"font-size: 1px\"><td colspan=\"{}\"{}></td></tr>",
                self.aligns.len().max(1),
                bgcolor(colour)
            )
            .ok();
        }
    }

    fn start_row(&mut self) {
        if self.body_rows > 0 {
            let tint = self.style.tint.clone();
            self.rule_row(tint.as_deref());
        }
        self.body_rows = self.body_rows.saturating_add(1);
        self.column = 0;
        self.out.push_str("<tr>");
    }

    fn start_cell(&mut self) {
        let align = self.aligns.get(self.column).copied().unwrap_or(Alignment::None);
        self.column = self.column.saturating_add(1);
        if self.in_head {
            let colour = color(self.style.accent.as_deref());
            write!(
                self.out,
                "<th{} style=\"{colour}font-weight: normal\">",
                align_attr(if align == Alignment::None {
                    Alignment::Left
                } else {
                    align
                })
            )
            .ok();
        } else {
            write!(self.out, "<td{}>", align_attr(align)).ok();
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::FootnoteDefinition => self.end_paragraph(),
            TagEnd::Heading(level) => {
                write!(self.out, "</h{}>", heading_number(level)).ok();
                if let Some(text) = self.heading.take() {
                    self.anchor = Some(self.unique_slug(&text));
                }
            }
            TagEnd::BlockQuote(_) => self.unnest(),
            TagEnd::Table => self.pop_open(),
            TagEnd::CodeBlock => self.end_code(),
            TagEnd::List(_) => self.end_list(),
            TagEnd::Item => self.end_item(),
            TagEnd::HtmlBlock => {}
            TagEnd::TableHead => {
                self.in_head = false;
                self.out.push_str("</tr>");
                let rule = self.style.rule.clone();
                self.rule_row(rule.as_deref());
            }
            TagEnd::TableRow => self.out.push_str("</tr>"),
            TagEnd::TableCell => {
                self.out.push_str(if self.in_head { "</th>" } else { "</td>" });
                return;
            }
            inline => {
                self.end_inline(inline);
                return;
            }
        }
        self.split_if_full();
    }

    fn end_paragraph(&mut self) {
        if self.task_line {
            self.close_done_span();
        } else {
            self.pop_open();
        }
    }

    fn end_inline(&mut self, tag: TagEnd) {
        self.inline = self.inline.saturating_sub(1);
        match tag {
            TagEnd::Emphasis => self.out.push_str("</em>"),
            TagEnd::Strong => self.out.push_str("</strong>"),
            TagEnd::Strikethrough => self.out.push_str("</s>"),
            TagEnd::Link if self.refused_links.pop() == Some(false) => self.out.push_str("</a>"),
            TagEnd::Image => self.end_image(),
            _ => {}
        }
    }

    fn end_image(&mut self) {
        let alt = self.image_alt.take().unwrap_or_default();
        let label = if alt.trim().is_empty() {
            "image"
        } else {
            alt.trim()
        };
        write!(
            self.out,
            "<em style=\"{}\">[",
            color(self.style.secondary.as_deref())
        )
        .ok();
        push_escaped(&mut self.out, label);
        self.out.push_str("]</em>");
    }

    fn inline_code(&mut self, c: &str) {
        let tint = self
            .style
            .tint
            .as_deref()
            .map(|t| format!("background-color: {t}; "))
            .unwrap_or_default();
        write!(self.out, "<code style=\"{tint}{MONO}\">").ok();
        push_escaped(&mut self.out, c);
        self.out.push_str("</code>");
        if let Some(heading) = &mut self.heading {
            heading.push_str(c);
        }
    }

    fn event(&mut self, event: Event<'_>, task_list: bool) {
        match &event {
            Event::Start(tag) => {
                if self.depth == 0 {
                    self.end_block(false);
                    self.kind = kind_of(tag);
                }
                self.depth = self.depth.saturating_add(1);
                self.handle(event, task_list);
            }
            Event::End(_) => {
                self.handle(event, task_list);
                self.depth = self.depth.saturating_sub(1);
                if self.depth == 0 {
                    self.end_block(false);
                    self.kind = BlockKind::Text;
                }
            }
            Event::Rule if self.depth == 0 => {
                self.end_block(false);
                self.handle(event, task_list);
                self.end_block(false);
            }
            _ => self.handle(event, task_list),
        }
    }

    fn handle(&mut self, event: Event<'_>, task_list: bool) {
        match event {
            Event::Start(Tag::List(first)) => self.start_list(first, task_list),
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => self.text(&t),
            Event::Code(c) => self.inline_code(&c),
            Event::Html(h) | Event::InlineHtml(h) => self.text(&h),
            Event::InlineMath(m) | Event::DisplayMath(m) => self.text(&m),
            Event::FootnoteReference(name) => self.text(&format!("[{name}]")),
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.out.push_str("<br/>"),
            Event::Rule => {
                self.out.push_str("<hr/>");
                self.split_if_full();
            }
            Event::TaskListMarker(done) => self.task_marker(done),
        }
    }
}

fn push_coloured(out: &mut String, doc: &ColouredText, index: usize, palette: &Palette) {
    let line = doc.line(index).unwrap_or_default();
    let mut from = 0;
    for span in doc.spans(index).unwrap_or_default() {
        let to = (span.end as usize).clamp(from, line.len());
        let piece = line.get(from..to).unwrap_or_default();
        match palette.colour(span.class) {
            Some(c) => {
                write!(out, "<span style=\"color: {c}\">").ok();
                push_escaped(out, piece);
                out.push_str("</span>");
            }
            None => push_escaped(out, piece),
        }
        from = to;
    }
    push_escaped(out, line.get(from..).unwrap_or_default());
}

fn kind_of(tag: &Tag<'_>) -> BlockKind {
    match tag {
        Tag::Heading { .. } => BlockKind::Heading,
        Tag::BlockQuote(_) => BlockKind::Quote,
        Tag::CodeBlock(_) => BlockKind::Code,
        _ => BlockKind::Text,
    }
}

fn pieces(text: &str, max: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = rest.len().min(max.max(1));
        while !rest.is_char_boundary(end) {
            end = end.saturating_add(1);
        }
        if end < rest.len() {
            let mut half = end / 2;
            while !rest.is_char_boundary(half) {
                half = half.saturating_add(1);
            }
            if let Some((space, c)) = rest
                .get(half..end)
                .unwrap_or_default()
                .char_indices()
                .rev()
                .find(|(_, c)| c.is_whitespace())
            {
                end = half.saturating_add(space).saturating_add(c.len_utf8());
            }
        }
        let (piece, tail) = rest.split_at(end);
        rest = tail;
        Some(piece)
    })
}

#[must_use]
pub fn render(md: &str, style: &Style) -> Vec<Block> {
    render_in(md, style, BLOCK_BYTES)
}

fn render_in(md: &str, style: &Style, block_bytes: usize) -> Vec<Block> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let events: Vec<Event<'_>> = Parser::new_ext(md, options).collect();
    let tasks = task_lists(&events);
    let mut r = Renderer::new(style);
    r.block_bytes = block_bytes;
    for (i, event) in events.into_iter().enumerate() {
        r.event(event, tasks.contains(&i));
    }
    r.close_task_line();
    r.open.clear();
    r.end_block(false);
    r.blocks
}

#[must_use]
pub fn render_prose(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let piece = pieces(rest, BLOCK_BYTES).next().unwrap_or(rest);
        let cut = match piece.rfind('\n') {
            Some(i) if piece.len() < rest.len() && i > 0 => i,
            _ => piece.len(),
        };
        let mut html = String::with_capacity(cut.saturating_add(64));
        html.push_str("<p style=\"white-space: pre-wrap; margin: 0px\">");
        push_escaped(&mut html, rest.get(..cut).unwrap_or_default());
        html.push_str("</p>");
        rest = rest.get(cut..).unwrap_or_default();
        rest = rest.strip_prefix('\n').unwrap_or(rest);
        blocks.push(Block {
            html,
            kind: BlockKind::Text,
            joined: !rest.is_empty(),
            anchor: None,
        });
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = "md-heading=#111111,md-accent=#222222,md-secondary=#333333,md-tint=#44444444,\
                        md-rule=#555555,md-gap=16,md-code=20,keyword=#ff0000,string=#00ff00";

    fn html(blocks: &[Block]) -> String {
        blocks.iter().map(|b| b.html.as_str()).collect()
    }

    fn plain_blocks(md: &str) -> Vec<Block> {
        render(md, &Style::default())
    }

    fn plain(md: &str) -> String {
        html(&render(md, &Style::default()))
    }

    fn styled(md: &str) -> String {
        html(&render(md, &Style::parse(SPEC)))
    }

    #[test]
    fn raw_script_is_escaped_not_passed_through() {
        let html = plain("<script>alert(1)</script>\n\nhello <b onclick=\"x\">there</b>");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<b "), "{html}");
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"), "{html}");
        assert!(html.contains("&lt;b onclick=&quot;x&quot;&gt;"), "{html}");
    }

    #[test]
    fn raw_html_blocks_are_shown_as_text() {
        let html = plain("<div>\n<img src=\"http://evil/x.png\">\n</div>\n");
        assert!(!html.contains("<img") && !html.contains("<div"), "{html}");
        assert!(
            html.contains("&lt;img src=&quot;http://evil/x.png&quot;&gt;"),
            "{html}"
        );
    }

    #[test]
    fn style_takes_checked_values_only() {
        let style = Style::parse(SPEC);
        assert_eq!(style.heading.as_deref(), Some("#111111"));
        assert_eq!(style.accent.as_deref(), Some("#222222"));
        assert_eq!(style.secondary.as_deref(), Some("#333333"));
        assert_eq!(style.tint.as_deref(), Some("#44444444"));
        assert_eq!(style.rule.as_deref(), Some("#555555"));
        assert_eq!((style.gap, style.code_px), (16, Some(20)));
        assert_eq!(style.syntax.colour(highlight::Class::Keyword), Some("#ff0000"));
        let bad = Style::parse(
            "md-heading=red\"><script>,md-tint=#12345,md-gap=-1,md-code=401,md-accent= #abcdef ",
        );
        assert_eq!(bad.heading, None);
        assert_eq!(bad.tint, None);
        assert_eq!(
            bad.accent.as_deref(),
            Some("#abcdef"),
            "spaces around a value are fine"
        );
        assert_eq!((bad.gap, bad.code_px), (DEFAULT_GAP, None));
        assert_eq!(Style::parse("md-code=400").code_px, Some(400));
        assert_eq!(Style::parse(""), Style::default());
    }

    #[test]
    fn headings_take_the_heading_colour_in_normal_weight() {
        let html = styled("# Title\n\ntext\n\n###### Six");
        assert!(
            html.starts_with(
                "<h1 style=\"color: #111111; font-weight: normal; margin-top: 0px; margin-bottom: 8px\">Title</h1>"
            ),
            "a heading block leaves its top gap to the viewer: {html}"
        );
        assert!(
            html.contains("<h6 style=\"color: #111111; font-weight: normal; margin-top: 0px"),
            "{html}"
        );
        assert!(
            styled("- a\n\n  ## h\n").contains("<h2 style=\"color: #111111; font-weight: normal; margin-top: 16px; margin-bottom: 8px\">h</h2>"),
            "a heading inside a list keeps its gap"
        );
        assert!(plain("## a")
            .starts_with("<h2 style=\"font-weight: normal; margin-top: 0px; margin-bottom: 6px\">"));
    }

    #[test]
    fn paragraphs_are_spaced_by_the_gap() {
        assert_eq!(
            styled("one\n\ntwo"),
            "<p style=\"margin-top: 0px; margin-bottom: 16px\">one</p><p style=\"margin-top: 0px; margin-bottom: 16px\">two</p>"
        );
    }

    #[test]
    fn code_asks_for_bundled_face() {
        assert_eq!(MONO, format!("font-family: '{}'", crate::fonts::MONO_FAMILY));
    }

    #[test]
    fn inline_markup_and_code() {
        let html = styled("some *em* and **strong** and `a<b` and ~~gone~~");
        assert!(html.contains("<em>em</em>"));
        assert!(html.contains("<strong>strong</strong>"));
        assert!(
            html.contains(
                "<code style=\"background-color: #44444444; font-family: 'JetBrains Mono'\">a&lt;b</code>"
            ),
            "{html}"
        );
        assert!(html.contains("<s>gone</s>"));
        assert!(plain("`x`").contains("<code style=\"font-family: 'JetBrains Mono'\">x</code>"));
    }

    #[test]
    fn code_blocks_sit_on_a_tinted_panel_and_stay_escaped() {
        let html = styled("```\nfn main() { if a < b && c > d {} }\n```\n");
        assert_eq!(
            html,
            "<pre style=\"white-space: pre-wrap; margin: 0px; font-family: 'JetBrains Mono'; font-size: 20px\">\
             fn main() { if a &lt; b &amp;&amp; c &gt; d {} }</pre>",
            "the viewer draws the panel of a top-level block"
        );
        assert_eq!(
            plain("    x\n"),
            "<pre style=\"white-space: pre-wrap; margin: 0px; font-family: 'JetBrains Mono'\">x</pre>"
        );
    }

    #[test]
    fn fenced_code_with_a_known_language_is_coloured() {
        let html = styled("```rust\nfn main() { let s = \"<x>\"; }\n```\n");
        assert!(
            html.contains("<span style=\"color: #ff0000\">fn</span>"),
            "{html}"
        );
        assert!(
            html.contains("<span style=\"color: #00ff00\">&quot;&lt;x&gt;&quot;</span>"),
            "{html}"
        );
        let unknown = styled("```nosuchlang\nfn main() {}\n```\n");
        assert!(!unknown.contains("<span"), "{unknown}");
        assert!(unknown.contains(">fn main() {}</pre>"), "{unknown}");
        let late = render_code_after_deadline("```rust\nfn main() {}\n```\n");
        assert!(!late.contains("<span"), "out of time: plain: {late}");
    }

    fn render_code_after_deadline(md: &str) -> String {
        let style = Style::parse(SPEC);
        let mut r = Renderer::new(&style);
        r.deadline = Instant::now();
        for event in Parser::new(md) {
            r.event(event, false);
        }
        r.out
    }

    #[test]
    fn coloured_lines_keep_their_breaks_and_uncoloured_tail() {
        let html = styled("```sh\nif true; then\n  echo \"hi\"\nfi\n```\n");
        assert!(
            html.contains("<span style=\"color: #ff0000\">if</span> true; <span style=\"color: #ff0000\">then</span>\n  echo <span style=\"color: #00ff00\">&quot;hi&quot;</span>\n<span style=\"color: #ff0000\">fi</span></pre>"),
            "{html}"
        );
    }

    #[test]
    fn code_blocks_wrap_and_keep_their_lines() {
        let long = "x".repeat(300);
        for md in [
            format!("```\n{long}\n  next\n```\n"),
            format!("    {long}\n      next\n"),
        ] {
            let html = plain(&md);
            assert_eq!(html.matches("<pre").count(), 1, "{html}");
            assert!(html.contains(PRE), "a code block may wrap: {html}");
            assert!(html.contains(&format!("{long}\n  next</pre>")), "{html}");
        }
        assert!(plain("> ```\n> a\n> ```").contains(PRE), "quoted code wraps too");
    }

    #[test]
    fn lists_ordered_unordered_and_nested() {
        let html = styled("- a\n- b\n  - c\n\n3. x\n4. y\n");
        assert!(
            html.contains(
                "<ul style=\"margin-top: 0px; margin-bottom: 16px\"><li>a</li><li>b\
                 <ul style=\"margin-top: 0px; margin-bottom: 0px\"><li>c</li></ul></li></ul>"
            ),
            "{html}"
        );
        let row = |number: u64, text: &str| format!("<tr>{NUMBER}{number}.&nbsp;</td><td>{text}</td></tr>");
        let table = |bottom: u32, rows: &str| {
            let style = format!("margin-top: 0px; margin-bottom: {bottom}px");
            format!("<table cellspacing=\"0\" cellpadding=\"0\" style=\"{style}\">{rows}</table>")
        };
        assert!(html.contains(&table(16, &(row(3, "x") + &row(4, "y")))), "{html}");
        assert_eq!(plain("1. one\n"), table(12, &row(1, "one")));
        let nested = plain("1. a\n   1. b\n   - c\n2. d\n");
        assert!(
            nested.contains(&("a".to_owned() + &table(0, &row(1, "b")) + "<ul")),
            "{nested}"
        );
        assert!(nested.ends_with(&(row(2, "d") + "</table>")), "{nested}");
    }

    #[test]
    fn task_lists_are_lines_with_check_boxes() {
        let html = styled("- [x] done\n- [ ] todo\n\nafter");
        assert_eq!(
            html,
            "<p style=\"margin-top: 0px; margin-bottom: 4px; margin-left: 0px\"><font color=\"#222222\">\u{2611}</font>&nbsp;&nbsp;<span style=\"color: #333333; \">done</span></p>\
             <p style=\"margin-top: 0px; margin-bottom: 4px; margin-left: 0px\"><font color=\"#222222\">\u{2610}</font>&nbsp;&nbsp;todo</p>\
             <p style=\"margin-top: 0px; margin-bottom: 16px\">after</p>"
        );
        assert!(
            !html.contains("<ul") && !html.contains("<li"),
            "Qt would draw bullets: {html}"
        );
        assert!(plain("- [ ] x").contains("\u{2610}&nbsp;&nbsp;x</p>"));
    }

    #[test]
    fn loose_and_nested_task_lists_close_their_lines() {
        let html = styled("- [x] one\n\n  more\n- [ ] two\n  - [ ] inner\n  - plain\n");
        assert_eq!(html.matches("<p").count(), html.matches("</p>").count(), "{html}");
        assert_eq!(
            html.matches("<span").count(),
            html.matches("</span>").count(),
            "{html}"
        );
        assert!(
            html.contains("margin-left: 32px\"><font color=\"#222222\">\u{2610}</font>&nbsp;&nbsp;inner"),
            "{html}"
        );
        assert!(
            html.contains("one</span><br/>more</p>"),
            "paragraphs of one task stay on its line: {html}"
        );
        let mixed = styled("- [ ] task\n  ```\n  code\n  ```\n- next\n");
        assert!(
            mixed.contains("task</p><table"),
            "block ends the line first: {mixed}"
        );
        let quoted = styled("- [ ] t\n  > q\n  # h\n  | a |\n  |---|\n  | b |\n");
        assert!(quoted.contains("t</p><blockquote"), "{quoted}");
        assert_eq!(
            quoted.matches("<p").count(),
            quoted.matches("</p>").count(),
            "{quoted}"
        );
    }

    #[test]
    fn each_top_level_element_is_a_block_of_its_kind() {
        let blocks = render(
            "# Head\n\npara\n\n> quoted\n> > inner\n\n```\ncode\n```\n\n- a\n\n---\n\n| t |\n|---|\n| 1 |\n",
            &Style::parse(SPEC),
        );
        let kinds: Vec<_> = blocks.iter().map(|b| (b.kind.name(), b.joined)).collect();
        assert_eq!(
            kinds,
            [
                ("heading", false),
                ("text", false),
                ("quote", false),
                ("code", false),
                ("text", false),
                ("text", false),
                ("text", false)
            ]
        );
        assert_eq!(
            blocks[2].html,
            "<p style=\"margin-top: 0px; margin-bottom: 16px\">quoted</p>\
             <blockquote style=\"color: #333333; margin-top: 0px; margin-bottom: 16px; margin-left: 16px; margin-right: 0px\">\
             <p style=\"margin-top: 0px; margin-bottom: 16px\">inner</p></blockquote>",
            "top-level quote: viewer draws the bar; nested one indents"
        );
        assert_eq!(
            blocks[3].html,
            "<pre style=\"white-space: pre-wrap; margin: 0px; font-family: 'JetBrains Mono'; font-size: 20px\">code</pre>",
            "top-level code: viewer draws the panel"
        );
        assert_eq!(blocks[5].html, "<hr/>");
    }

    #[test]
    fn a_big_quote_or_code_block_comes_in_joined_parts() {
        let quote = format!("> {}", "word ".repeat(3000));
        let blocks = render(&quote, &Style::default());
        assert!(blocks.len() > 1);
        assert!(blocks.iter().all(|b| b.kind == BlockKind::Quote));
        let joins: Vec<_> = blocks.iter().map(|b| b.joined).collect();
        assert_eq!(joins.iter().filter(|j| !**j).count(), 1, "{joins:?}");
        assert!(!joins[joins.len() - 1], "last part ends the quote");
        let code = format!("```\n{}```\nafter", "line of code\n".repeat(2000));
        let blocks = render(&code, &Style::default());
        let (last, parts) = blocks.split_last().unwrap();
        assert_eq!(
            last.html,
            "<p style=\"margin-top: 0px; margin-bottom: 12px\">after</p>"
        );
        assert!(parts.len() > 2);
        let (end, run) = parts.split_last().unwrap();
        assert!(
            run.iter().all(|b| b.kind == BlockKind::Code && b.joined),
            "panels touch"
        );
        assert!(end.kind == BlockKind::Code && !end.joined);
        assert!(run
            .iter()
            .all(|b| b.html.starts_with(PRE) && b.html.ends_with("code</pre>")));
    }

    #[test]
    fn nested_code_keeps_a_tinted_table_panel() {
        let html = styled("- item\n\n  ```\n  x\n  ```\n");
        assert!(
            html.contains("<table width=\"100%\" cellspacing=\"0\" cellpadding=\"8\" bgcolor=\"#44444444\" style=\"margin-bottom: 16px\"><tr><td><pre"),
            "{html}"
        );
    }

    #[test]
    fn rule_and_breaks() {
        let html = plain("---\n\nline one  \nline two\nsoft");
        assert!(html.starts_with("<hr/>"));
        assert!(html.contains("line one<br/>line two soft"), "{html}");
    }

    #[test]
    fn images_become_alt_text_only() {
        let html = styled("![a *cat*](http://tracker.example/pixel.png \"t\") and ![](x.png)");
        assert!(
            !html.contains("<img") && !html.contains("tracker.example"),
            "{html}"
        );
        assert!(
            html.contains("<em style=\"color: #333333; \">[a cat]</em>"),
            "{html}"
        );
        assert!(html.contains("[image]</em>"), "{html}");
    }

    #[test]
    fn links_keep_safe_targets_only() {
        let html = plain("[ok](https://example.org/a?b=1&c=2) [mail](mailto:a@b.c) [rel](docs/x.md)");
        assert!(
            html.contains("<a href=\"https://example.org/a?b=1&amp;c=2\">ok</a>"),
            "{html}"
        );
        assert!(html.contains("<a href=\"mailto:a@b.c\">mail</a>"));
        assert!(html.contains("<a href=\"docs/x.md\">rel</a>"));
        assert!(
            styled("[a](https://e.org)").contains("<a href=\"https://e.org\" style=\"color: #222222\">a</a>")
        );
        assert!(plain("[top](#top)").contains("<a href=\"#top\">top</a>"));
        for bad in [
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
            "JaVaScRiPt:x",
            "ftp://example.org/x",
            "/home/defaultuser/x.md",
            "//example.org/x",
            "#",
        ] {
            let html = plain(&format!("[click]({bad})"));
            assert!(!html.contains("href") && !html.contains("</a>"), "{bad}: {html}");
            assert!(html.contains("click"), "{bad}: {html}");
        }
    }

    #[test]
    fn link_text_with_quotes_cannot_break_out_of_the_attribute() {
        let html = plain("[x](<http://a/\"onmouseover=\"y>)");
        assert!(!html.contains("\"onmouseover"), "{html}");
        assert!(html.contains("&quot;onmouseover=&quot;"), "{html}");
    }

    #[test]
    fn tables_have_a_header_rule_and_soft_row_rules() {
        let html = styled("| a | b |\n|:--|--:|\n| 1 | 2 |\n| 3 | 4 |\n");
        assert_eq!(
            html,
            "<table width=\"100%\" cellspacing=\"0\" cellpadding=\"4\" style=\"margin-bottom: 16px\">\
             <tr><th align=\"left\" style=\"color: #222222; font-weight: normal\">a</th>\
             <th align=\"right\" style=\"color: #222222; font-weight: normal\">b</th></tr>\
             <tr style=\"font-size: 1px\"><td colspan=\"2\" bgcolor=\"#555555\"></td></tr>\
             <tr><td align=\"left\">1</td><td align=\"right\">2</td></tr>\
             <tr style=\"font-size: 1px\"><td colspan=\"2\" bgcolor=\"#44444444\"></td></tr>\
             <tr><td align=\"left\">3</td><td align=\"right\">4</td></tr></table>"
        );
        let bare = plain("| a |\n|---|\n| 1 |\n| 2 |\n");
        assert!(!bare.contains("font-size: 1px"), "no colours, no rules: {bare}");
        assert!(
            bare.contains("<th align=\"left\" style=\"font-weight: normal\">a</th>"),
            "headers sit left like cells: {bare}"
        );
        let second = styled("| a |\n|---|\n| 1 |\n\n| b |\n|---|\n| 2 |\n");
        assert_eq!(
            second.matches("#44444444").count(),
            0,
            "rows counted per table: {second}"
        );
    }

    #[test]
    fn html_entities_are_decoded_then_escaped() {
        assert_eq!(
            plain("a &lt;b&gt; &amp; c"),
            "<p style=\"margin-top: 0px; margin-bottom: 12px\">a &lt;b&gt; &amp; c</p>"
        );
    }

    #[test]
    fn nul_and_deep_nesting_do_not_panic() {
        assert!(plain("a\0b").contains('\u{FFFD}'));
        let deep = ">".repeat(5000) + " x";
        assert!(plain(&deep).contains('x'));
        let lists = "- ".repeat(2000) + "x";
        assert!(plain(&lists).contains('x'));
        let tasks = "- [ ] ".repeat(500) + "x";
        assert!(plain(&tasks).contains('x'));
        assert_eq!(plain(""), "");
    }

    #[test]
    fn deep_nesting_renders_flat_in_output_linear_to_input() {
        let lines: String = (0..300)
            .map(|i| format!("{}- item{i}\n", "  ".repeat(i)))
            .collect::<Vec<_>>()
            .concat();
        for md in [
            "> ".repeat(3000) + "x",
            "- ".repeat(3000) + "x",
            "1. ".repeat(2000) + "x",
            "> - ".repeat(1500) + "x",
            lines.clone() + "  x",
        ] {
            let md = md + "\n\n# h\n\n- after\n";
            let blocks = render(&md, &Style::parse(SPEC));
            let total: usize = blocks.iter().map(|b| b.html.len()).sum();
            assert!(total < 2 * md.len(), "{total} bytes from {}", md.len());
            for block in &blocks {
                balanced(&block.html);
                assert_eq!(
                    block.html.matches("<blockquote").count(),
                    block.html.matches("</blockquote>").count()
                );
            }
            assert!(visible(&html(&blocks)).contains("xh"), "{md:.20}");
            let last = &blocks[blocks.len() - 1].html;
            assert!(last.starts_with("<ul"), "nesting ends with its element: {last}");
        }
        let html = plain(&lines);
        assert_eq!(
            (html.matches("<ul").count(), html.matches("<li>").count()),
            (MAX_NESTING, MAX_NESTING),
            "list on the last level keeps its item: {html}"
        );
        assert!(
            html.contains("item298<br/>item299</li>"),
            "flat items keep a line each"
        );
        assert!(
            !plain(&("- ".repeat(100) + "x")).contains("<br/>"),
            "empty items add no lines"
        );
    }

    #[test]
    fn nesting_past_the_limit_stays_in_the_deepest_quote_or_list() {
        let quotes = |depth: usize| plain(&("> ".repeat(depth) + "x")).matches("<blockquote").count();
        assert_eq!(
            quotes(MAX_NESTING),
            MAX_NESTING - 1,
            "top-level quote is the viewer's bar"
        );
        assert_eq!(quotes(MAX_NESTING + 1), MAX_NESTING);
        assert_eq!(quotes(MAX_NESTING + 2), MAX_NESTING);
        assert_eq!(quotes(5000), MAX_NESTING);
        let mixed = plain(&("> > ".to_owned() + &"- ".repeat(40) + "x"));
        assert_eq!(
            (
                mixed.matches("<blockquote").count(),
                mixed.matches("<ul").count(),
                mixed.matches("<li>").count()
            ),
            (1, MAX_NESTING - 1, MAX_NESTING - 1),
            "{mixed}"
        );
    }

    fn doc(p: &str) -> VPath {
        VPath::parse(p.as_bytes()).unwrap()
    }

    fn file(p: &str, folder: bool) -> LinkTarget {
        LinkTarget::File { path: doc(p), folder }
    }

    #[test]
    fn link_targets_are_sorted_by_where_they_go() {
        let here = doc("notes/readme.md");
        let cases = [
            ("https://example.org/a", LinkTarget::Web),
            (" HTTP://example.org ", LinkTarget::Web),
            ("mailto:a@b.c", LinkTarget::Mail),
            ("ftp://example.org", LinkTarget::Nowhere),
            ("javascript:x", LinkTarget::Nowhere),
            ("#details", LinkTarget::Heading("details".into())),
            ("#caf%C3%A9", LinkTarget::Heading("café".into())),
            ("other.md", file("notes/other.md", false)),
            ("./other.md#part", file("notes/other.md", false)),
            ("sub/a%20b.md?x=1", file("notes/sub/a b.md", false)),
            ("../top.md", file("top.md", false)),
            ("pics/", file("notes/pics", true)),
            ("../../outside.md", LinkTarget::Nowhere),
            ("..", LinkTarget::Nowhere),
            ("/etc/passwd", LinkTarget::Nowhere),
            ("", LinkTarget::Nowhere),
            ("?q", LinkTarget::Nowhere),
            ("a%00b.md", LinkTarget::Nowhere),
        ];
        for (href, want) in cases {
            assert_eq!(link_target(&here, href), want, "{href:?}");
        }
        assert_eq!(link_target(&doc("readme.md"), "x.md"), file("x.md", false));
    }

    #[test]
    fn top_level_headings_get_unique_anchors() {
        let blocks =
            plain_blocks("# Intro\n\nText\n\n## Details & `more`\n\n## Details & more\n\n> # Quoted\n");
        let anchors: Vec<Option<&str>> = blocks.iter().map(|b| b.anchor.as_deref()).collect();
        assert_eq!(
            anchors,
            [
                Some("intro"),
                None,
                Some("details--more"),
                Some("details--more-1"),
                None
            ]
        );
    }

    #[test]
    fn heading_slugs_follow_the_common_rule() {
        assert_eq!(heading_slug(" Hello, World! "), "hello-world");
        assert_eq!(heading_slug("Ääkköset ja_snake-case"), "ääkköset-ja_snake-case");
        assert_eq!(heading_slug("1.2 Setup"), "12-setup");
    }

    #[test]
    fn prose_keeps_lines_and_escapes_everything() {
        assert_eq!(
            render_prose("# no heading\n\n  <i>a</i> & \0"),
            [Block {
                html: "<p style=\"white-space: pre-wrap; margin: 0px\"># no heading\n\n  &lt;i&gt;a&lt;/i&gt; &amp; \u{FFFD}</p>"
                    .to_owned(),
                kind: BlockKind::Text,
                joined: false,
                anchor: None,
            }]
        );
        assert!(render_prose("").is_empty());
    }

    #[test]
    fn long_prose_is_cut_at_line_breaks_into_blocks() {
        let line = "word ".repeat(30);
        let text = vec![line.as_str(); 400].join("\n");
        let blocks = render_prose(&text);
        assert!(blocks.len() > 4, "{}", blocks.len());
        let open = "<p style=\"white-space: pre-wrap; margin: 0px\">";
        let mut back = Vec::new();
        for (i, block) in blocks.iter().enumerate() {
            assert_eq!(block.joined, i + 1 < blocks.len(), "parts join, last ends");
            let block = &block.html;
            assert!(block.len() <= BLOCK_BYTES + open.len() + 4, "{}", block.len());
            let inner = block
                .strip_prefix(open)
                .and_then(|b| b.strip_suffix("</p>"))
                .unwrap();
            assert!(inner.ends_with("word "), "cut at a line break: {inner:?}");
            back.push(inner);
        }
        assert_eq!(back.join("\n"), text, "nothing lost or added");
        let one_line = "é".repeat(BLOCK_BYTES);
        let blocks = render_prose(&one_line);
        assert_eq!(blocks.len(), 2, "a line without breaks is cut too");
        assert!(blocks.iter().all(|b| b.html.len() <= BLOCK_BYTES + 64));
    }

    fn visible(html: &str) -> String {
        let mut out = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => out.push(c),
                _ => {}
            }
        }
        out
    }

    fn balanced(block: &str) {
        for (open, close) in [
            ("<table", "</table>"),
            ("<tr", "</tr>"),
            ("<p ", "</p>"),
            ("<ul", "</ul>"),
            ("<td", "</td>"),
            ("<li>", "</li>"),
            ("<pre", "</pre>"),
            ("<span", "</span>"),
            ("<em", "</em>"),
            ("<strong>", "</strong>"),
            ("<a ", "</a>"),
        ] {
            assert_eq!(
                block.matches(open).count(),
                block.matches(close).count(),
                "{open} in {block}"
            );
        }
    }

    fn crazy() -> String {
        let words = "ferry lake island harbour stove tent map battery route camp ";
        let mut md = String::new();
        for i in 0..60 {
            write!(
                md,
                "## Section {i}\n\n{} **bold** *it* `c{i}` [l](https://e.org/{i})\n\n",
                words.repeat(6)
            )
            .ok();
            md += &(0..6)
                .map(|j| format!("- [{}] {words}\n", if j % 2 == 0 { 'x' } else { ' ' }))
                .collect::<Vec<_>>()
                .concat();
            md += "\n";
            md += &(0..8)
                .map(|j| format!("{}- {words}\n", "  ".repeat(j % 4)))
                .collect::<Vec<_>>()
                .concat();
            write!(md, "\n> {}\n> > nested {words}\n\n", words.repeat(4)).ok();
            write!(
                md,
                "```rust\n{}```\n\n",
                "fn f(x: u32) -> String { format!(\"{}\", x) }\n".repeat(10)
            )
            .ok();
            write!(
                md,
                "| a | b |\n|---|--:|\n{}\n",
                format!("| {words} | {i} |\n").repeat(8)
            )
            .ok();
        }
        write!(md, "{}\n\n", words.repeat(3000)).ok();
        write!(md, "```\n{}\n```\n\n", "x".repeat(40_000)).ok();
        write!(md, "```sh\n{}```\n\n", "echo \"hi\"\n".repeat(5000)).ok();
        write!(md, "> {}\n\n", format!("{words}\n> \n> ").repeat(400)).ok();
        md += &(1..=2000)
            .map(|n| format!("{n}. {words}\n"))
            .collect::<Vec<_>>()
            .concat();
        write!(md, "\n| a |\n|---|\n{}", format!("| {words} |\n").repeat(2000)).ok();
        md
    }

    #[test]
    fn a_big_complex_document_comes_in_small_whole_blocks() {
        let md = crazy();
        let style = Style::parse(SPEC);
        let blocks = render(&md, &style);
        assert!(blocks.len() > 100, "{}", blocks.len());
        for block in &blocks {
            let b = &block.html;
            assert!(
                b.len() <= 3 * BLOCK_BYTES,
                "{} bytes: {:?}",
                b.len(),
                b.get(..200)
            );
            balanced(b);
            assert!(!visible(b).trim().is_empty(), "no empty block: {b}");
        }
        let whole = render_in(&md, &style, usize::MAX);
        assert!(whole.len() < blocks.len() && whole.iter().all(|b| !b.joined));
        let text = |html: &str| visible(html).replace('\n', "");
        let (split, single) = (text(&html(&blocks)), text(&html(&whole)));
        let at = split
            .chars()
            .zip(single.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let near = |t: &str| t.chars().skip(at.saturating_sub(40)).take(80).collect::<String>();
        assert!(
            split == single,
            "differs at {at}: {:?} vs {:?}",
            near(&split),
            near(&single)
        );
        let numbered: Vec<usize> = blocks.iter().flat_map(|b| numbers(&b.html)).collect();
        assert_eq!(numbered, (1..=2000).collect::<Vec<_>>());
    }

    #[test]
    fn a_code_block_comes_in_whole_parts_that_end_with_it() {
        let long = "y".repeat(300);
        for n in 1..60 {
            let lines = "let x = 1;\n".repeat(n);
            for code in [
                lines.clone(),
                format!("a\n{long}\nb\n{lines}"),
                format!("{lines}{long}\n"),
            ] {
                let blocks = render_in(&format!("```\n{code}```\n\nafter\n"), &Style::default(), 128);
                let parts: Vec<&Block> = blocks.iter().filter(|b| b.kind == BlockKind::Code).collect();
                let (last, rest) = parts.split_last().unwrap();
                assert!(
                    rest.iter().all(|b| b.joined) && !last.joined,
                    "{n} lines: {parts:?}"
                );
                assert!(
                    parts.iter().all(|b| !visible(&b.html).is_empty()),
                    "no empty part: {parts:?}"
                );
                let text: String = parts.iter().map(|b| visible(&b.html).replace('\n', "")).collect();
                assert_eq!(text, code.replace('\n', ""), "{n} lines, in order");
            }
        }
    }

    #[test]
    fn nested_code_in_parts_keeps_its_gap_on_the_last_part() {
        let long = "y".repeat(300);
        for n in 1..60 {
            let lines = "let x = 1;\n".repeat(n);
            for code in [lines.clone(), format!("{lines}{long}\n")] {
                let md = format!(
                    "- item\n\n  ```\n{}  ```\n",
                    code.lines()
                        .map(|l| format!("  {l}\n"))
                        .collect::<Vec<_>>()
                        .concat()
                );
                let html = html(&render_in(&md, &Style::default(), 128));
                let margins: Vec<&str> = html
                    .match_indices("style=\"margin-bottom: ")
                    .map(|(i, _)| html.get(i + 22..i + 25).unwrap())
                    .collect();
                let (last, rest) = margins.split_last().unwrap();
                assert!(
                    *last == "12p" && rest.iter().all(|m| *m == "0px"),
                    "{n} lines: {margins:?} in {html}"
                );
            }
        }
        assert!(
            plain("```\n```\n").contains("Mono'\"></pre>"),
            "an empty code block still shows"
        );
    }

    #[test]
    fn pieces_cut_after_a_space_in_their_second_half_and_never_inside_a_char() {
        let cut = |t, max| pieces(t, max).collect::<Vec<_>>();
        assert_eq!(cut("aaaa bbbbbb", 8), ["aaaa ", "bbbbbb"]);
        assert_eq!(
            cut("a bbbbbbbbb", 8),
            ["a bbbbbb", "bbb"],
            "no space in second half"
        );
        assert_eq!(cut("a\u{e4}\u{20ac}b", 2), ["a\u{e4}", "\u{20ac}", "b"]);
        assert_eq!(cut("\u{20ac}\u{20ac}", 1), ["\u{20ac}", "\u{20ac}"]);
        let finnish = "\u{e4}\u{e4}\u{e4} ".repeat(3000);
        assert_eq!(
            cut(&finnish, BLOCK_BYTES).concat(),
            finnish,
            "long text of two-byte chars cuts cleanly"
        );
    }

    #[test]
    fn pieces_cut_after_a_space_of_several_bytes_and_never_inside_it() {
        let cut = |t, max| pieces(t, max).collect::<Vec<_>>();
        assert_eq!(cut("aaaa\u{a0}bbbbbb", 9), ["aaaa\u{a0}", "bbbbbb"]);
        assert_eq!(cut("aaaaa\u{3000}bbbbbb", 10), ["aaaaa\u{3000}", "bbbbbb"]);
        assert_eq!(
            cut("aaaa\u{3000}bbbbbbbbb", 10),
            ["aaaa\u{3000}bbb", "bbbbbb"],
            "a space that starts in the first half is not a cut point"
        );
        for text in ["word\u{a0}".repeat(3000), "\u{4e2d}\u{6587}\u{3000}".repeat(3000)] {
            let cut: Vec<&str> = pieces(&text, BLOCK_BYTES).collect();
            assert!(cut.len() > 1, "text longer than a block is cut");
            assert_eq!(cut.concat(), text);
        }
    }

    #[test]
    fn japanese_prose_with_indented_paragraphs_renders() {
        let text = "\u{3000}\u{4eca}\u{65e5}\u{306f}\u{96e8}\u{3002}\n".repeat(1200);
        let blocks = render_prose(&text);
        assert!(blocks.len() > 1, "prose longer than a block comes in blocks");
    }

    #[test]
    fn a_long_code_line_comes_in_parts_of_half_a_block() {
        let blocks = render_in(
            &format!("```\n{}\n```\n", "y".repeat(300)),
            &Style::default(),
            128,
        );
        let sizes: Vec<usize> = blocks.iter().map(|b| visible(&b.html).len()).collect();
        assert_eq!(sizes, [64, 64, 64, 64, 44]);
    }

    #[test]
    fn rules_are_blocks_of_their_own_at_top_level_only() {
        assert_eq!(render("a\n\n---\n\n***\n", &Style::default()).len(), 3);
        assert_eq!(
            render("- a\n\n  ***\n- b\n", &Style::default()).len(),
            1,
            "a rule in a list stays in it"
        );
    }

    #[test]
    fn a_list_under_the_block_size_stays_whole() {
        assert_eq!(render(&"- item\n".repeat(20), &Style::default()).len(), 1);
    }

    #[test]
    fn a_task_after_a_nested_plain_list_still_makes_a_task_list() {
        let html = styled("- plain\n  - nested\n- [ ] task\n");
        assert!(html.starts_with("<p") && html.contains("plain</p><ul"), "{html}");
    }

    #[test]
    fn a_paragraph_under_the_block_size_stays_whole() {
        let blocks = render(&"word ".repeat(1000), &Style::default());
        assert_eq!(blocks.len(), 1, "{} blocks", blocks.len());
    }

    fn numbers(html: &str) -> Vec<usize> {
        html.split(NUMBER)
            .skip(1)
            .map(|rest| rest.split('.').next().unwrap().parse().unwrap())
            .collect()
    }

    #[test]
    fn steps_count_on_after_code_between_them() {
        let html = plain("1. get\n\n```\ncurl\n```\n\n2. build\n\n```\nmake\n```\n\n3. run\n");
        assert_eq!(numbers(&html), [1, 2, 3], "{html}");
    }

    #[test]
    fn an_item_without_text_keeps_its_mark() {
        let html = plain("- a\n-\n- c\n");
        assert_eq!(html.matches("<li>").count(), 3, "{html}");
        let html = plain("1. a\n2.\n3. c\n");
        assert_eq!(numbers(&html), [1, 2, 3], "{html}");
    }

    #[test]
    fn a_split_numbered_list_with_gaps_has_no_empty_or_repeated_step() {
        let mut split_steps = 0;
        for size in 250..350 {
            let md = (1..=60)
                .map(|n| format!("{n}. item\n\n   more\n\n"))
                .collect::<Vec<_>>()
                .concat();
            let blocks = render_in(&md, &Style::default(), size);
            assert!(blocks.len() > 10);
            let html = html(&blocks);
            assert_eq!(numbers(&html), (1..=60).collect::<Vec<_>>());
            split_steps += html.matches(STEP_GOES_ON).count();
            for empty in ["<td></td></tr>", "\"></p>", "\"></table>"] {
                assert!(!html.contains(empty), "{size}: {empty} in {html}");
            }
            for block in &blocks {
                balanced(&block.html);
            }
            assert!(!blocks.last().unwrap().joined, "{size}");
        }
        assert!(split_steps > 0);
    }

    #[test]
    fn a_split_numbered_list_continues_its_numbers() {
        let md = (1..=300)
            .map(|n| format!("{n}. item\n"))
            .collect::<Vec<_>>()
            .concat();
        let blocks = render_in(&md, &Style::default(), 1024);
        assert!(blocks.len() > 2);
        assert_eq!(numbers(&html(&blocks)), (1..=300).collect::<Vec<_>>());
    }

    #[test]
    fn splits_never_cut_headings_cells_task_lines_or_inline_markup() {
        let long = "word ".repeat(1000);
        for md in [
            format!("# {long}"),
            format!("| a |\n|---|\n| {long} |\n"),
            format!("- [ ] {long}\n"),
            format!("**{}**", long.trim_end()),
            format!("[{long}](https://e.org)"),
            format!("- [ ] a\n\n  {long}\n\n  b\n"),
        ] {
            let blocks = render_in(&md, &Style::default(), 256);
            assert!(
                blocks.iter().any(|b| b.html.contains(long.trim_end())),
                "{md:.20} cut: {blocks:?}"
            );
            for block in &blocks {
                balanced(&block.html);
            }
        }
        let blocks = render_in(&format!("{long}\n\nnext"), &Style::default(), 256);
        assert!(blocks.len() > 4, "plain paragraph text splits");
        for block in &blocks {
            balanced(&block.html);
        }
    }

    #[test]
    fn escape_html_covers_the_dangerous_five() {
        assert_eq!(
            escape_html("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }
}
