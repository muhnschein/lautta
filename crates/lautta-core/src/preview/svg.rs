// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::num::At as _;
use std::collections::HashMap;
use std::io::Read;

pub const MAX_SVG_DEPTH: usize = 256;
pub const MAX_SVGZ_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_ENTITY_TEXT: u64 = 64 * 1024;
pub const MAX_ENTITIES: usize = 256;
pub const MAX_USE_COPIES: u64 = 100_000;

const GZIP: &[u8] = &[0x1f, 0x8b];
const XML_HEAD: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgRefusal {
    TooDeep,
    TooLarge,
    TooComplex,
}

impl SvgRefusal {
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::TooDeep => "image nested too deeply to show",
            Self::TooLarge => "image too large to show",
            Self::TooComplex => "image too complex to show",
        }
    }
}

#[must_use]
pub fn svg_refusal(bytes: &[u8]) -> Option<SvgRefusal> {
    if bytes.starts_with(GZIP) {
        let mut text = Vec::new();
        flate2::read::MultiGzDecoder::new(bytes)
            .take(MAX_SVGZ_BYTES + 1)
            .read_to_end(&mut text)
            .ok();
        if text.len() as u64 > MAX_SVGZ_BYTES {
            return Some(SvgRefusal::TooLarge);
        }
        return judge(&text).err();
    }
    if !looks_like_xml(bytes) {
        return None;
    }
    judge(bytes).err()
}

fn judge(text: &[u8]) -> Result<(), SvgRefusal> {
    entities_fit(text)?;
    let tree = Tree::of(text)?;
    tree.copies_fit()
}

fn looks_like_xml(bytes: &[u8]) -> bool {
    let head = bytes.get(..bytes.len().min(XML_HEAD)).unwrap_or_default();
    [&b"<?xml"[..], b"<svg", b"<!--", b"<!DOCTYPE"]
        .iter()
        .any(|tag| find(head, tag).is_some())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn skip_past(text: &[u8], from: usize, end: &[u8]) -> usize {
    find(text.get(from..).unwrap_or_default(), end)
        .map_or(text.len(), |at| from.saturating_add(at).saturating_add(end.len()))
}

fn tag_end(text: &[u8], from: usize) -> usize {
    end_of(text, from, b">")
}

fn end_of(text: &[u8], from: usize, ends: &[u8]) -> usize {
    let mut quote = None;
    for (i, &b) in text.get(from..).unwrap_or_default().iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if ends.contains(&b) => return from.saturating_add(i),
            _ => {}
        }
    }
    text.len()
}

#[derive(Default)]
struct Tree {
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
    uses: Vec<Option<usize>>,
}

impl Tree {
    fn of(text: &[u8]) -> Result<Self, SvgRefusal> {
        let mut tree = Self::default();
        let mut ids: HashMap<&[u8], usize> = HashMap::new();
        let mut refs: Vec<(usize, &[u8])> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut at = 0;
        while let Some(lt) = text.get(at..).unwrap_or_default().iter().position(|&b| b == b'<') {
            let start = at.saturating_add(lt).saturating_add(1);
            let rest = text.get(start..).unwrap_or_default();
            if rest.starts_with(b"!--") {
                at = skip_past(text, start.saturating_add(3), b"-->");
            } else if rest.starts_with(b"![CDATA[") {
                at = skip_past(text, start.saturating_add(8), b"]]>");
            } else if rest.starts_with(b"?") {
                at = skip_past(text, start.saturating_add(1), b"?>");
            } else if rest.starts_with(b"!") {
                at = end_of(text, start, b">[").saturating_add(1).min(text.len());
            } else if rest.starts_with(b"/") {
                open.pop();
                at = tag_end(text, start).saturating_add(1).min(text.len());
            } else {
                let end = tag_end(text, start);
                let tag = text.get(start..end).unwrap_or_default();
                let el = tree.children.len();
                tree.children.push(Vec::new());
                tree.uses.push(None);
                match open.last().and_then(|&parent| tree.children.get_mut(parent)) {
                    Some(siblings) => siblings.push(el),
                    None => tree.roots.push(el),
                }
                if let Some(id) = attr(tag, b"id") {
                    ids.entry(id).or_insert(el);
                }
                if tag_name(tag) == b"use" {
                    if let Some(target) = attr(tag, b"xlink:href").or_else(|| attr(tag, b"href")) {
                        refs.push((el, target.strip_prefix(b"#").unwrap_or(target)));
                    }
                }
                if end >= text.len() || text.at(end.saturating_sub(1)) != b'/' {
                    open.push(el);
                    if open.len() > MAX_SVG_DEPTH {
                        return Err(SvgRefusal::TooDeep);
                    }
                }
                at = end.saturating_add(1).min(text.len());
            }
        }
        for (el, target) in refs {
            tree.uses.put(el, ids.get(target).copied());
        }
        Ok(tree)
    }

