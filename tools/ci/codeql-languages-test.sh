#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -u
script=$(cd "$(dirname "$0")" && pwd)/codeql-languages.sh
status=0
cases=0
all='["actions","rust"]'
workflows='["actions"]'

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
    languages=$1 tests=$2 why=$3 files=$4
    check "$languages" "$tests" "$why" "$(printf '%s\n' "$files" | "$script" --classify)"
}

says "$workflows" false "docs alone analyse workflows only" "doc/PROJECT.md
README.md"
says "$workflows" false "a page analyses workflows only" "qml/pages/DirectoryPage.qml"
says "$workflows" false "a translation analyses workflows only" "translations/harbour-lautta-fi.ts"
says "$workflows" false "a page test analyses workflows only" "tests/qml/tst_DirectoryPage.qml"
says "$workflows" false "a workflow alone analyses workflows only" ".github/workflows/ci.yml"
says "$workflows" false "a Python tool analyses workflows only" "tools/no_comments.py"
says "$all" false "a Rust source analyses Rust" "crates/lautta-core/src/lib.rs"
says "$all" false "a build script analyses Rust" "crates/harbour-lautta/build.rs"
says "$all" false "the workspace manifest analyses Rust" "Cargo.toml"
says "$all" false "a crate manifest analyses Rust" "crates/lautta-qt/Cargo.toml"
says "$all" false "the lockfile analyses Rust" "Cargo.lock"
says "$all" false "the toolchain pin analyses Rust" "rust-toolchain.toml"
says "$all" false "cargo config analyses Rust" ".cargo/config.toml"
says "$all" false "a vendored crate's notes analyse Rust" "third_party/qttypes/LAUTTA.md"
says "$all" false "Rust after a page analyses Rust" "qml/pages/DirectoryPage.qml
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
    languages=$1 tests=$2 why=$3 name=$4
    check "$languages" "$tests" "$why" "$(cd "$work" && EVENT=$name "$script" 2>/dev/null)"
}
git_ init -q
echo a > "$work/main.rs"
git_ add . && git_ commit -qm code
event "$all" true "a first commit (no base to diff) analyses everything" pull_request
echo a > "$work/README.md"
git_ add . && git_ commit -qm docs
event "$workflows" false "a PR touching docs alone analyses workflows only" pull_request
event "$all" true "a push to main analyses everything" push
event "$all" true "the weekly run analyses everything" schedule
echo b > "$work/main.rs"
git_ add . && git_ commit -qm code
event "$all" false "a PR touching Rust analyses Rust" pull_request

echo "$cases case(s)"
exit "$status"
