#!/bin/sh
# SPDX-License-Identifier: LGPL-2.1-or-later
set -eu
: "${SDK_IMAGE:?}" "${TARGET:?}"
VALIDATOR_COMMIT=7dd7dd5

if [ "${1:-}" != --in-sdk ]; then
    root=$(cd "$(dirname "$0")/../.." && pwd)
    work=$(mktemp -d)
    trap 'rm -rf "$work" 2>/dev/null || sudo rm -rf "$work"' EXIT
    git clone -q https://github.com/sailfishos/sdk-harbour-rpmvalidator.git "$work/.validator"
    git -C "$work/.validator" checkout -q "$VALIDATOR_COMMIT"
    (cd "$root" && cp -r --parents RPMS tests/qml tests/translations tests/fonts tools/ci doc/harbour-warnings.md "$work/")
    chmod -R a+rwX "$work"
    set --
    for arg in ${DOCKER_ARGS:-}; do set -- "$@" "$arg"; done
    docker run --rm "$@" -e TARGET -e SDK_IMAGE -v "$work:/home/mersdk/src" -w /home/mersdk/src \
        "$SDK_IMAGE" bash -euc "${SDK_PREPARE:-true}; sh tools/ci/check-rpm.sh --in-sdk"
    exit 0
fi

status=0
fail() {
    echo "FAIL: $1"
    status=1
}

rpm=$(find RPMS -maxdepth 1 -name 'harbour-lautta-*.aarch64.rpm' ! -name '*debuginfo*' ! -name '*debugsource*' | sort | head -n 1)
echo "== $rpm"
rpm -qp --requires "$rpm" | sed 's/^/  requires: /'

validator_status=0
out=$(cd .validator && ./rpmvalidation.sh -c -g . "../$rpm" 2>&1) || validator_status=$?
echo "$out"
if [ "$validator_status" -ne 0 ] || echo "$out" | grep -q '^ERROR'; then
    fail "rpmvalidator reported errors"
fi
echo "$out" | sed -n 's/^WARNING //p' | while IFS= read -r warning; do
    if ! grep -qF -- "$warning" doc/harbour-warnings.md; then
        echo "FAIL: undocumented validator warning: $warning"
        echo undocumented >> /tmp/lautta-undocumented
    fi
done
[ ! -f /tmp/lautta-undocumented ] || fail "undocumented validator warnings (doc/harbour-warnings.md)"

work=$(mktemp -d)
(cd "$work" && rpm2cpio "$OLDPWD/$rpm" | cpio -idm --quiet)
bin=$work/usr/bin/harbour-lautta
nm -D "$bin" | grep -qE ' T main$' || fail "main is not exported"
nm -D "$bin" | grep -q '__libc_start_main@GLIBC_2.34' || fail "__libc_start_main@GLIBC_2.34 not linked"
if readelf -d "$bin" | grep -E 'RPATH|RUNPATH'; then
    fail "binary carries a library search path"
fi
allowed="libc.so.6 libm.so.6 libpthread.so.0 libdl.so.2 librt.so.1 libgcc_s.so.1 libstdc++.so.6 \
libQt5Core.so.5 libQt5Gui.so.5 libQt5Qml.so.5 libQt5Quick.so.5 libQt5Multimedia.so.5 \
libsailfishapp.so.1 libsqlite3.so.0 libz.so.1 ld-linux-aarch64.so.1"
for needed in $(readelf -d "$bin" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p'); do
    case " $allowed " in
        *" $needed "*) echo "  needs $needed" ;;
        *) fail "links $needed, not in the allowed list" ;;
    esac
done
grep -q 'GNU LESSER GENERAL PUBLIC LICENSE' "$work/usr/share/harbour-lautta/LICENSE" ||
    fail "LGPL text not shipped in /usr/share/harbour-lautta/LICENSE"
grep -qE '^[0-9a-f]{64} ' "$work/usr/share/harbour-lautta/build" ||
    fail "checksum of the program not shipped in /usr/share/harbour-lautta/build"
grep -q '/usr/share/harbour-lautta/build' "$bin" ||
    fail "the program does not look at /usr/share/harbour-lautta/build"
size=$(stat -c %s "$bin")
[ "$size" -le 26214400 ] || fail "binary is $size bytes, over the 25 MB budget"

tls_align=$(readelf -lW "$bin" | awk '$1 == "TLS" { print $NF }')
[ $((tls_align)) -ge 128 ] || fail "TLS segment alignment is ${tls_align:-missing}, needs 128 (libhybris)"

sb2 -t "$TARGET" -m sdk-install -R zypper --non-interactive in --allow-unsigned-rpm "$rpm"
if sb2 -t "$TARGET" ldd /usr/bin/harbour-lautta | grep 'not found'; then
    fail "unresolved libraries"
fi

mkdir -p "$HOME/Documents"

