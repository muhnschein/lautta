// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::Result;
use crate::num::At as _;
use crate::provider::{read_all, ReadHandle};

pub const MAX_TEXT_BYTES: usize = 1024 * 1024;

const BOM: &[u8] = b"\xEF\xBB\xBF";
const UTF16_LE_BOM: &[u8] = b"\xFF\xFE";
const UTF16_BE_BOM: &[u8] = b"\xFE\xFF";

const WINDOWS_1252_80_TO_9F: [char; 32] = [
    '€', '\u{FFFD}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{FFFD}', 'Ž', '\u{FFFD}',
    '\u{FFFD}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{FFFD}', 'ž', 'Ÿ',
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDoc {
    pub text: String,
    pub truncated: bool,
    pub valid_utf8: bool,
}

pub async fn load_text(handle: &dyn ReadHandle) -> Result<TextDoc> {
    let bytes = read_all(handle, (MAX_TEXT_BYTES as u64).saturating_add(1)).await?;
    Ok(analyze(&bytes))
}

#[must_use]
pub fn analyze(bytes: &[u8]) -> TextDoc {
    let truncated = bytes.len() > MAX_TEXT_BYTES;
    let raw = bytes.get(..bytes.len().min(MAX_TEXT_BYTES)).unwrap_or_default();
    let raw = raw.strip_prefix(BOM).unwrap_or(raw);
    let (valid_utf8, decoded) = decode(raw, truncated);
    let normalised = normalise(&decoded);
    let text = match normalised.strip_suffix('\n') {
        Some(rest) if !truncated => rest.to_owned(),
        _ => normalised,
    };
    TextDoc {
        text,
        truncated,
        valid_utf8,
    }
}

fn decode(raw: &[u8], truncated: bool) -> (bool, String) {
    if let Some(rest) = raw.strip_prefix(UTF16_LE_BOM) {
        return decode_utf16(rest, truncated, u16::from_le_bytes);
    }
    if let Some(rest) = raw.strip_prefix(UTF16_BE_BOM) {
        return decode_utf16(rest, truncated, u16::from_be_bytes);
    }
    match std::str::from_utf8(raw) {
        Ok(s) => (true, s.to_owned()),
        Err(e) if truncated && e.error_len().is_none() => {
            let ok = std::str::from_utf8(raw.get(..e.valid_up_to()).unwrap_or_default()).unwrap_or_default();
            (true, ok.to_owned())
        }
        Err(_) => decode_mixed(raw),
    }
}

fn decode_mixed(raw: &[u8]) -> (bool, String) {
    let mut text = String::with_capacity(raw.len());
    for chunk in raw.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|b| windows_1252(*b)));
    }
    (!text.contains([char::REPLACEMENT_CHARACTER, '\0']), text)
}

fn windows_1252(byte: u8) -> char {
    match byte {
        0x80..=0x9F => WINDOWS_1252_80_TO_9F.at(usize::from(byte.saturating_sub(0x80))),
        _ => char::from(byte),
    }
}

