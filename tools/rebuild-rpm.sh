#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -eu

prog=rebuild-rpm
repo=${LAUTTA_REPO:-https://github.com/muhnschein/lautta.git}

usage() {
    cat >&2 << 'USAGE'
usage: tools/rebuild-rpm.sh --ref <ref> <dir>

  --ref <ref>  commit (full hash), branch or tag to build
  <dir>        where the RPMs go, for tools/verify-rpm.sh --rebuilt <dir>

doc/VERIFYING.md says what it needs.
USAGE
    exit 3
}
fail() {
    echo "$prog: $*" >&2
    exit 3
}

ref=""
while [ $# -gt 0 ]; do
    case "$1" in
        --ref) [ $# -ge 2 ] || usage; ref=$2; shift ;;
        -h | --help) usage ;;
        -*) echo "$prog: unknown option $1" >&2; usage ;;
        *) break ;;
    esac
    shift
done
if [ -z "$ref" ] || [ $# -ne 1 ]; then
    usage
fi
out=$1
mkdir -p "$out" || fail "can't create $out"

command -v docker > /dev/null || fail "needs Docker"
docker info > /dev/null 2>&1 || fail "Docker is not running, or not for this user"
command -v rustup > /dev/null || fail "needs rustup"
[ -e /lib/ld-linux.so.2 ] || fail "needs the i386 C library for the SDK's compiler (Ubuntu: libc6-i386)"
need_gb=5
parent=${LAUTTA_WORKDIR:-${XDG_CACHE_HOME:-$HOME/.cache}/lautta-verify}
mkdir -p "$parent" || fail "can't create $parent"
free_gb=$(df -Pk "$parent" | awk 'NR == 2 { print int($4 / 1048576) }')
[ "${free_gb:-0}" -ge "$need_gb" ] ||
    fail "$parent: ${free_gb:-?} GB free, build needs $need_gb GB; set LAUTTA_WORKDIR to a roomier disk"
work=$(mktemp -d "$parent/build.XXXXXX")
cleanup() {
    if [ "${LAUTTA_KEEP:-0}" = 1 ]; then
        echo "kept: $work"
    else
        rm -rf "$work" 2> /dev/null || echo "$prog: could not remove all of $work" >&2
    fi
}
trap cleanup EXIT

echo ">> fetching $ref from $repo"
src=$work/lautta
git init -q "$src"
if git -C "$src" fetch -q --depth 1 "$repo" "$ref" 2> /dev/null; then
    git -C "$src" checkout -q --detach FETCH_HEAD
else
    git -C "$src" fetch -q "$repo" '+refs/heads/*:refs/remotes/origin/*' '+refs/tags/*:refs/tags/*' ||
        fail "can't fetch from $repo"
    git -C "$src" checkout -q --detach "$ref^{commit}" 2> /dev/null || fail "no commit $ref in $repo"
fi
echo ">> building $(git -C "$src" log -1 --format='%h %s')"

unset SOURCE_DATE_EPOCH SDK_IMAGE TARGET SDK_CROSS_DIR
(cd "$src" && rustup toolchain install > /dev/null) || fail "can't install the commit's Rust toolchain"
make -C "$src" rpm || fail "the build failed"
cp "$src"/RPMS/*.rpm "$out/" || fail "the build made no RPM"
