#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-2.1-or-later
import re
import subprocess
import sys

import no_comments as nc

PROJECT = "Lautta"
HELPERS = ("crates/lautta-core/tests/wait/mod.rs", "tests/qml/wait.js")
QUIET_WORDS = {"nothing", "never", "no", "not", "none", "stay", "stays", "only"}
RUST_TEST_FILE = re.compile(r"^crates/[^/]+/(tests/|src/(.*/)?(tests|\w+_tests)\.rs$|src/(.*/)?tests/)")
QML_TEST_FILE = re.compile(r"^(tests/qml/|crates/[^/]+/tests/).*\.(qml|js)$")
SLEEPS = {
    "rust": re.compile(r"\b(sleep|sleep_until|msleep|usleep)\s*\("),
    "js": re.compile(r"(\.\s*(pump|spin)|(?<![.\w])(?<!function )wait)\s*\("),
}
FUNCTIONS = {"rust": re.compile(r"\bfn\s+(\w+)"), "js": re.compile(r"\bfunction\s+(\w+)")}
CFG_TEST = re.compile(r"#\[cfg\(test\)\]")
PAUSED = re.compile(r"start_paused\s*=\s*true|\btime::pause\s*\(")
OPEN, CLOSE = "([", ")]"


class Literals(nc.CScanner):
    def __init__(self, text, lang):
        super().__init__(text, lang)
        self.literals = []

    def literal(self, end, kind='"'):
        self.literals.append((self.i, end))
        return super().literal(end, kind)


def language(path):
    if path.endswith(".rs"):
        return "rust"
    if path.endswith((".qml", ".js")):
        return "js"
    return None


def code_of(text, lang):
    scanner = Literals(text, lang)
    code = text
    for s, e in scanner.run() + scanner.literals:
        code = code[:s] + " " * (min(e, len(code)) - s) + code[e:]
    return code


def block_end(code, start):
    depth = 0
    for i in range(start, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return i + 1
    return len(code)


def body_after(code, start):
    depth = 0
    for i in range(start, len(code)):
        c = code[i]
        if c in OPEN:
            depth += 1
        elif c in CLOSE:
            depth -= 1
        elif depth == 0 and c == ";":
            return None
        elif depth == 0 and c == "{":
            return i, block_end(code, i)
    return None


def functions(code, lang):
    out = []
    for m in FUNCTIONS[lang].finditer(code):
        body = body_after(code, m.end())
        if body:
            out.append((m.start(), body[1], m.group(1)))
    return out


def attributes_before(code, start):
    lines = code[:start].split("\n")
    head = [lines.pop()]
    while lines and lines[-1].strip().startswith("#["):
        head.append(lines.pop())
    return "\n".join(reversed(head))


def test_regions(path, code, lang):
    if lang == "js" or RUST_TEST_FILE.match(path):
        return [(0, len(code))]
    bodies = ((m.start(), body_after(code, m.end())) for m in CFG_TEST.finditer(code))
    return [(start, body[1]) for start, body in bodies if body]


def words(name):
    spaced = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", name)
    return {w.lower() for w in spaced.split("_") if w}


def allowed(code, at, fns):
    around = [f for f in fns if f[0] <= at < f[1]]
    if any(PAUSED.search(attributes_before(code, s)) or PAUSED.search(code[s:e]) for s, e, _ in around):
        return True
    return bool(around) and bool(words(max(around)[2]) & QUIET_WORDS)


def checked(path):
    lang = language(path)
    return lang is not None and path not in HELPERS and (lang == "rust" or bool(QML_TEST_FILE.match(path)))


def offences(path, text):
    if not checked(path):
        return []
    lang = language(path)
    code = code_of(text, lang)
    fns = functions(code, lang)
    regions = test_regions(path, code, lang)
    sleeps = [m.start() for m in SLEEPS[lang].finditer(code)]
    return [at for at in sleeps if any(s <= at < e for s, e in regions) and not allowed(code, at, fns)]


def tracked():
    files = subprocess.run(["git", "ls-files", "-z"], capture_output=True, check=True).stdout.decode()
    return [p for p in files.split("\0") if p and checked(p)]


def report(path):
    with open(path, encoding="utf-8") as f:
        text = f.read()
    found = offences(path, text)
    lines = text.split("\n")
    for at in found:
        line = text.count("\n", 0, at)
        print(f"{path}:{line + 1}: {lines[line].strip()[:80]}")
    return len(found)


def main(argv):
    wanted = set(argv)
    bad = sum(report(p) for p in tracked() if not wanted or p in wanted)
    if bad:
        print(
            f"test-waits: {bad} sleep(s) in {PROJECT} test code. Wait on a condition with "
            f"{' or '.join(HELPERS)}, or name the test for what must not happen "
            f"({', '.join(sorted(QUIET_WORDS))}); AGENTS.md \"New tests\".",
            file=sys.stderr,
        )
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