fn decode_utf16(raw: &[u8], truncated: bool, unit: fn([u8; 2]) -> u16) -> (bool, String) {
    let pairs = raw.chunks_exact(2);
    let odd = !pairs.remainder().is_empty();
    let mut valid = !odd;
    let mut text = String::with_capacity(raw.len());
    let mut chars = char::decode_utf16(pairs.map(|p| unit([p.at(0), p.at(1)]))).peekable();
    while let Some(c) = chars.next() {
        match c {
            Ok('\0') => {
                valid = false;
                text.push(char::REPLACEMENT_CHARACTER);
            }
            Ok(c) => text.push(c),
            Err(_) if truncated && chars.peek().is_none() => {}
            Err(_) => {
                valid = false;
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
    }
    if odd {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    (valid, text)
}

fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Plain,
    Markdown,
    Code(&'static str),
    Config,
    Log,
    Data,
}

impl TextKind {
    #[must_use]
    pub fn monospace(self) -> bool {
        !matches!(self, Self::Plain | Self::Markdown)
    }
}

const CODE: &[(&str, &str)] = &[
    ("rs", "Rust"),
    ("c", "C"),
    ("h", "C"),
    ("cpp", "C++"),
    ("cc", "C++"),
    ("cxx", "C++"),
    ("hpp", "C++"),
    ("py", "Python"),
    ("js", "JavaScript"),
    ("mjs", "JavaScript"),
    ("ts", "TypeScript"),
    ("qml", "QML"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("go", "Go"),
    ("sh", "Shell"),
    ("bash", "Shell"),
    ("zsh", "Shell"),
    ("pl", "Perl"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("lua", "Lua"),
    ("sql", "SQL"),
    ("css", "CSS"),
    ("html", "HTML"),
    ("htm", "HTML"),
    ("spec", "RPM spec"),
    ("cmake", "CMake"),
    ("pro", "qmake"),
    ("pri", "qmake"),
    ("mk", "Make"),
];

const CONFIG: &[&str] = &[
    "conf",
    "cfg",
    "ini",
    "toml",
    "yaml",
    "yml",
    "desktop",
    "rules",
    "properties",
    "env",
    "gitignore",
    "editorconfig",
];

const DATA: &[&str] = &[
    "json", "xml", "csv", "tsv", "svg", "rss", "atom", "xsd", "plist", "ipynb",
];

const SPECIAL_NAMES: &[(&str, TextKind)] = &[
    ("makefile", TextKind::Code("Make")),
    ("dockerfile", TextKind::Code("Dockerfile")),
    ("cmakelists.txt", TextKind::Code("CMake")),
    ("readme", TextKind::Plain),
    ("license", TextKind::Plain),
    ("copying", TextKind::Plain),
    ("changelog", TextKind::Plain),
    (".gitignore", TextKind::Config),
    (".bashrc", TextKind::Code("Shell")),
    (".profile", TextKind::Code("Shell")),
];

#[must_use]
pub fn text_kind(name: &[u8]) -> TextKind {
    let lower = String::from_utf8_lossy(name).to_lowercase();
    if let Some((_, kind)) = SPECIAL_NAMES.iter().find(|(n, _)| *n == lower) {
        return *kind;
    }
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    if let Some((_, lang)) = CODE.iter().find(|(e, _)| *e == ext) {
        return TextKind::Code(lang);
    }
    match ext {
        e if crate::mime::is_markdown_extension(e) => TextKind::Markdown,
        "log" => TextKind::Log,
        e if CONFIG.contains(&e) || crate::mime::is_systemd_unit_extension(e) => TextKind::Config,
        e if DATA.contains(&e) => TextKind::Data,
        _ => match crate::mime::category_of_name(name) {
            crate::mime::FileCategory::Code => TextKind::Code("Code"),
            _ if lower.starts_with('.')
                && (crate::mime::extension_of(name).is_none() || crate::mime::named_file(name).is_some()) =>
            {
                TextKind::Config
            }
            _ => TextKind::Plain,
        },
    }
}

#[must_use]
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn reads_as_prose(name: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(name).to_lowercase();
    lower.ends_with(".txt") && text_kind(name) == TextKind::Plain
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::{Lane, Provider};
    use crate::vpath::VPath;

    #[test]
    fn line_breaks_are_normalised() {
        let cases: [(&[u8], &str); 4] = [
            (b"a\nb\n", "a\nb"),
            (b"a\r\nb\r\n", "a\nb"),
            (b"a\rb\r", "a\nb"),
            (b"a\r\nb\nc", "a\nb\nc"),
        ];
        for (bytes, text) in cases {
            assert_eq!(analyze(bytes).text, text, "{bytes:?}");
        }
    }

    #[test]
    fn crlf_pair_is_one_break_not_two() {
        let doc = analyze(b"a\r\n\r\nb");
        assert_eq!(doc.text, "a\n\nb");
    }

    #[test]
    fn the_final_newline_and_bom_are_not_in_the_text() {
        assert_eq!(analyze(b"x\ny\n").text, "x\ny");
        assert_eq!(analyze(b"x\ny").text, "x\ny");
        assert_eq!(analyze(b"\xEF\xBB\xBFbom\r\n").text, "bom");
        assert_eq!(analyze(b"\n\n").text, "\n");
    }

    #[test]
    fn text_from_old_windows_programs_is_readable() {
        let doc = analyze(b"K\xE4se, Br\xF6tchen, \x80 5 \x96 \x84gut\x93\r\n");
        assert_eq!(doc.text, "Käse, Brötchen, € 5 – „gut“");
        assert!(doc.valid_utf8, "nothing had to be replaced");
        assert_eq!(analyze(b"\x9F\xA0\xFF").text, "Ÿ\u{A0}ÿ");
    }

    #[test]
    fn one_broken_byte_leaves_the_other_utf8_alone() {
        let doc = analyze("Grüße é\n".as_bytes());
        assert!(doc.valid_utf8);
        let mut log = "Grüße ".as_bytes().to_vec();
        log.push(0xE9);
        log.extend_from_slice(" 🚢 ß".as_bytes());
        assert_eq!(analyze(&log).text, "Grüße é 🚢 ß");
        assert_eq!(
            analyze(b"caf\xC3").text,
            "cafÃ",
            "a whole file that ends inside a character"
        );
    }

    #[test]
    fn bytes_without_a_meaning_are_replaced_and_flagged() {
        for byte in [0x81, 0x8D, 0x8F, 0x90, 0x9D] {
            let doc = analyze(&[b'a', byte, b'b']);
            assert_eq!(doc.text, "a\u{FFFD}b");
            assert!(!doc.valid_utf8, "{byte:x}");
        }
        assert!(!analyze(b"\xE4\0\xFC").valid_utf8, "not a text");
    }

    fn utf16(text: &str, big_endian: bool) -> Vec<u8> {
        let mut out = if big_endian {
            vec![0xFE, 0xFF]
        } else {
            vec![0xFF, 0xFE]
        };
        for unit in text.encode_utf16() {
            let bytes = if big_endian {
                unit.to_be_bytes()
            } else {
                unit.to_le_bytes()
            };
            out.extend_from_slice(&bytes);
        }
        out
    }

    #[test]
    fn utf16_with_a_byte_order_mark_is_decoded() {
        for big_endian in [false, true] {
            let doc = analyze(&utf16("Hello, Utö 🚢\r\nline two\r\n", big_endian));
            assert_eq!(doc.text, "Hello, Utö 🚢\nline two", "big endian: {big_endian}");
            assert!(doc.valid_utf8, "big endian: {big_endian}");
            assert!(!doc.truncated);
        }
    }

    #[test]
    fn broken_utf16_is_flagged() {
        let mut lone_surrogate = utf16("a", false);
        lone_surrogate.extend_from_slice(&[0x00, 0xD8, b'b', 0]);
        let doc = analyze(&lone_surrogate);
        assert!(!doc.valid_utf8);
        assert_eq!(doc.text, "a\u{FFFD}b");
        let mut cut_pair = utf16("a", false);
        cut_pair.extend_from_slice(&[0x3D, 0xD8]);
        let doc = analyze(&cut_pair);
        assert!(!doc.valid_utf8, "a lone surrogate at the end of a whole file");
        assert_eq!(doc.text, "a\u{FFFD}");
        let doc = analyze(b"\xFF\xFE\x00\x00\x00\x80");
        assert!(!doc.valid_utf8, "binary that starts like UTF-16");
        assert_eq!(doc.text, "\u{FFFD}\u{8000}");
        let mut odd = utf16("ab", true);
        odd.push(0);
        let doc = analyze(&odd);
        assert!(!doc.valid_utf8);
        assert_eq!(doc.text, "ab\u{FFFD}");
    }

    #[test]
    fn truncated_utf16_cuts_at_a_character_boundary() {
        let mut data = utf16("a", false);
        data.resize(MAX_TEXT_BYTES - 2, b'a');
        data.extend_from_slice(&utf16("🚢", false)[2..]);
        let doc = analyze(&data);
        assert!(doc.truncated);
        assert!(doc.valid_utf8, "a split surrogate pair is not an error");
        assert!(!doc.text.contains('\u{FFFD}'));
        assert!(doc.text.ends_with('\u{6161}'));
    }

    #[test]
    fn truncation_cuts_at_a_character_boundary() {
        let mut data = vec![b'a'; MAX_TEXT_BYTES - 1];
        data.extend_from_slice("é".as_bytes());
        data.extend_from_slice(b"tail");
        let doc = analyze(&data);
        assert!(doc.truncated);
        assert!(doc.valid_utf8, "a split multi-byte character is not an error");
        assert_eq!(doc.text.len(), MAX_TEXT_BYTES - 1);
        let exact = vec![b'a'; MAX_TEXT_BYTES];
        assert!(!analyze(&exact).truncated);
    }

    #[test]
    fn truncated_text_keeps_its_last_line_break() {
        let mut data = vec![b'a'; MAX_TEXT_BYTES - 1];
        data.push(b'\n');
        data.push(b'z');
        let doc = analyze(&data);
        assert!(doc.truncated);
        assert!(doc.text.ends_with('\n'));
    }

    #[tokio::test]
    async fn load_text_reads_through_a_handle() {
        let mem = MemoryProvider::default();
        mem.add_file("big.txt", &vec![b'x'; MAX_TEXT_BYTES + 500], 0);
        mem.add_file("small.txt", b"hi\r\n", 0);
        let open = |n: &str| {
            let p = VPath::parse(n.as_bytes()).unwrap_or_default();
            let mem = mem.clone();
            async move { mem.open_read(&p, Lane::Interactive).await.unwrap() }
        };
        let big = load_text(open("big.txt").await.as_ref()).await.unwrap();
        assert!(big.truncated);
        assert_eq!(big.text.len(), MAX_TEXT_BYTES);
        let small = load_text(open("small.txt").await.as_ref()).await.unwrap();
        assert_eq!(small.text, "hi");
    }

    #[test]
    fn only_txt_files_read_as_prose() {
        assert!(reads_as_prose(b"notes.txt") && reads_as_prose(b"NOTES.TXT"));
        assert!(!reads_as_prose(b"CMakeLists.txt"), "build file");
        for name in [&b"notes.log"[..], b"README", b"a.md", b"a.txt.rs", b"txt"] {
            assert!(!reads_as_prose(name), "{}", String::from_utf8_lossy(name));
        }
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(text_kind(b"main.RS"), TextKind::Code("Rust"));
        assert_eq!(text_kind(b"Makefile"), TextKind::Code("Make"));
        assert_eq!(text_kind(b"notes.txt"), TextKind::Plain);
        assert_eq!(text_kind(b"README.md"), TextKind::Markdown);
        assert_eq!(text_kind(b"notes.mdwn"), TextKind::Markdown);
        assert_eq!(text_kind(b"a.log"), TextKind::Log);
        assert_eq!(text_kind(b"a.yaml"), TextKind::Config);
        assert_eq!(text_kind(b"getty@.service"), TextKind::Config);
        assert_eq!(text_kind(b"web.CONTAINER"), TextKind::Config);
        assert_eq!(text_kind(b"a.json"), TextKind::Data);
        assert_eq!(text_kind(b"noext"), TextKind::Plain);
        assert_eq!(text_kind(b"\xff.rs"), TextKind::Code("Rust"));
        assert!(TextKind::Code("C").monospace() && TextKind::Log.monospace() && TextKind::Data.monospace());
        assert!(!TextKind::Plain.monospace() && !TextKind::Markdown.monospace());
    }

    #[test]
    fn newer_source_files_and_dotfiles_are_monospace_documentation_is_not() {
        for name in [
            "App.swift",
            "Main.KTS",
            "build.gradle",
            "Cargo.lock",
            "Jenkinsfile",
            ".zshrc",
        ] {
            assert_eq!(text_kind(name.as_bytes()), TextKind::Code("Code"), "{name}");
        }
        for name in [".npmrc", ".env.local", ".hidden"] {
            assert_eq!(text_kind(name.as_bytes()), TextKind::Config, "{name}");
        }
        for name in ["guide.rst", "book.adoc", "LICENSE", ".hidden.txt", "a.ipynb"] {
            let want = if name.ends_with("ipynb") {
                TextKind::Data
            } else {
                TextKind::Plain
            };
            assert_eq!(text_kind(name.as_bytes()), want, "{name}");
        }
        assert!(reads_as_prose(b".hidden.txt"));
    }
}
