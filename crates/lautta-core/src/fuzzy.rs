// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::num::At as _;
use crate::num::Num as _;
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use unicode_normalization::char::{decompose_canonical, is_combining_mark};

pub struct Scratch {
    matcher: Matcher,
    chars: Vec<char>,
    origin: Vec<u32>,
    marks: Vec<u32>,
}

crate::opaque_debug!(Scratch);

impl Default for Scratch {
    fn default() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
            chars: Vec::new(),
            origin: Vec::new(),
            marks: Vec::new(),
        }
    }
}

fn plain(c: char, mut push: impl FnMut(char)) {
    if c.is_ascii() || ('\u{ac00}'..='\u{d7a3}').contains(&c) {
        push(c);
    } else {
        decompose_canonical(c, |d| {
            if !is_combining_mark(d) {
                push(d);
            }
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fuzzy,
    Exact,
    Boundary,
    Prefix,
    Suffix,
    Equal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    kind: Kind,
    inverse: bool,
    case_sensitive: bool,
    typed: String,
    text: String,
    atom: Atom,
    piece: Option<Atom>,
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut hay = hay.chars();
    needle.chars().all(|n| hay.any(|h| h == n))
}

impl Term {
    fn new(kind: Kind, inverse: bool, case_sensitive: bool, raw: &str) -> Option<Self> {
        let mut text = String::new();
        for c in raw.chars() {
            if case_sensitive {
                plain(c, |d| text.push(d));
            } else {
                c.to_lowercase().for_each(|low| plain(low, |d| text.push(d)));
            }
        }
        if text.is_empty() {
            return None;
        }
        let atom_kind = match kind {
            Kind::Fuzzy => AtomKind::Fuzzy,
            Kind::Exact => AtomKind::Substring,
            Kind::Prefix => AtomKind::Prefix,
            Kind::Suffix => AtomKind::Postfix,
            Kind::Boundary | Kind::Equal => AtomKind::Exact,
        };
        let case = if case_sensitive {
            CaseMatching::Respect
        } else {
            CaseMatching::Ignore
        };
        let atom = Atom::new(&text, case, Normalization::Never, atom_kind, false);
        let piece = (kind == Kind::Fuzzy)
            .then(|| Atom::new(&text, case, Normalization::Never, AtomKind::Substring, false));
        Some(Self {
            kind,
            inverse,
            case_sensitive,
            typed: raw.to_owned(),
            text,
            atom,
            piece,
        })
    }

    fn from_token(token: &str, case_sensitive: bool) -> Option<Self> {
        let mut text = token;
        let mut kind = Kind::Fuzzy;
        let inverse = text.starts_with('!');
        if inverse {
            kind = Kind::Exact;
            text = text.get(1..).unwrap_or_default();
        }
        if text != "$" && text.ends_with('$') {
            kind = Kind::Suffix;
            text = text.get(..text.len().saturating_sub(1)).unwrap_or_default();
        }
        if text.len() > 2 && text.starts_with('\'') && text.ends_with('\'') {
            kind = Kind::Boundary;
            text = text.get(1..text.len().saturating_sub(1)).unwrap_or_default();
        } else if let Some(rest) = text.strip_prefix('\'') {
            kind = if inverse { Kind::Fuzzy } else { Kind::Exact };
            text = rest;
        } else if let Some(rest) = text.strip_prefix('^') {
            kind = if kind == Kind::Suffix {
                Kind::Equal
            } else {
                Kind::Prefix
            };
            text = rest;
        }
        Self::new(kind, inverse, case_sensitive, text)
    }

    fn find(&self, hay: Utf32Str<'_>, matcher: &mut Matcher, marks: Option<&mut Vec<u32>>) -> Option<u32> {
        if self.kind == Kind::Boundary {
            return self.find_bounded(hay, matcher, marks);
        }
        let score = match marks {
            Some(marks) => {
                let kept = marks.len();
                let score = match &self.piece {
                    Some(piece) if piece.indices(hay, matcher, marks).is_some() => {
                        self.atom.score(hay, matcher)
                    }
                    _ => self.atom.indices(hay, matcher, marks),
                };
                if score.is_none() {
                    marks.truncate(kept);
                }
                score
            }
            None => self.atom.score(hay, matcher),
        };
        score.map(u32::from)
    }

    fn find_bounded(
        &self,
        hay: Utf32Str<'_>,
        matcher: &mut Matcher,
        marks: Option<&mut Vec<u32>>,
    ) -> Option<u32> {
        let (width, len) = (self.atom.needle_text().len(), hay.len());
        let in_word = |at: usize| hay.get(at.to_u32()).is_alphanumeric();
        for start in 0..=len.checked_sub(width)? {
            let end = start.saturating_add(width);
            if (start > 0 && in_word(start.saturating_sub(1))) || (end < len && in_word(end)) {
                continue;
            }
            if let Some(score) = self.atom.score(hay.slice(start..end), matcher) {
                if let Some(marks) = marks {
                    marks.extend(start.to_u32()..end.to_u32());
                }
                return Some(u32::from(score));
            }
        }
        None
    }

    fn within(&self, wider: &Self) -> bool {
        if wider.case_sensitive && !self.case_sensitive {
            return false;
        }
        let text = if wider.case_sensitive {
            self.text.clone()
        } else {
            self.text.to_lowercase()
        };
        match wider.kind {
            Kind::Fuzzy => is_subsequence(&wider.text, &text),
            Kind::Exact => self.kind != Kind::Fuzzy && text.contains(&wider.text),
            Kind::Boundary => matches!(self.kind, Kind::Boundary | Kind::Equal) && text == wider.text,
            Kind::Prefix => matches!(self.kind, Kind::Prefix | Kind::Equal) && text.starts_with(&wider.text),
            Kind::Suffix => matches!(self.kind, Kind::Suffix | Kind::Equal) && text.ends_with(&wider.text),
            Kind::Equal => self.kind == Kind::Equal && text == wider.text,
        }
    }

    fn implies(&self, other: &Self) -> bool {
        match (self.inverse, other.inverse) {
            (false, false) => self.within(other),
            (true, true) => other.within(self),
            _ => false,
        }
    }
}

fn set_score(
    set: &[Term],
    hay: Utf32Str<'_>,
    matcher: &mut Matcher,
    mut marks: Option<&mut Vec<u32>>,
) -> Option<u32> {
    let mut passed = None;
    for term in set {
        if term.inverse {
            if term.find(hay, matcher, None).is_none() {
                passed = Some(0);
            }
        } else if let Some(score) = term.find(hay, matcher, marks.as_deref_mut()) {
            return Some(score);
        }
    }
    passed
}

pub(crate) fn utf16_ranges(name: &str, marked: &[u32]) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut marked = marked.iter().copied().peekable();
    let mut at = 0u32;
    for (index, c) in name.chars().enumerate() {
        let width = c.len_utf16().to_u32();
        let hit = marked.next_if_eq(&index.to_u32()).is_some();
        match ranges.last_mut() {
            Some((start, len)) if (*start).saturating_add(*len) == at && (hit || is_combining_mark(c)) => {
                *len = (*len).saturating_add(width);
            }
            _ if hit => ranges.push((at, width)),
            _ => {}
        }
        at = at.saturating_add(width);
    }
    ranges
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub score: u32,
    pub ranges: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pattern {
    sets: Vec<Vec<Term>>,
}

impl Pattern {
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let escaped = text.replace("\\ ", "\t");
        let mut sets = Vec::new();
        let mut set: Vec<Term> = Vec::new();
        let mut starts_set = false;
        let mut after_bar = false;
        for token in escaped.split(' ').filter(|t| !t.is_empty()) {
            let token = token.replace('\t', " ");
            if !set.is_empty() && !after_bar && token == "|" {
                starts_set = false;
                after_bar = true;
                continue;
            }
            after_bar = false;
            let Some(term) = Term::from_token(&token, token != token.to_lowercase()) else {
                continue;
            };
            if starts_set {
                sets.push(std::mem::take(&mut set));
            }
            set.push(term);
            starts_set = true;
        }
        if !set.is_empty() {
            sets.push(set);
        }
        Self { sets }
    }

    #[must_use]
    pub fn literal(text: &str) -> Self {
        Self {
            sets: Term::new(Kind::Exact, false, false, text)
                .map(|term| vec![term])
                .into_iter()
                .collect(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    pub fn score(&self, name: &[u8], scratch: &mut Scratch) -> Option<u32> {
        let Scratch { matcher, chars, .. } = scratch;
        let hay = if name.is_ascii() {
            Utf32Str::Ascii(name)
        } else {
            chars.clear();
            String::from_utf8_lossy(name)
                .chars()
                .for_each(|c| plain(c, |d| chars.push(d)));
            Utf32Str::Unicode(chars)
        };
        self.sets.iter().try_fold(0u32, |sum, set| {
            Some(sum.saturating_add(set_score(set, hay, matcher, None)?))
        })
    }

    pub fn locate(&self, name: &str, scratch: &mut Scratch) -> Option<Located> {
        let Scratch {
            matcher,
            chars,
            origin,
            marks,
        } = scratch;
        marks.clear();
        let hay = if name.is_ascii() {
            Utf32Str::Ascii(name.as_bytes())
        } else {
            chars.clear();
            origin.clear();
            for (index, c) in name.chars().enumerate() {
                plain(c, |d| {
                    chars.push(d);
                    origin.push(index.to_u32());
                });
            }
            Utf32Str::Unicode(chars)
        };
        let mut score = 0u32;
        for set in &self.sets {
            score = score.saturating_add(set_score(set, hay, matcher, Some(marks))?);
        }
        if !name.is_ascii() {
            for m in marks.iter_mut() {
                *m = origin.at(*m as usize);
            }
        }
        marks.sort_unstable();
        marks.dedup();
        Some(Located {
            score,
            ranges: utf16_ranges(name, marks),
        })
    }

    #[must_use]
    pub fn narrows(&self, prior: &Self) -> bool {
        prior.sets.iter().all(|wide| {
            self.sets.iter().any(|set| {
                set.iter()
                    .all(|term| wide.iter().any(|other| term.implies(other)))
            })
        })
    }

    fn required(&self) -> impl Iterator<Item = &Term> {
        self.sets.iter().filter_map(|set| match set.as_slice() {
            [term] if !term.inverse => Some(term),
            _ => None,
        })
    }

    #[must_use]
    pub fn literal_part(&self) -> &str {
        self.required()
            .filter(|term| term.kind != Kind::Fuzzy)
            .map(|term| term.text.as_str())
            .max_by_key(|text| text.chars().count())
            .unwrap_or("")
    }

    #[must_use]
    pub fn longest_word(&self) -> &str {
        self.required()
            .map(|term| term.typed.as_str())
            .max_by_key(|typed| typed.chars().count())
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, name: &str) -> Option<u32> {
        Pattern::parse(query).score(name.as_bytes(), &mut Scratch::default())
    }

    fn hit(query: &str, name: &str) -> bool {
        score(query, name).is_some()
    }

    fn ranges(query: &str, name: &str) -> Vec<(u32, u32)> {
        Pattern::parse(query)
            .locate(name, &mut Scratch::default())
            .map(|found| found.ranges)
            .unwrap_or_default()
    }

    fn shape(query: &str) -> Vec<Vec<(Kind, bool, bool, String)>> {
        Pattern::parse(query)
            .sets
            .iter()
            .map(|set| {
                set.iter()
                    .map(|t| (t.kind, t.inverse, t.case_sensitive, t.text.clone()))
                    .collect()
            })
            .collect()
    }

    fn one(kind: Kind, inverse: bool, text: &str) -> Vec<Vec<(Kind, bool, bool, String)>> {
        vec![vec![(kind, inverse, false, text.to_owned())]]
    }

    #[test]
    fn each_prefix_and_suffix_sign_picks_its_kind_of_term() {
        assert_eq!(shape("abc"), one(Kind::Fuzzy, false, "abc"));
        assert_eq!(shape("'abc"), one(Kind::Exact, false, "abc"));
        assert_eq!(shape("'abc'"), one(Kind::Boundary, false, "abc"));
        assert_eq!(shape("^abc"), one(Kind::Prefix, false, "abc"));
        assert_eq!(shape("abc$"), one(Kind::Suffix, false, "abc"));
        assert_eq!(shape("^abc$"), one(Kind::Equal, false, "abc"));
        assert_eq!(shape("!abc"), one(Kind::Exact, true, "abc"));
        assert_eq!(shape("!'abc"), one(Kind::Fuzzy, true, "abc"));
        assert_eq!(shape("!'abc'"), one(Kind::Boundary, true, "abc"));
        assert_eq!(shape("!^abc"), one(Kind::Prefix, true, "abc"));
        assert_eq!(shape("!abc$"), one(Kind::Suffix, true, "abc"));
        assert_eq!(shape("!^abc$"), one(Kind::Equal, true, "abc"));
        assert_eq!(shape("'abc$"), one(Kind::Exact, false, "abc"));
        assert_eq!(shape("$"), one(Kind::Fuzzy, false, "$"));
        assert_eq!(shape("a$"), one(Kind::Suffix, false, "a"));
        assert_eq!(shape("''"), one(Kind::Exact, false, "'"));
        assert_eq!(shape("'a'"), one(Kind::Boundary, false, "a"));
    }

    #[test]
    fn signs_with_no_text_after_them_are_no_term() {
        for bare in ["", "   ", "!", "'", "^", "!'", "!^", "^$", "!^$", "' ^ !"] {
            assert!(Pattern::parse(bare).is_empty(), "{bare:?}");
        }
        assert!(!Pattern::parse("a").is_empty());
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn spaces_split_terms_and_bars_join_alternatives() {
        let term = |text: &str| (Kind::Fuzzy, false, false, text.to_owned());
        assert_eq!(shape("a  b"), vec![vec![term("a")], vec![term("b")]]);
        assert_eq!(
            shape("a | b c"),
            vec![vec![term("a"), term("b")], vec![term("c")]]
        );
        assert_eq!(shape("a | b | c"), vec![vec![term("a"), term("b"), term("c")]]);
        assert_eq!(shape("| a"), vec![vec![term("|")], vec![term("a")]]);
        assert_eq!(
            shape("a | | b"),
            vec![vec![term("a"), term("|")], vec![term("b")]]
        );
        assert_eq!(shape("a |"), vec![vec![term("a")]]);
        assert_eq!(shape("a|b"), vec![vec![term("a|b")]]);
        assert_eq!(shape("a\\ b c"), vec![vec![term("a b")], vec![term("c")]]);
        assert_eq!(shape("a ! | b"), vec![vec![term("a"), term("b")]]);
    }

    #[test]
    fn a_capital_letter_makes_only_its_own_term_case_sensitive() {
        assert_eq!(
            shape("Abc def"),
            vec![
                vec![(Kind::Fuzzy, false, true, "Abc".to_owned())],
                vec![(Kind::Fuzzy, false, false, "def".to_owned())]
            ]
        );
        assert!(hit("report", "Annual REPORT.pdf"));
        assert!(hit("Report", "Annual Report.pdf"));
        assert!(!hit("Report", "annual report.pdf"));
        assert!(!hit("REPORT", "Annual Report.pdf"));
        assert!(hit("Report annual", "ANNUAL Report.pdf"));
        assert!(!hit("^Report", "report.pdf"));
        assert!(hit("!Report", "report.pdf"));
        assert!(!hit("!report", "Report.pdf"));
        assert!(hit("ÄITI", "ÄITI.txt"));
        assert!(!hit("Äiti", "äiti.txt"));
    }

    #[test]
    fn every_term_must_match_in_any_order() {
        assert!(hit("annual report", "Annual - Report 2025.pdf"));
        assert!(hit("report annual", "Annual - Report 2025.pdf"));
        assert!(hit("2025 annual pdf", "Annual - Report 2025.pdf"));
        assert!(!hit("annual report 2024", "Annual - Report 2025.pdf"));
        assert!(hit("anrep", "Annual - Report 2025.pdf"));
        assert!(!hit("repan", "Annual - Report 2025.pdf"));
        assert!(hit("rep an", "Annual - Report 2025.pdf"));
    }

    #[test]
    fn one_alternative_of_a_set_is_enough() {
        let query = "^core go$ | rb$ | py$";
        assert!(hit(query, "core.go"));
        assert!(hit(query, "core_ext.rb"));
        assert!(hit(query, "core.py"));
        assert!(!hit(query, "core.rs"));
        assert!(!hit(query, "score.go"));
        assert!(hit("!draft | final", "draft final.txt"));
        assert!(hit("!draft | final", "notes.txt"));
        assert!(!hit("!draft | final", "draft.txt"));
        assert_eq!(score("zzz | report", "report"), score("report", "report"));
        assert_eq!(score("report | zzz", "report"), score("report", "report"));
        assert_eq!(score("!zzz | report", "report"), score("report", "report"));
        assert_eq!(score("!zzz | qqq", "report"), Some(0));
        assert_eq!(score("re | report", "report"), score("re", "report"));
    }

    #[test]
    fn each_kind_of_term_matches_only_its_place_in_the_name() {
        let name = "my_report-final draft.pdf";
        assert!(hit("mrfd", name));
        assert!(hit("'report", name) && !hit("'reportfinal", name) && !hit("'rprt", name));
        assert!(hit("'report'", name) && hit("'final'", name) && hit("'my'", name) && hit("'pdf'", name));
        assert!(!hit("'repor'", name) && !hit("'eport'", name) && !hit("'fina'", name));
        assert!(hit("'report-final'", name));
        assert!(hit("^my_rep", name) && !hit("^report", name) && !hit("^mr", name));
        assert!(hit("pdf$", name) && !hit("draft$", name) && !hit("df$", "pdf.txt"));
        assert!(hit("^my_report-final\\ draft.pdf$", name));
        assert!(!hit("^my$", name) && !hit("^pdf$", name) && hit("^pdf$", "PDF"));
        assert!(hit("!notes", name) && !hit("!report", name) && hit("!rprt", name));
        assert!(!hit("!'rprt", name) && hit("!'xyz", name));
        assert!(!hit("!^my", name) && hit("!^report", name));
        assert!(!hit("!pdf$", name) && hit("!draft$", name));
        assert!(hit("!'repor'", name) && !hit("!'report'", name));
        assert!(!hit("'longer than the name itself'", "short"));
        assert!(hit("'a'", "a") && hit("'a'", "b a c") && !hit("'a'", "bac"));
        assert!(hit("'b'", "a_b.c") && hit("'2025'", "x(2025)") && !hit("'202'", "x(2025)"));
    }

    #[test]
    fn accents_do_not_matter_on_either_side() {
        assert!(hit("cafe", "Café.txt"));
        assert!(hit("café", "cafe.txt"));
        assert!(hit("'café'", "CAFE menu.txt"));
        assert!(hit("cafe", "Cafe\u{301}.txt"));
        assert!(hit("aiti", "Äiti ja isä.txt"));
        assert!(hit("ÄITI", "ÄITI.txt") && hit("AITI", "ÄITI.txt") && !hit("AITI", "äiti.txt"));
        assert!(hit("strasse", "STRASSE.txt"));
        assert!(hit("^istanbul", "İstanbul.jpg"));
        assert!(hit("'한글", "한글 문서.txt"));
        assert!(!hit("'하", "한글 문서.txt"));
        assert!(hit("привет", "Привет мир.txt"));
        assert!(hit("'й", "й.txt") && hit("'и", "й.txt"));
    }

    #[test]
    fn names_that_are_not_utf8_are_matched_on_what_can_be_read() {
        let mut scratch = Scratch::default();
        let pattern = Pattern::parse("report");
        assert!(pattern.score(b"re\xffport.pdf", &mut scratch).is_some());
        assert!(pattern.score(b"\xff\xfe", &mut scratch).is_none());
        assert_eq!(Pattern::parse("").score(b"\xff\xfe", &mut scratch), Some(0));
    }

    #[test]
    fn a_better_place_for_the_match_scores_higher() {
        let ranked = [
            "report.pdf",
            "annual report.pdf",
            "r e p o r t.pdf",
            "annualReport.pdf",
            "myreport.pdf",
        ];
        let scores: Vec<u32> = ranked.iter().map(|name| score("report", name).unwrap()).collect();
        assert!(scores.windows(2).all(|pair| pair[0] > pair[1]), "{scores:?}");
        for same in [
            "annual_report.pdf",
            "annual-report.pdf",
            "annual.report.pdf",
            "Annual (Report).pdf",
        ] {
            assert_eq!(
                score("report", same),
                score("report", "annual report.pdf"),
                "{same}"
            );
        }
        for same in ["report", "Report final.pdf", "REPORT"] {
            assert_eq!(score("report", same), score("report", "report.pdf"), "{same}");
        }
        assert!(score("annual report", "report annual") > score("annual report", "annualreport"));
        assert_eq!(
            score("annual report", "Annual - Report 2025.pdf"),
            Some(score("annual", "annual x").unwrap() + score("report", "x report").unwrap())
        );
        assert!(score("'port'", "a port") > score("'port", "a port"));
        assert!(score("'port", "a port") > score("'port", "report"));
        assert_eq!(score("!x report", "report"), score("report", "report"));
    }

    #[test]
    fn score_and_locate_agree_on_every_name() {
        let names = [
            "report",
            "Annual - Report 2025.pdf",
            "Café report.txt",
            "Cafe\u{301} re\u{301}port.txt",
            "한글 report.txt",
            "😀 annual report.pdf",
            "myreport.pdf",
            "notes.txt",
            "xab a_b.txt",
            "",
        ];
        let queries = [
            "",
            "ab",
            "report",
            "anrep",
            "'port'",
            "^re | pdf$",
            "!notes txt$",
            "cafe 'report'",
            "Re",
        ];
        let mut scratch = Scratch::default();
        let mut found = 0;
        for query in queries {
            let pattern = Pattern::parse(query);
            for name in names {
                let score = pattern.score(name.as_bytes(), &mut scratch);
                let located = pattern.locate(name, &mut scratch);
                assert_eq!(score, located.map(|l| l.score), "{query:?} on {name:?}");
                found += usize::from(score.is_some_and(|s| s > 0));
            }
        }
        assert!(found >= 15, "{found}");
    }

    #[test]
    fn marks_cover_the_letters_each_term_matched() {
        assert_eq!(
            ranges("annual report", "Annual - Report 2025.pdf"),
            [(0, 6), (9, 6)]
        );
        assert_eq!(
            ranges("report annual", "Annual - Report 2025.pdf"),
            [(0, 6), (9, 6)]
        );
        assert_eq!(ranges("anrep", "Annual - Report 2025.pdf"), [(0, 2), (9, 3)]);
        assert_eq!(ranges("'port'", "report port"), [(7, 4)]);
        assert_eq!(ranges("'port", "report port"), [(7, 4)]);
        assert_eq!(ranges("'por", "report"), [(2, 3)]);
        assert_eq!(ranges("^rep port$", "report port"), [(0, 3), (7, 4)]);
        assert_eq!(ranges("rep report", "report"), [(0, 6)]);
        assert_eq!(ranges("!notes", "report"), []);
        assert_eq!(ranges("!notes | port", "report"), [(2, 4)]);
        assert_eq!(ranges("zzz | rep | port", "report"), [(0, 3)]);
        assert_eq!(ranges("", "report"), []);
        assert_eq!(ranges("zzz", "report"), []);
    }

    #[test]
    fn a_word_the_name_holds_in_one_piece_is_marked_in_one_piece() {
        assert_eq!(ranges("report", "preport.txt"), [(1, 6)]);
        assert_eq!(ranges("report", "My Report.txt"), [(3, 6)]);
        assert_eq!(ranges("Report", "report Report.txt"), [(7, 6)]);
        assert_eq!(ranges("resume", "le r\u{e9}sum\u{e9}.txt"), [(3, 6)]);
        assert_eq!(ranges("txt report", "preport.txt"), [(1, 6), (8, 3)]);
        assert_eq!(ranges("report", "preport report.txt"), [(8, 6)]);
        assert_eq!(ranges("port$", "port report"), [(7, 4)]);
        assert_eq!(ranges("reportt", "preport.txt"), [(1, 6), (8, 1)]);
        assert_eq!(
            score("report", "preport.txt"),
            Pattern::parse("report")
                .locate("preport.txt", &mut Scratch::default())
                .map(|found| found.score)
        );
    }

    #[test]
    fn a_term_that_fails_after_another_marked_leaves_no_marks() {
        assert_eq!(
            Pattern::parse("report zzz").locate("report", &mut Scratch::default()),
            None
        );
        let mut scratch = Scratch::default();
        assert!(Pattern::parse("report").locate("report", &mut scratch).is_some());
        assert_eq!(
            Pattern::parse("port")
                .locate("a port", &mut scratch)
                .map(|l| l.ranges),
            Some(vec![(2, 4)])
        );
        assert_eq!(
            Pattern::parse("zzz | port")
                .locate("a port", &mut scratch)
                .map(|l| l.ranges),
            Some(vec![(2, 4)])
        );
    }

    #[test]
    fn marks_count_utf16_units_and_take_accents_along() {
        assert_eq!(ranges("report", "😀 report"), [(3, 6)]);
        assert_eq!(ranges("cafe", "Café.txt"), [(0, 4)]);
        assert_eq!(ranges("cafe", "Cafe\u{301}.txt"), [(0, 5)]);
        assert_eq!(ranges("caf", "Cafe\u{301}.txt"), [(0, 3)]);
        assert_eq!(ranges("'e.t", "Cafe\u{301}.txt"), [(3, 4)]);
        assert_eq!(ranges("ae", "a😀e\u{301}"), [(0, 1), (3, 2)]);
        assert_eq!(ranges("'글", "한글 문서"), [(1, 1)]);
        assert_eq!(utf16_ranges("abcdef", &[0, 1, 3, 5]), [(0, 2), (3, 1), (5, 1)]);
        assert_eq!(utf16_ranges("a\u{301}b", &[]), []);
        assert_eq!(utf16_ranges("a\u{301}b", &[2]), [(2, 1)]);
        assert_eq!(utf16_ranges("😀😀", &[1]), [(2, 2)]);
    }

    #[test]
    fn literal_mode_is_one_case_blind_substring() {
        let mut scratch = Scratch::default();
        let literal = Pattern::literal("Annual Report");
        assert!(literal.score(b"my annual report.pdf", &mut scratch).is_some());
        assert!(literal.score(b"report annual.pdf", &mut scratch).is_none());
        assert!(Pattern::literal("!x").score(b"a!x", &mut scratch).is_some());
        assert!(Pattern::literal("!x").score(b"abc", &mut scratch).is_none());
        assert!(Pattern::literal("^a$ | b")
            .score(b"x ^a$ | b y", &mut scratch)
            .is_some());
        assert!(Pattern::literal("").is_empty());
        assert!(Pattern::literal("ΟΔΟΣ")
            .score("ΟΔΟΣ.txt".as_bytes(), &mut scratch)
            .is_some());
        assert!(Pattern::literal("ΟΔΟΣ")
            .score("οδός.txt".as_bytes(), &mut scratch)
            .is_some());
        assert!(Pattern::literal("İST")
            .score("istanbul".as_bytes(), &mut scratch)
            .is_some());
        assert_eq!(Pattern::literal("É t").literal_part(), "e t");
    }

    #[test]
    fn the_literal_part_is_the_longest_text_every_match_must_hold() {
        let part = |query: &str| Pattern::parse(query).literal_part().to_owned();
        assert_eq!(part("report"), "");
        assert_eq!(part("'report"), "report");
        assert_eq!(part("^rep 'annual' pdf$"), "annual");
        assert_eq!(part("'ab 'äbc"), "abc");
        assert_eq!(part("'abc 'ääää"), "aaaa");
        assert_eq!(part("'report | 'annual"), "");
        assert_eq!(part("!report"), "");
        assert_eq!(part("'Report"), "Report");
        assert_eq!(part("fuzzy 'Abc ^cd$"), "Abc");
        assert_eq!(part(""), "");
    }

    #[test]
    fn the_longest_word_is_the_longest_required_one_as_it_was_typed() {
        let word = |query: &str| Pattern::parse(query).longest_word().to_owned();
        assert_eq!(word("annual rep"), "annual");
        assert_eq!(word("rep annual"), "annual");
        assert_eq!(word("Caf\u{e9} an"), "Caf\u{e9}");
        assert_eq!(word("'ab ^abc$ a"), "abc");
        assert_eq!(word("a\\ b cd"), "a b");
        assert_eq!(word("!annual rep"), "rep");
        assert_eq!(word("annual | report rep"), "rep");
        assert_eq!(word("!annual"), "");
        assert_eq!(word("annual | report"), "");
        assert_eq!(word(""), "");
        assert_eq!(word("\u{e4}\u{e4}\u{e4} aaaa"), "aaaa");
    }

    #[test]
    fn typing_on_narrows_and_anything_else_does_not() {
        let narrows = |new: &str, prior: &str| Pattern::parse(new).narrows(&Pattern::parse(prior));
        for (new, prior) in [
            ("report", "rep"),
            ("report", "rpt"),
            ("annual report", "annual"),
            ("annual report", "annual rep"),
            ("annual report", "report annual"),
            ("annual", ""),
            ("'report", "rep"),
            ("'report", "'port"),
            ("'report'", "'port"),
            ("'report'", "'report'"),
            ("^report$", "'report'"),
            ("^report", "^rep"),
            ("^report$", "^rep"),
            ("^report$", "ort$"),
            ("a.pdf$", "pdf$"),
            ("^report$", "^report$"),
            ("!rep", "!report"),
            ("!'rpt", "!'report"),
            ("!'rpt", "!report"),
            ("!^rep", "!^report"),
            ("Report", "report"),
            ("Report", "Rep"),
            ("rep an", "rep | zzz"),
            ("rep", "rep | zzz"),
            ("report | repeat", "rep"),
            ("report | repeat x", "rep | x"),
            ("x report", "!y | rep"),
        ] {
            assert!(narrows(new, prior), "{new:?} after {prior:?}");
        }
        for (new, prior) in [
            ("rep", "report"),
            ("", "a"),
            ("annual", "annual report"),
            ("report", "'rep"),
            ("'reort", "'report"),
            ("'report", "'report'"),
            ("'reports'", "'report'"),
            ("'report", "^rep"),
            ("report$", "^rep"),
            ("^report", "ort$"),
            ("^report", "^report$"),
            ("'report'", "^report$"),
            ("!report", "!rep"),
            ("!report", "!'rpt"),
            ("!'report", "!'rpt"),
            ("!^report", "!^rep"),
            ("report", "Report"),
            ("report", "!x"),
            ("!x", "x"),
            ("!x", "!y"),
            ("rep | zzz", "rep"),
            ("report | x", "rep"),
            ("!y | report", "rep"),
            ("x", "x y"),
        ] {
            assert!(!narrows(new, prior), "{new:?} after {prior:?}");
        }
    }

    #[test]
    fn a_narrowing_pattern_never_matches_a_name_the_prior_one_missed() {
        let terms = [
            "rep",
            "report",
            "rpt",
            "ort",
            "'port",
            "'rep",
            "'rep'",
            "'report'",
            "^rep",
            "^report",
            "pdf$",
            "t.pdf$",
            "^report.pdf$",
            "^rep$",
            "!draft",
            "!dra",
            "!'dft",
            "!'drft",
            "!^dr",
            "!^draft",
            "!pdf$",
            "!f$",
            "Rep",
            "'Report",
            "^Rep",
            "!Draft",
            "!'aft'",
            "^\\ rep",
            "rep\\ $",
        ];
        let names = [
            "report.pdf",
            "Report.pdf",
            " report.pdf",
            "report.pdf ",
            " rep ",
            "rep",
            "Rep",
            "draft report.pdf",
            "Draft report.pdf",
            "my_report.pdf",
            "REPORT.PDF",
            "dr aft.pdf",
            "d-r-a-f-t rep-ort.pdf",
            "ort.pdf",
            "t.pdf",
            "draft",
            "aft rep",
            "port",
            "rep ort",
            "r p t",
            "re",
            "dft",
            "",
        ];
        let mut queries: Vec<String> = terms.iter().map(|t| (*t).to_owned()).collect();
        for a in terms {
            for b in terms {
                queries.push(format!("{a} {b}"));
                queries.push(format!("{a} | {b}"));
            }
        }
        let mut scratch = Scratch::default();
        let patterns: Vec<(Pattern, Vec<bool>)> = queries
            .iter()
            .map(|query| {
                let pattern = Pattern::parse(query);
                let hits = names
                    .iter()
                    .map(|name| pattern.score(name.as_bytes(), &mut scratch).is_some())
                    .collect();
                (pattern, hits)
            })
            .collect();
        let mut narrowing = 0usize;
        for (new, (pattern, hits)) in patterns.iter().enumerate() {
            for (prior, (wider, wider_hits)) in patterns.iter().enumerate() {
                if pattern.narrows(wider) {
                    narrowing += 1;
                    let escaped: Vec<&str> = names
                        .iter()
                        .zip(hits.iter().zip(wider_hits))
                        .filter(|(_, (hit, wide))| **hit && !**wide)
                        .map(|(name, _)| *name)
                        .collect();
                    assert!(
                        escaped.is_empty(),
                        "{:?} narrows {:?} but alone matches {escaped:?}",
                        queries[new],
                        queries[prior]
                    );
                }
            }
        }
        assert!(narrowing > 10_000, "{narrowing}");
    }
}