    fn copies_fit(&self) -> Result<(), SvgRefusal> {
        let budget = (self.children.len() as u64).saturating_add(MAX_USE_COPIES);
        let mut state = vec![Visit::New; self.children.len()];
        let mut drawn = vec![0u64; self.children.len()];
        let mut total = 0u64;
        for &root in &self.roots {
            let mut stack = vec![(root, false)];
            while let Some((el, children_done)) = stack.pop() {
                if children_done {
                    let inner = self.children.get(el).into_iter().flatten().map(|&c| drawn.at(c));
                    let used = self.uses.at(el).map_or(0, |t| drawn.at(t));
                    let sum = inner.fold(1u64.saturating_add(used), u64::saturating_add);
                    if sum > budget {
                        return Err(SvgRefusal::TooComplex);
                    }
                    drawn.put(el, sum);
                    state.put(el, Visit::Done);
                    continue;
                }
                match state.at(el) {
                    Visit::Done => continue,
                    Visit::Open => return Err(SvgRefusal::TooComplex),
                    Visit::New => {}
                }
                state.put(el, Visit::Open);
                stack.push((el, true));
                for &next in self
                    .children
                    .get(el)
                    .into_iter()
                    .flatten()
                    .chain(self.uses.at(el).iter())
                {
                    match state.at(next) {
                        Visit::Open => return Err(SvgRefusal::TooComplex),
                        Visit::New => stack.push((next, false)),
                        Visit::Done => {}
                    }
                }
            }
            total = total.saturating_add(drawn.at(root));
            if total > budget {
                return Err(SvgRefusal::TooComplex);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Visit {
    #[default]
    New,
    Open,
    Done,
}

fn tag_name(tag: &[u8]) -> &[u8] {
    let end = tag
        .iter()
        .position(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
        .unwrap_or(tag.len());
    tag.get(..end).unwrap_or_default()
}

fn attr<'a>(tag: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let mut at = tag_name(tag).len();
    loop {
        while at < tag.len() && tag.at(at).is_ascii_whitespace() {
            at = at.saturating_add(1);
        }
        let key_end = at.saturating_add(
            tag.get(at..)
                .unwrap_or_default()
                .iter()
                .position(|&b| b == b'=' || b.is_ascii_whitespace())?,
        );
        let key = tag.get(at..key_end).unwrap_or_default();
        at = key_end;
        while at < tag.len() && (tag.at(at).is_ascii_whitespace() || tag.at(at) == b'=') {
            at = at.saturating_add(1);
        }
        let quote = *tag.get(at).filter(|q| **q == b'"' || **q == b'\'')?;
        let value_end = at.saturating_add(1).saturating_add(
            tag.get(at.saturating_add(1)..)
                .unwrap_or_default()
                .iter()
                .position(|&b| b == quote)?,
        );
        if key == name {
            return Some(tag.get(at.saturating_add(1)..value_end).unwrap_or_default());
        }
        at = value_end.saturating_add(1);
    }
}

fn entities_fit(text: &[u8]) -> Result<(), SvgRefusal> {
    let mut values: HashMap<&[u8], &[u8]> = HashMap::new();
    let mut body = 0;
    let mut at = 0;
    while let Some(found) = find(text.get(at..).unwrap_or_default(), b"<!ENTITY") {
        let mut i = at.saturating_add(found).saturating_add(b"<!ENTITY".len());
        let skip_space = |i: &mut usize| {
            while *i < text.len() && text.at(*i).is_ascii_whitespace() {
                *i = (*i).saturating_add(1);
            }
        };
        skip_space(&mut i);
        if text.get(i) == Some(&b'%') {
            return Err(SvgRefusal::TooComplex);
        }
        let name_end = text
            .get(i..)
            .unwrap_or_default()
            .iter()
            .position(u8::is_ascii_whitespace)
            .map_or(text.len(), |n| i.saturating_add(n));
        let name = text.get(i..name_end).unwrap_or_default();
        i = name_end;
        skip_space(&mut i);
        let value = match text.get(i) {
            Some(&q) if q == b'"' || q == b'\'' => {
                let end = text
                    .get(i.saturating_add(1)..)
                    .unwrap_or_default()
                    .iter()
                    .position(|&b| b == q)
                    .map_or(text.len(), |n| i.saturating_add(1).saturating_add(n));
                let value = text.get(i.saturating_add(1)..end).unwrap_or_default();
                i = end.saturating_add(1).min(text.len());
                value
            }
            _ => &[][..],
        };
        values.entry(name).or_insert(value);
        if values.len() > MAX_ENTITIES {
            return Err(SvgRefusal::TooComplex);
        }
        at = tag_end(text, i).saturating_add(1).min(text.len());
        body = at;
    }
    if values.is_empty() {
        return Ok(());
    }
    let mut sizes = HashMap::new();
    for name in values.keys() {
        expanded(name, &values, &mut sizes, 0)?;
    }
    let used = references(text.get(body..).unwrap_or_default())
        .filter_map(|name| sizes.get(name).copied())
        .fold(0u64, u64::saturating_add);
    if used > MAX_ENTITY_TEXT {
        return Err(SvgRefusal::TooComplex);
    }
    Ok(())
}

fn references(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|&b| b == b'&').skip(1).filter_map(|rest| {
        let end = rest.iter().position(|&b| b == b';')?;
        Some(rest.get(..end).unwrap_or_default())
    })
}

fn expanded<'a>(
    name: &'a [u8],
    values: &HashMap<&'a [u8], &'a [u8]>,
    sizes: &mut HashMap<&'a [u8], u64>,
    depth: usize,
) -> Result<u64, SvgRefusal> {
    if let Some(&size) = sizes.get(name) {
        return Ok(size);
    }
    let Some(&value) = values.get(name) else {
        return Ok((name.len() as u64).saturating_add(2));
    };
    if depth >= MAX_ENTITIES {
        return Err(SvgRefusal::TooComplex);
    }
    let mut size = value.split(|&b| b == b'&').next().map_or(0, <[u8]>::len) as u64;
    for rest in value.split(|&b| b == b'&').skip(1) {
        let Some(end) = rest.iter().position(|&b| b == b';') else {
            size = size.saturating_add((rest.len() as u64).saturating_add(1));
            continue;
        };
        size = size.saturating_add(expanded(
            rest.get(..end).unwrap_or_default(),
            values,
            sizes,
            depth.saturating_add(1),
        )?);
        size = size.saturating_add(rest.len().saturating_sub(end).saturating_sub(1) as u64);
        if size > MAX_ENTITY_TEXT {
            return Err(SvgRefusal::TooComplex);
        }
    }
    sizes.insert(name, size);
    Ok(size)
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use std::fmt::Write as _;
    use std::io::Write;

    fn nested(depth: usize) -> Vec<u8> {
        let mut svg = String::from(
            r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">"#,
        );
        svg.push_str(&"<g>".repeat(depth - 1));
        svg.push_str(r#"<rect width="8" height="8" fill="red"/>"#);
        svg.push_str(&"</g>".repeat(depth - 1));
        svg.push_str("</svg>");
        svg.into_bytes()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn svgs_nested_up_to_the_limit_pass_and_one_level_more_is_refused() {
        assert_eq!(svg_refusal(&nested(MAX_SVG_DEPTH)), None);
        assert_eq!(svg_refusal(&nested(MAX_SVG_DEPTH + 1)), Some(SvgRefusal::TooDeep));
        assert_eq!(svg_refusal(&nested(100_000)), Some(SvgRefusal::TooDeep));
    }

    #[test]
    fn empty_elements_comments_cdata_declarations_and_quotes_add_no_depth() {
        let mut svg = String::from(r#"<!DOCTYPE svg [ <!ENTITY a "<g>"> ]><svg>"#);
        for _ in 0..MAX_SVG_DEPTH * 2 {
            svg.push_str(
                r#"<path d="M0 0"/><!-- a > <g> --><![CDATA[ a > <g> ]]><?pi <g>?><text x="a>b" y='<g>'>t</text>"#,
            );
        }
        svg.push_str("</svg>");
        assert_eq!(svg_refusal(svg.as_bytes()), None);
    }

    #[test]
    fn markup_right_before_the_end_of_a_comment_cdata_or_instruction_adds_no_depth() {
        let flat = r"<!--<g>--><![CDATA[<g>]]><?pi <g>?>".repeat(MAX_SVG_DEPTH * 2);
        let svg = format!("<svg>{flat}</svg>");
        assert_eq!(svg_refusal(svg.as_bytes()), None);
    }

    #[test]
    fn the_question_mark_opening_an_instruction_does_not_also_close_it() {
        let deep = "<g>".repeat(MAX_SVG_DEPTH + 1);
        let svg = format!("<svg><?> <!-- ?>{deep}");
        assert_eq!(svg_refusal(svg.as_bytes()), Some(SvgRefusal::TooDeep));
    }

    #[test]
    fn a_deep_svgz_is_refused_and_a_flat_one_passes() {
        assert_eq!(
            svg_refusal(&gzip(&nested(MAX_SVG_DEPTH + 1))),
            Some(SvgRefusal::TooDeep)
        );
        assert_eq!(svg_refusal(&gzip(&nested(8))), None);
    }

    #[test]
    fn a_cut_svgz_is_judged_by_what_it_holds() {
        let deep = gzip(&nested(MAX_SVG_DEPTH * 4));
        assert_eq!(svg_refusal(&deep[..deep.len() / 2]), Some(SvgRefusal::TooDeep));
    }

    #[test]
    fn an_svgz_inflating_past_its_cap_is_refused() {
        let spaces = vec![b' '; usize::try_from(MAX_SVGZ_BYTES).unwrap() + 1];
        assert_eq!(svg_refusal(&gzip(&spaces)), Some(SvgRefusal::TooLarge));
        assert_eq!(SvgRefusal::TooLarge.message(), "image too large to show");
    }

    #[test]
    fn an_svgz_inflating_to_thirty_one_mib_passes() {
        let mut svg = b"<svg>".to_vec();
        svg.resize(31 * 1024 * 1024, b' ');
        svg.extend_from_slice(b"</svg>");
        assert_eq!(svg_refusal(&gzip(&svg)), None);
    }

    #[test]
    fn other_images_and_text_are_not_judged_as_svgs() {
        let deep = "<g>".repeat(MAX_SVG_DEPTH + 1);
        for head in [&b"\x89PNG\r\n\x1a\n"[..], b"GIF89a", b"plain text "] {
            let mut bytes = head.to_vec();
            bytes.extend(deep.as_bytes());
            assert_eq!(svg_refusal(&bytes), None, "{head:?}");
        }
        assert_eq!(svg_refusal(b""), None);
    }

    #[test]
    fn an_svg_whose_root_starts_late_is_still_checked() {
        let mut svg = format!("{}<svg>", " ".repeat(XML_HEAD - 5)).into_bytes();
        svg.extend("<g>".repeat(MAX_SVG_DEPTH + 1).as_bytes());
        assert_eq!(svg_refusal(&svg), Some(SvgRefusal::TooDeep));
    }

    fn laughs(levels: usize) -> Vec<u8> {
        let mut svg = String::from("<?xml version=\"1.0\"?>\n<!DOCTYPE svg [\n<!ENTITY l0 \"lol\">\n");
        for n in 1..=levels {
            writeln!(svg, "<!ENTITY l{n} \"{}\">", format!("&l{};", n - 1).repeat(10)).ok();
        }
        write!(svg,
            "]>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\"><text y=\"20\">&l{levels};</text></svg>"
        ).ok();
        svg.into_bytes()
    }

    fn use_bomb(levels: usize, fan: usize) -> Vec<u8> {
        let mut svg = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="9" height="9"><defs><circle id="l0" r="1"/>"#,
        );
        for n in 1..=levels {
            write!(svg, "<g id=\"l{n}\">").ok();
            for _ in 0..fan {
                write!(svg, "<use xlink:href=\"#l{}\"/>", n - 1).ok();
            }
            svg.push_str("</g>");
        }
        write!(svg, "</defs><use href='#l{levels}'/></svg>").ok();
        svg.into_bytes()
    }

    #[test]
    fn billion_laughs_is_refused_and_so_is_its_svgz() {
        assert_eq!(svg_refusal(&laughs(9)), Some(SvgRefusal::TooComplex));
        assert_eq!(svg_refusal(&gzip(&laughs(9))), Some(SvgRefusal::TooComplex));
        assert_eq!(SvgRefusal::TooComplex.message(), "image too complex to show");
    }

    #[test]
    fn entities_expanding_up_to_the_cap_pass_and_past_it_are_refused() {
        let doc = |uses: usize| {
            format!(
                "<!DOCTYPE svg [ <!ENTITY k '{}'> ]><svg>{}</svg>",
                "x".repeat(1024),
                "<text>&k;</text>".repeat(uses)
            )
            .into_bytes()
        };
        assert_eq!(svg_refusal(&doc(64)), None);
        assert_eq!(svg_refusal(&doc(65)), Some(SvgRefusal::TooComplex));
    }

    #[test]
    fn an_entity_past_the_cap_is_refused_even_when_unused() {
        assert_eq!(svg_refusal(&laughs(6)), Some(SvgRefusal::TooComplex));
        let mut unused = laughs(4);
        let at = unused.windows(4).position(|w| w == b"&l4;").unwrap();
        unused.splice(at..at + 4, b"x".iter().copied());
        assert_eq!(svg_refusal(&unused), None, "10^4 * 3 bytes fit");
        let mut big = laughs(5);
        let at = big.windows(4).position(|w| w == b"&l5;").unwrap();
        big.splice(at..at + 4, b"x".iter().copied());
        assert_eq!(svg_refusal(&big), Some(SvgRefusal::TooComplex), "10^5 * 3 bytes");
    }

    #[test]
    fn illustrator_style_namespace_entities_pass() {
        let svg = br#"<?xml version="1.0"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [
	<!ENTITY ns_svg "http://www.w3.org/2000/svg">
	<!ENTITY ns_xlink "http://www.w3.org/1999/xlink">
	<!ENTITY ext SYSTEM "outside.xml">
]>
<svg xmlns="&ns_svg;" xmlns:xlink="&ns_xlink;" width="8" height="8"><text>&amp; &#38; &lt; &unknown; &ext;</text></svg>"#;
        assert_eq!(svg_refusal(svg), None);
    }

    #[test]
    fn entities_that_refer_to_themselves_or_parameter_entities_are_refused() {
        let cycle = br#"<!DOCTYPE svg [ <!ENTITY a "&b;"> <!ENTITY b "x&a;"> ]><svg>&a;</svg>"#;
        assert_eq!(svg_refusal(cycle), Some(SvgRefusal::TooComplex));
        let param = br#"<!DOCTYPE svg [ <!ENTITY % p "x"> ]><svg/>"#;
        assert_eq!(svg_refusal(param), Some(SvgRefusal::TooComplex));
    }

    #[test]
    fn more_entities_than_the_cap_are_refused() {
        let doc = |n: usize| {
            let decls: String = (0..n)
                .map(|i| format!("<!ENTITY e{i} 'x'>"))
                .collect::<Vec<_>>()
                .concat();
            format!("<!DOCTYPE svg [ {decls} ]><svg/>").into_bytes()
        };
        assert_eq!(svg_refusal(&doc(MAX_ENTITIES)), None);
        assert_eq!(svg_refusal(&doc(MAX_ENTITIES + 1)), Some(SvgRefusal::TooComplex));
    }

    #[test]
    fn a_long_chain_of_entities_is_refused_before_it_runs_out_of_stack() {
        let mut svg = String::from("<!DOCTYPE svg [ <!ENTITY e0 'x'>");
        for i in 1..MAX_ENTITIES {
            write!(svg, "<!ENTITY e{i} '&e{};'>", i - 1).ok();
        }
        write!(svg, " ]><svg>&e{};</svg>", MAX_ENTITIES - 1).ok();
        assert_eq!(
            svg_refusal(svg.as_bytes()),
            None,
            "{} links deep",
            MAX_ENTITIES - 1
        );
    }

    #[test]
    fn a_use_bomb_is_refused_and_so_is_its_svgz() {
        assert_eq!(svg_refusal(&use_bomb(9, 10)), Some(SvgRefusal::TooComplex));
        assert_eq!(svg_refusal(&gzip(&use_bomb(9, 10))), Some(SvgRefusal::TooComplex));
    }

    #[test]
    fn uses_copying_up_to_the_budget_pass_and_one_more_is_refused() {
        let doc = |copies: u64| {
            let mut svg = String::from(r#"<svg><defs><g id="one"><circle r="1"/></g></defs>"#);
            for _ in 0..copies / 2 {
                svg.push_str(r##"<use href="#one"/>"##);
            }
            svg.push_str("</svg>");
            svg.into_bytes()
        };
        assert_eq!(svg_refusal(&doc(MAX_USE_COPIES)), None);
        assert_eq!(
            svg_refusal(&doc(MAX_USE_COPIES + 2)),
            Some(SvgRefusal::TooComplex)
        );
    }

    #[test]
    fn a_small_use_graph_and_a_use_of_a_later_or_missing_element_pass() {
        assert_eq!(svg_refusal(&use_bomb(3, 10)), None);
        let svg = br##"<svg><use xlink:href="#later"/><use href="#nowhere"/><use/><g id="later"><rect id='x'/></g></svg>"##;
        assert_eq!(svg_refusal(svg), None);
    }

    #[test]
    fn a_use_that_draws_its_own_ancestor_is_refused() {
        let svg = br##"<svg><g id="a"><g><use href="#a"/></g></g></svg>"##;
        assert_eq!(svg_refusal(svg), Some(SvgRefusal::TooComplex));
        let pair = br##"<svg><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g></svg>"##;
        assert_eq!(svg_refusal(pair), Some(SvgRefusal::TooComplex));
        let own = br##"<svg><use id="u" href="#u"/></svg>"##;
        assert_eq!(svg_refusal(own), Some(SvgRefusal::TooComplex));
    }

    #[test]
    fn many_plain_elements_need_no_uses_budget() {
        let mut svg = String::from("<svg>");
        svg.push_str(&r#"<rect width="1" height="1"/>"#.repeat(usize::try_from(MAX_USE_COPIES).unwrap() * 2));
        svg.push_str("</svg>");
        assert_eq!(svg_refusal(svg.as_bytes()), None);
    }

    #[test]
    fn attributes_are_read_by_exact_name_and_either_quote() {
        let tag = br##"use data-id="no" xlink:href='#t' id = "me" href="#h""##;
        assert_eq!(attr(tag, b"id"), Some(&b"me"[..]));
        assert_eq!(attr(tag, b"href"), Some(&b"#h"[..]));
        assert_eq!(attr(tag, b"xlink:href"), Some(&b"#t"[..]));
        assert_eq!(attr(tag, b"x"), None);
        assert_eq!(attr(b"use broken=\"open", b"broken"), None);
        assert_eq!(tag_name(b"use/"), b"use");
        assert_eq!(tag_name(b"g\tid='a'"), b"g");
    }

    #[test]
    fn markup_inside_a_comment_or_cdata_right_after_its_opening_adds_nothing() {
        let deep = "<g>".repeat(MAX_SVG_DEPTH + 1);
        let comment = format!("<svg><!-->{deep}--></svg>");
        assert_eq!(svg_refusal(comment.as_bytes()), None);
        let cdata = format!("<svg>]]><![CDATA[{deep}]]></svg>");
        assert_eq!(svg_refusal(cdata.as_bytes()), None);
    }

    fn hidden_behind(quoted: &str, body: &str) -> Vec<u8> {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\">{quoted}{body}{}</svg>",
            quoted.replace('a', "b")
        )
        .into_bytes()
    }

    #[test]
    fn a_quote_in_a_processing_instruction_hides_no_nesting_or_uses() {
        let deep = "<g>".repeat(MAX_SVG_DEPTH + 1) + &"</g>".repeat(MAX_SVG_DEPTH + 1);
        for quote in ["'", "\""] {
            let pi = format!("<?a {quote}?>");
            assert_eq!(
                svg_refusal(&hidden_behind(&pi, &deep)),
                Some(SvgRefusal::TooDeep),
                "{pi}"
            );
        }
        let bomb = String::from_utf8(use_bomb(9, 10)).unwrap();
        let inner = bomb
            .get(bomb.find('>').unwrap() + 1..bomb.rfind("</svg>").unwrap())
            .unwrap();
        assert_eq!(
            svg_refusal(&hidden_behind("<?a '?>", inner)),
            Some(SvgRefusal::TooComplex)
        );
    }

    #[test]
    fn a_quote_in_a_comment_or_instruction_of_a_doctype_hides_no_nesting() {
        let deep = "<g>".repeat(MAX_SVG_DEPTH + 1);
        for subset in ["<!-- don't -->", "<?a don't?>", "<!ENTITY x \"]>'\">"] {
            let svg = format!("<!DOCTYPE svg [ {subset} ]><svg>{deep}</svg>");
            assert_eq!(svg_refusal(svg.as_bytes()), Some(SvgRefusal::TooDeep), "{subset}");
        }
    }

    #[test]
    fn an_external_entity_counts_as_empty_however_often_it_is_used() {
        let svg = format!(
            "<!DOCTYPE svg [ <!ENTITY ext PUBLIC \"-//x\" \"a.xml\"> ]><svg>{}</svg>",
            "<text>&ext;</text>".repeat(1000)
        );
        assert_eq!(svg_refusal(svg.as_bytes()), None);
    }

    #[test]
    fn a_bare_ampersand_in_an_entity_counts_as_text_up_to_the_cap() {
        let svg = |uses: usize| {
            format!(
                "<!DOCTYPE svg [ <!ENTITY a \"a&bcd\"> ]><svg><text>{}</text></svg>",
                "&a;".repeat(uses)
            )
        };
        let fits = (MAX_ENTITY_TEXT / 5) as usize;
        assert_eq!(svg_refusal(svg(fits).as_bytes()), None);
        assert_eq!(
            svg_refusal(svg(fits + 1).as_bytes()),
            Some(SvgRefusal::TooComplex)
        );
    }

    #[test]
    fn an_unknown_entity_counts_as_its_own_reference_text() {
        let svg = |refs: usize| {
            format!(
                "<!DOCTYPE svg [ <!ENTITY a \"{}\"> ]><svg><text>&a;</text></svg>",
                "&abc;".repeat(refs)
            )
        };
        let fits = (MAX_ENTITY_TEXT / 5) as usize;
        assert_eq!(svg_refusal(svg(fits).as_bytes()), None);
        assert_eq!(
            svg_refusal(svg(fits + 1).as_bytes()),
            Some(SvgRefusal::TooComplex)
        );
    }

    #[test]
    fn text_after_each_reference_in_an_entity_counts_once() {
        let svg = |pieces: usize| {
            format!(
                "<!DOCTYPE svg [ <!ENTITY b ''> <!ENTITY a \"{}\"> ]><svg><text>&a;</text></svg>",
                "&b;xxxxxxxxx".repeat(pieces)
            )
        };
        let fits = (MAX_ENTITY_TEXT / 9) as usize;
        assert_eq!(svg_refusal(svg(fits).as_bytes()), None);
        assert_eq!(
            svg_refusal(svg(fits + 1).as_bytes()),
            Some(SvgRefusal::TooComplex)
        );
    }
}