qml_files=$(find "$PWD/tests/qml" \( -path '*/host' -o -path '*/canary' \) -prune -o -name 'tst_*.qml' -print | sort)
rm -rf "$PWD/qml"
cp -r "/srv/mer/targets/$TARGET/usr/share/harbour-lautta/qml" "$PWD/qml"
shipped=$(cd "/srv/mer/targets/$TARGET" && find usr/share/harbour-lautta/qml -name '*.qml' | sort | sed 's|^|/|')
jobs=${QML_JOBS:-$(nproc)}
share="$PWD/.qml-share"
rm -rf "$share"
mkdir -p "$share"
i=0
for file in $shipped; do
    echo "$file" >> "$share/$((i % jobs)).shipped"
    i=$((i + 1))
done
i=0
for file in $qml_files; do
    echo "$file" >> "$share/$((i % jobs)).tests"
    i=$((i + 1))
done
qml_check() {
    h=$1
    shift
    mkdir -p "$h/Documents" "$h/Downloads" "$h/Pictures"
    sb2 -t "$TARGET" env HOME="$h" QT_QPA_PLATFORM=minimal \
        /usr/bin/harbour-lautta --qml-check -I /usr/share/harbour-lautta/qml "$@"
}
k=0
while [ "$k" -lt "$jobs" ]; do
    (
        : > "$share/$k.log"
        if [ -f "$share/$k.shipped" ]; then
            set --
            while IFS= read -r file; do set -- "$@" "$file"; done < "$share/$k.shipped"
            qml_check "$share/$k.home" "$@" >> "$share/$k.log" 2>&1 || touch "$share/$k.failed"
        fi
        n=0
        if [ -f "$share/$k.tests" ]; then
            while read -r file; do
                n=$((n + 1))
                qml_check "$share/$k.$n.home" "$file" >> "$share/$k.log" 2>&1 || touch "$share/$k.failed"
            done < "$share/$k.tests"
        fi
    ) &
    k=$((k + 1))
done
wait
k=0
while [ "$k" -lt "$jobs" ]; do
    cat "$share/$k.log"
    [ ! -f "$share/$k.failed" ] || fail "QML check on the target (share $k, log above)"
    k=$((k + 1))
done
if qml_check "$share/canary.home" "$PWD/tests/qml/canary/tst_must_fail.qml" > "$share/canary.log" 2>&1; then
    cat "$share/canary.log"
    fail "QML check passed the canary test that reports a failure"
fi
crash="$share/crash"
mkdir -p "$crash/Documents" "$crash/Downloads" "$crash/Pictures"
sb2 -t "$TARGET" env HOME="$crash" QT_QPA_PLATFORM=minimal sh -c '
    /usr/bin/harbour-lautta --qml-check "$1" > "$2.out" 2> "$2.err" &
    pid=$!
    tries=0
    until grep -q "canary waits for its crash" "$2.err" || [ "$tries" -ge 120 ]; do
        tries=$((tries + 1))
        sleep 1
    done
    kill -SEGV "$pid"
    wait "$pid"' sh "$PWD/tests/qml/canary/waits_for_crash.qml" "$crash/log" || true
if ! grep -q '^CRASH   signal 11 in thread ' "$crash/log.err" || ! grep -q 'harbour-lautta(.*\[0x' "$crash/log.err"; then
    cat "$crash/log.out" "$crash/log.err"
    fail "QML check killed by SIGSEGV printed no backtrace"
else
    sed -n '/^CRASH/,$p' "$crash/log.err"
fi
home="$PWD/.qml-home"
rm -rf "$home"
mkdir -p "$home"
if ! sb2 -t "$TARGET" env HOME="$home" QT_QPA_PLATFORM=minimal \
        /usr/bin/harbour-lautta --qml-check -T /usr/share/harbour-lautta/translations \
        "$PWD/tests/translations/tst_english_plurals.qml"; then
    fail "English plural forms on the target"
fi
shipped_languages=$(rpm -qlp "$rpm" | grep -c '/translations/harbour-lautta-.*\.qm$' || true)
[ "$shipped_languages" -eq 39 ] || fail "RPM ships $shipped_languages language catalogues, not 39"
if ! sb2 -t "$TARGET" env HOME="$home" QT_QPA_PLATFORM=minimal LANG=fi_FI.UTF-8 LC_ALL=fi_FI.UTF-8 LANGUAGE=fi_FI \
        /usr/bin/harbour-lautta --qml-check -T /usr/share/harbour-lautta/translations \
        "$PWD/tests/translations/tst_reader_language.qml"; then
    fail "Finnish reader gets English on the target"
fi
if ! sb2 -t "$TARGET" env HOME="$home" QT_QPA_PLATFORM=minimal:enable_fonts \
        /usr/bin/harbour-lautta --qml-check -F /usr/share/harbour-lautta/fonts \
        "$PWD/tests/fonts/tst_bundled_font.qml"; then
    fail "bundled font on the target"
fi
rm -rf "$work" "$home" "$share"
exit $status
