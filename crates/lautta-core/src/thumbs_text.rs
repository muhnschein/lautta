// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::mime::looks_like_text;
use crate::preview::text::text_kind;

pub const TEXT_THUMB_BYTES: u64 = 512;
const TAB: &str = "    ";

#[must_use]
pub fn thumb_text(head: &[u8]) -> Option<String> {
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    if !looks_like_text(head) {
        return None;
    }
    let valid = match std::str::from_utf8(head) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(head.get(..e.valid_up_to()).unwrap_or_default()).ok()?,
    };
    let mut out = String::with_capacity(valid.len());
    let mut chars = valid.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\t' => out.push_str(TAB),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let trimmed = out.trim_end();
    (!trimmed.trim_start().is_empty()).then(|| trimmed.to_owned())
}

#[must_use]
pub fn thumb_monospace(name: &[u8]) -> bool {
    text_kind(name).monospace()
}

#[must_use]
pub fn type_icon(name: &[u8]) -> &'static str {
    let lower = String::from_utf8_lossy(name).to_lowercase();
    if let Some(icon) = named_type_icon(&lower) {
        return icon;
    }
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        e if crate::mime::is_markdown_extension(e) => "types/markdown",
        "sh" | "bash" | "zsh" => "types/shell",
        "toml" => "types/toml",
        "json" => "types/json",
        "xml" => "types/xml",
        "html" | "htm" => "types/html",
        "css" => "types/css",
        "js" | "mjs" => "types/javascript",
        "yaml" | "yml" => "types/yaml",
        "csv" | "tsv" => "types/csv",
        "sql" => "types/sql",
        "diff" | "patch" => "types/patch",
        "java" => "types/java",
        "ini" | "conf" | "cfg" | "properties" => "types/config",
        e if crate::mime::is_systemd_unit_extension(e) => "types/config",
        "rs" => "types/rust",
        "py" | "pyi" | "pyw" => "types/python",
        "kt" | "kts" => "types/kotlin",
        "ts" | "tsx" | "mts" | "cts" => "types/typescript",
        "c" => "types/c",
        "cpp" | "cc" | "cxx" | "c++" => "types/cpp",
        "h" | "hpp" | "hh" | "hxx" => "types/header",
        "cs" | "csx" => "types/csharp",
        "swift" => "types/swift",
        "php" | "phtml" => "types/php",
        "dockerfile" | "containerfile" => "types/docker",
        "scala" | "sbt" => "types/scala",
        "pl" | "pm" => "types/perl",
        "groovy" => "types/groovy",
        "gradle" => "types/gradle",
        "graphql" | "gql" => "types/graphql",
        "tf" | "tfvars" | "hcl" => "types/terraform",
        "vue" => "types/vue",
        "bat" | "cmd" => "types/batch",
        "rst" => "types/rst",
        "go" => "types/go",
        "rb" | "rake" | "gemspec" => "types/ruby",
        "lua" => "types/lua",
        "dart" => "types/dart",
        "mk" | "mak" => "types/make",
        _ => "types/text",
    }
}

