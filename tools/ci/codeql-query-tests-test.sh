#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -u
script=$(cd "$(dirname "$0")" && pwd)/codeql-query-tests.sh
status=0
cases=0

check() {
    want=$1 why=$2 got=$3
    cases=$((cases + 1))
    if [ "$got" = "query_tests=$want" ]; then
        echo "ok   $why"
    else
        echo "FAIL $why: got $got, wanted query_tests=$want" >&2
        status=1
    fi
}

says() {
    want=$1 why=$2 files=$3
    check "$want" "$why" "$(printf '%s\n' "$files" | "$script" --classify)"
}

says false "docs alone skip the query test" "doc/PROJECT.md"
says false "Rust alone skips it" "crates/lautta-core/src/lib.rs"
says false "a page skips it" "qml/pages/DirectoryPage.qml"
says false "another workflow skips it" ".github/workflows/ci.yml"
says true "a query runs it" ".github/codeql/rust-queries/AccessInvalidPointer.ql"
says true "a query test runs it" ".github/codeql/rust-queries-tests/AccessInvalidPointer/test.rs"
says true "the CodeQL workflow runs it" ".github/workflows/codeql.yml"
says true "a query after Rust runs it" "crates/lautta-core/src/lib.rs
.github/codeql/codeql-config-rust.yml"
says true "an empty line runs it" ""
check true "no input runs it" "$("$script" --classify < /dev/null)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git_() {
    git -C "$work" -c user.name=t -c user.email=t@t "$@" >/dev/null 2>&1
}
event() {
    want=$1 why=$2 name=$3
    check "$want" "$why" "$(cd "$work" && EVENT=$name "$script" 2>/dev/null)"
}
git_ init -q
echo a > "$work/main.rs"
git_ add . && git_ commit -qm code
event true "a first commit (no base to diff) runs it" pull_request
echo b > "$work/main.rs"
git_ add . && git_ commit -qm code
event false "a PR touching Rust alone skips it" pull_request
event true "a push to main runs it" push
event true "the weekly run runs it" schedule

echo "$cases case(s)"
exit "$status"
