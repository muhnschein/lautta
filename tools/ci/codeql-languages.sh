#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -eu

everything() {
    echo 'languages=["actions","rust"]'
    echo query_tests=true
}

classify() {
    seen=0 rust=false queries=false
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        seen=1
        case $file in
            .github/codeql/* | .github/workflows/codeql.yml) queries=true ;;
            *.rs | Cargo.toml | */Cargo.toml | Cargo.lock | rust-toolchain.toml | .cargo/* | third_party/*) rust=true ;;
            *) ;;
        esac
    done
    if [ "$seen" -eq 0 ] || [ "$queries" = true ]; then
        everything
    elif [ "$rust" = true ]; then
        echo 'languages=["actions","rust"]'
        echo query_tests=false
    else
        echo 'languages=["actions"]'
        echo query_tests=false
    fi
}

if [ "${1:-}" = --classify ]; then
    classify
    exit 0
fi

if [ "${EVENT:-}" != pull_request ]; then
    everything
    exit 0
fi

if ! files=$(git diff --name-only HEAD^1 HEAD); then
    echo "codeql-languages: diff unreadable; analysing everything" >&2
    everything
    exit 0
fi
printf '%s\n' "$files" | classify
