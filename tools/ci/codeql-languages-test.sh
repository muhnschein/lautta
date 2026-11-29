#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -u
script=$(cd "$(dirname "$0")" && pwd)/codeql-languages.sh
status=0
cases=0
all='["actions","rust"]'

check() {
    languages=$1 tests=$2 why=$3 got=$4
    cases=$((cases + 1))
    want="languages=$languages
query_tests=$tests"
    if [ "$got" = "$want" ]; then
        echo "ok   $why"
    else
        echo "FAIL $why: got [$got], wanted [$want]" >&2
        status=1
    fi
}

says() {
    check "$1" "$2" "$3" "$(printf '%s\n' "$4" | "$script" --classify)"
}

says '["actions"]' false "docs alone analyse workflows only" "doc/PROJECT.md
README.md"
says '["actions"]' false "a page analyses workflows only" "qml/pages/DirectoryPage.qml"
says '["actions"]' false "a translation analyses workflows only" "translations/harbour-lautta-fi.ts"
says '["actions"]' false "a page test analyses workflows only" "tests/qml/tst_DirectoryPage.qml"
says '["actions"]' false "a workflow alone analyses workflows only" ".github/workflows/ci.yml"
says '["actions"]' false "a Python tool analyses workflows only" "tools/no_comments.py"
says '["actions","rust"]' false "a Rust source analyses Rust" "crates/lautta-core/src/lib.rs"
says '["actions","rust"]' false "a build script analyses Rust" "crates/harbour-lautta/build.rs"
says '["actions","rust"]' false "the workspace manifest analyses Rust" "Cargo.toml"
says '["actions","rust"]' false "a crate manifest analyses Rust" "crates/lautta-qt/Cargo.toml"
says '["actions","rust"]' false "the lockfile analyses Rust" "Cargo.lock"
says '["actions","rust"]' false "the toolchain pin analyses Rust" "rust-toolchain.toml"
says '["actions","rust"]' false "cargo config analyses Rust" ".cargo/config.toml"
says '["actions","rust"]' false "a vendored crate's notes analyse Rust" "third_party/qttypes/LAUTTA.md"
says '["actions","rust"]' false "Rust after a page analyses Rust" "qml/pages/DirectoryPage.qml
crates/lautta-core/src/lib.rs"
says "$all" true "a CodeQL query analyses everything and tests the queries" ".github/codeql/rust-queries/AccessInvalidPointer.ql"
says "$all" true "the CodeQL workflow analyses everything and tests the queries" ".github/workflows/codeql.yml"
says "$all" true "an empty line analyses everything" ""
check "$all" true "no input analyses everything" "$("$script" --classify < /dev/null)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git_() {
    git -C "$work" -c user.name=t -c user.email=t@t "$@" >/dev/null 2>&1
}
event() {
    check "$1" "$2" "$3" "$(cd "$work" && EVENT=$4 "$script" 2>/dev/null)"
}
git_ init -q
echo a > "$work/main.rs"
git_ add . && git_ commit -qm code
event "$all" true "a first commit (no base to diff) analyses everything" pull_request
echo a > "$work/README.md"
git_ add . && git_ commit -qm docs
event '["actions"]' false "a PR touching docs alone analyses workflows only" pull_request
event "$all" true "a push to main analyses everything" push
event "$all" true "the weekly run analyses everything" schedule
echo b > "$work/main.rs"
git_ add . && git_ commit -qm code
event '["actions","rust"]' false "a PR touching Rust analyses Rust" pull_request

echo "$cases case(s)"
exit "$status"