fn named_type_icon(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "makefile" | "gnumakefile" => "types/make",
        "dockerfile" | "containerfile" | ".dockerignore" => "types/docker",
        "jenkinsfile" => "types/groovy",
        "gemfile" | "rakefile" | "vagrantfile" | "podfile" | "fastfile" | "brewfile" | "guardfile"
        | "berksfile" => "types/ruby",
        "go.mod" | "go.sum" | "go.work" => "types/go",
        ".gitignore" | ".gitattributes" | ".gitmodules" => "types/gitignore",
        ".editorconfig" => "types/editorconfig",
        n if n.ends_with(".gradle.kts") => "types/gradle",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keeps_its_lines() {
        assert_eq!(
            thumb_text(b"# Notes\n\nFerry at 06:00\n").as_deref(),
            Some("# Notes\n\nFerry at 06:00")
        );
    }

    #[test]
    fn line_breaks_tabs_and_controls_are_tidied() {
        assert_eq!(thumb_text(b"a\r\nb\rc").as_deref(), Some("a\nb\nc"));
        assert_eq!(
            thumb_text(b"fn main() {\n\tx\n}").as_deref(),
            Some("fn main() {\n    x\n}")
        );
        assert_eq!(thumb_text(b"a\x1b[1mb\x0cc").as_deref(), Some("a[1mbc"));
    }

    #[test]
    fn a_byte_order_mark_is_dropped() {
        assert_eq!(thumb_text(b"\xEF\xBB\xBFhei").as_deref(), Some("hei"));
    }

    #[test]
    fn a_character_cut_by_the_read_is_dropped() {
        assert_eq!(thumb_text(b"Ut\xC3").as_deref(), Some("Ut"));
        assert_eq!(thumb_text("Utö".as_bytes()).as_deref(), Some("Utö"));
    }

    #[test]
    fn leading_blank_lines_stay_trailing_ones_go() {
        assert_eq!(thumb_text(b"\n\n  x  \n\n").as_deref(), Some("\n\n  x"));
    }

    #[test]
    fn what_is_no_text_gets_none() {
        assert_eq!(thumb_text(b""), None);
        assert_eq!(thumb_text(b" \n\t\r\n"), None);
        assert_eq!(thumb_text(b"PK\x03\x04\0\0binary"), None);
        assert_eq!(thumb_text(b"caf\xE9 latin-1 text"), None);
        assert_eq!(thumb_text(&[0x01; 40]), None);
    }

    #[test]
    fn code_and_data_are_monospace_prose_is_not() {
        for name in [
            "main.rs",
            "backup.sh",
            "config.toml",
            "data.csv",
            "boot.log",
            "Makefile",
        ] {
            assert!(thumb_monospace(name.as_bytes()), "{name}");
        }
        for name in ["notes.txt", "README.md", "README"] {
            assert!(!thumb_monospace(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn type_icons_by_extension() {
        let cases = [
            ("README.md", "types/markdown"),
            ("notes.MARKDOWN", "types/markdown"),
            ("notes.mkd", "types/markdown"),
            ("backup.sh", "types/shell"),
            ("run.bash", "types/shell"),
            (".zsh", "types/shell"),
            ("Cargo.toml", "types/toml"),
            ("a.json", "types/json"),
            ("a.xml", "types/xml"),
            ("index.HTM", "types/html"),
            ("index.html", "types/html"),
            ("a.css", "types/css"),
            ("a.js", "types/javascript"),
            ("a.mjs", "types/javascript"),
            ("a.yml", "types/yaml"),
            ("a.yaml", "types/yaml"),
            ("a.csv", "types/csv"),
            ("a.tsv", "types/csv"),
            ("a.sql", "types/sql"),
            ("a.diff", "types/patch"),
            ("a.patch", "types/patch"),
            ("A.java", "types/java"),
            ("a.ini", "types/config"),
            ("a.conf", "types/config"),
            ("a.cfg", "types/config"),
            ("a.properties", "types/config"),
            ("main.rs", "types/rust"),
            ("notes.txt", "types/text"),
            ("README", "types/text"),
            ("sshd.service", "types/config"),
            ("web.Container", "types/config"),
            ("main.py", "types/python"),
            ("stubs.PYI", "types/python"),
            ("Main.kt", "types/kotlin"),
            ("build.kts", "types/kotlin"),
            ("app.ts", "types/typescript"),
            ("App.tsx", "types/typescript"),
            ("main.c", "types/c"),
            ("view.cpp", "types/cpp"),
            ("view.cc", "types/cpp"),
            ("view.h", "types/header"),
            ("view.hpp", "types/header"),
            ("Program.cs", "types/csharp"),
            ("App.swift", "types/swift"),
            ("index.php", "types/php"),
            ("Dockerfile", "types/docker"),
            ("Containerfile", "types/docker"),
            ("web.dockerfile", "types/docker"),
            (".dockerignore", "types/docker"),
            ("Main.scala", "types/scala"),
            ("build.sbt", "types/scala"),
            ("tool.pl", "types/perl"),
            ("Tool.pm", "types/perl"),
            ("Build.groovy", "types/groovy"),
            ("Jenkinsfile", "types/groovy"),
            ("build.gradle", "types/gradle"),
            ("build.gradle.kts", "types/gradle"),
            ("schema.graphql", "types/graphql"),
            ("query.gql", "types/graphql"),
            ("main.tf", "types/terraform"),
            ("prod.tfvars", "types/terraform"),
            ("App.vue", "types/vue"),
            ("run.bat", "types/batch"),
            ("run.CMD", "types/batch"),
            ("index.rst", "types/rst"),
            ("main.go", "types/go"),
            ("go.mod", "types/go"),
            ("go.sum", "types/go"),
            ("app.rb", "types/ruby"),
            ("Gemfile", "types/ruby"),
            ("Rakefile", "types/ruby"),
            ("init.lua", "types/lua"),
            ("main.dart", "types/dart"),
            ("Makefile", "types/make"),
            ("GNUmakefile", "types/make"),
            ("rules.mk", "types/make"),
            (".gitignore", "types/gitignore"),
            (".gitattributes", "types/gitignore"),
            (".editorconfig", "types/editorconfig"),
            ("notes.gitignore.txt", "types/text"),
            ("my-makefile", "types/text"),
        ];
        let icons = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qml/icons");
        for (name, icon) in cases {
            assert_eq!(type_icon(name.as_bytes()), icon, "{name}");
            assert!(icons.join(format!("{icon}.svg")).is_file(), "{icon}");
        }
    }
}
