#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -eu
usage() {
    echo "Usage: fuzz.sh <seconds> [<k>/<n>]" >&2
    echo "Usage: fuzz.sh --pick <k>/<n>" >&2
    exit 2
}
pick() {
    spec=$1
    k=${spec%/*}
    n=${spec#*/}
    case "$k$n" in
        "" | *[!0-9]*) usage ;;
        *) ;;
    esac
    if [ "$spec" != "$k/$n" ] || [ "$k" -ge "$n" ]; then usage; fi
    awk -v k="$k" -v n="$n" '(NR - 1) % n == k'
}
if [ $# -lt 1 ] || [ $# -gt 2 ]; then usage; fi
if [ "$1" = --pick ]; then
    [ $# -eq 2 ] || usage
    pick "$2"
    exit 0
fi
seconds=$1
case "$seconds" in
    "" | *[!0-9]*) usage ;;
    *) ;;
esac
part=${2:-0/1}
pick "$part" </dev/null
cd "$(dirname "$0")/../../fuzz"
rustup toolchain install nightly --profile minimal
cargo +nightly install --locked cargo-fuzz@0.13.2
with_limits() {
    "$@" -timeout=30 -rss_limit_mb=2048 -malloc_limit_mb=1024 -max_len="$max_len" -detect_leaks="$detect_leaks" \
        -entropic="$entropic"
}
for target in $(cargo +nightly fuzz list | pick "$part"); do
    echo "== $target"
    case "$target" in
        write_ops) max_len=128 detect_leaks=0 entropic=0 keep_corpus=0 ;;
        *) max_len=262144 detect_leaks=1 entropic=1 keep_corpus=1 ;;
    esac
    mkdir -p "corpus/$target" "seeds/$target"
    with_limits cargo +nightly fuzz run "$target" "corpus/$target" "seeds/$target" -- -max_total_time="$seconds"
    if [ "$keep_corpus" = 1 ]; then
        with_limits cargo +nightly fuzz cmin "$target" "corpus/$target" --
    else
        rm -rf "corpus/$target"
    fi
done
