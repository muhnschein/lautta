#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -eu

prog=verify-rpm
here=$(cd "$(dirname "$0")/.." && pwd)

usage() {
    cat >&2 << 'USAGE'
usage: tools/verify-rpm.sh --ref <ref> [--rebuilt <dir>] <rpm>...

  --ref <ref>      commit (full hash), branch or tag the RPMs claim to be
  --rebuilt <dir>  RPMs tools/rebuild-rpm.sh built from <ref>; skips the build
  <rpm>            packages to check, e.g. a CI artifact or one off a phone

doc/VERIFYING.md says what it needs and what the results mean.
USAGE
    exit 3
}
fail() {
    echo "$prog: $*" >&2
    exit 3
}

ref=""
rebuilt=""
while [ $# -gt 0 ]; do
    case "$1" in
        --ref) [ $# -ge 2 ] || usage; ref=$2; shift ;;
        --rebuilt) [ $# -ge 2 ] || usage; rebuilt=$2; shift ;;
        -h | --help) usage ;;
        -*) echo "$prog: unknown option $1" >&2; usage ;;
        *) break ;;
    esac
    shift
done
if [ -z "$ref" ] || [ $# -eq 0 ]; then
    usage
fi
for rpm in "$@"; do
    [ -f "$rpm" ] || fail "no such file: $rpm"
done
if [ -n "$rebuilt" ]; then
    [ -d "$rebuilt" ] || fail "no such folder: $rebuilt"
    for rpm in "$rebuilt"/*.rpm; do
        [ -f "$rpm" ] || fail "no RPMs in $rebuilt"
    done
fi

command -v docker > /dev/null || fail "needs Docker"
docker info > /dev/null 2>&1 || fail "Docker is not running, or not for this user"
parent=${LAUTTA_WORKDIR:-${XDG_CACHE_HOME:-$HOME/.cache}/lautta-verify}
mkdir -p "$parent" || fail "can't create $parent"
work=$(mktemp -d "$parent/run.XXXXXX")
trap 'rm -rf "$work" 2> /dev/null || echo "$prog: could not remove all of $work" >&2' EXIT
mkdir -p "$work/cmp/rebuilt"
n=0
for rpm in "$@"; do
    n=$((n + 1))
    mkdir "$work/cmp/$n"
    cp "$rpm" "$work/cmp/$n/"
done

if [ -n "$rebuilt" ]; then
    cp "$rebuilt"/*.rpm "$work/cmp/rebuilt/"
else
    "$here/tools/rebuild-rpm.sh" --ref "$ref" "$work/cmp/rebuilt" || exit 3
fi
image=$(sed -n 's/^SDK_IMAGE ?= //p' "$here/Makefile")

echo
cp "$here/tools/compare-rpms.sh" "$work/cmp/"
chmod -R a+rX "$work/cmp"
status=0
docker run --rm --user 0 -v "$work/cmp:/cmp:ro" "$image" \
    sh -c 'sh /cmp/compare-rpms.sh /cmp/rebuilt /cmp/[0-9]*/*.rpm' || status=$?
echo
case "$status" in
    0) echo "VERIFIED: $ref rebuilds to every RPM checked, byte for byte." ;;
    1) echo "SAME FILES: contents match, packaging differs." ;;
    2) echo "DIFFERENT: see above." ;;
    *) echo "$prog: couldn't compare" >&2 ;;
esac
exit "$status"
