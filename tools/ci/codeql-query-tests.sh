#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -eu

answer() {
    tests=$1
    echo "query_tests=$tests"
}

classify() {
    seen=0
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        seen=1
        case $file in
            .github/codeql/* | .github/workflows/codeql.yml) answer true; return ;;
            *) ;;
        esac
    done
    if [ "$seen" -eq 0 ]; then answer true; else answer false; fi
}

if [ "${1:-}" = --classify ]; then
    classify
    exit 0
fi

if [ "${EVENT:-}" != pull_request ]; then
    answer true
    exit 0
fi

if ! files=$(git diff --name-only HEAD^1 HEAD); then
    echo "codeql-query-tests: diff unreadable; testing the queries" >&2
    answer true
    exit 0
fi
printf '%s\n' "$files" | classify
