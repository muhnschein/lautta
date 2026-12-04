#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -u
tools=$(cd "$(dirname "$0")/.." && pwd)
status=0
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

run() {
    script=$1
    shift
    got=$(sh "$tools/$script" "$@" 2>&1 > /dev/null)
    code=$?
}
verdict() {
    outcome=$1 name=$2
    if [ "$outcome" = ok ]; then
        echo "ok   $name"
    else
        echo "FAIL $name: exit $code, printed:" >&2
        printf '%s\n' "$got" >&2
        status=1
    fi
}
fails_with() {
    label=$1 want=$2
    shift 2
    run "$@"
    if [ "$code" -eq 3 ] && printf '%s\n' "$got" | grep -qF -- "$want"; then
        verdict ok "$label"
    else
        verdict fail "$label"
    fi
}
prints_usage() {
    label=$1 first=$2 script=$3
    shift 3
    run "$script" "$@"
    if [ "$code" -eq 3 ] && [ "$(printf '%s\n' "$got" | head -n 1)" = "$first" ] &&
        printf '%s\n' "$got" | grep -q -- '--ref <ref> .*commit' &&
        ! printf '%s\n' "$got" | grep -qF '$'; then
        verdict ok "$label"
    else
        verdict fail "$label"
    fi
}
verify_usage() {
    label=$1
    shift
    prints_usage "$label" "usage: tools/verify-rpm.sh --ref <ref> [--rebuilt <dir>] <rpm>..." verify-rpm.sh "$@"
}
rebuild_usage() {
    label=$1
    shift
    prints_usage "$label" "usage: tools/rebuild-rpm.sh --ref <ref> <dir>" rebuild-rpm.sh "$@"
}

: > "$tmp/copy.rpm"
mkdir "$tmp/empty"

verify_usage "verify --help prints usage" --help
verify_usage "verify without arguments prints usage"
verify_usage "verify --ref without RPMs prints usage" --ref main
verify_usage "verify --ref without value prints usage" --ref
verify_usage "verify --rebuilt without value prints usage" --ref main --rebuilt
verify_usage "verify without --ref prints usage" "$tmp/copy.rpm"
fails_with "verify --rebuilt names a missing folder" "no such folder: $tmp/none" \
    verify-rpm.sh --ref main --rebuilt "$tmp/none" "$tmp/copy.rpm"
fails_with "verify --rebuilt refuses a folder without RPMs" "no RPMs in $tmp/empty" \
    verify-rpm.sh --ref main --rebuilt "$tmp/empty" "$tmp/copy.rpm"

rebuild_usage "rebuild --help prints usage" --help
rebuild_usage "rebuild without arguments prints usage"
rebuild_usage "rebuild --ref without folder prints usage" --ref main
rebuild_usage "rebuild --ref without value prints usage" --ref
rebuild_usage "rebuild without --ref prints usage" "$tmp/a"
rebuild_usage "rebuild with two folders prints usage" --ref main "$tmp/a" "$tmp/b"

exit "$status"
