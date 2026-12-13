#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# Replay an exact pinned capture; optionally remove or replace only stock builtins.
set -eu
export LC_ALL=C
die() { printf 'PVH linker replay: %s\n' "$*" >&2; exit 2; }
[ "$#" -eq 4 ] || [ "$#" -eq 6 ] ||
    die 'usage: CAPTURE MANIFEST_SHA256 BASELINE_ELF FRESH_OUT [--without-runtime | RUNTIME_ARCHIVE RUNTIME_SHA256]'
dir=$(realpath "$1")
sha() { sha256sum -- "$1" | cut -d ' ' -f 1; }
[ "$(sha "$dir/inputs.sha256")" = "$2" ] || die 'capture manifest hash differs'
baseline=$(realpath "$3")
[ "$(sha "$baseline")" = 34e18c3d7cfb741b112c8db8bbc8544bba05c016d8a1de90ab2d0e5167bda963 ] ||
    die 'not the exact previously booted mixed guest'
out=$4
mode=control
if [ "$#" -eq 6 ]; then
    if [ "$5:$6" = '--without-runtime:-' ]; then mode=without; else
        mode=candidate
        archive_sha=$6
        archive=$(realpath "$5")
        [ "$6" != '0846208dbcb73062d5a47114af46a54734e74fedca78f608459d0604fcbd2036' ] &&
            [ "$(sha "$archive")" = "$6" ] && [ "$(head -c 8 -- "$archive")" = '!<arch>' ] ||
            die 'not the exact reviewed native archive'
        [ "$(ar t "$archive")" = "$(printf '%s\n' reviewed-forge-memory.o reviewed-forge-division.o)" ] ||
            die 'unexpected candidate archive members'
    fi
fi
sha256sum -c "$dir/inputs.sha256" > /dev/null || die 'capture input moved or changed'
# A caller pins the reviewed archive/member hashes and performs independent
# final-code ownership/closure audit before any candidate can be booted.
# All validation is against regular archive inputs, not linker search flags.
umask 077
mkdir -- "$out" || die 'output directory must be fresh'
out=$(realpath "$out")
stock=$(cat "$dir/stock-runtime")
set --
while IFS= read -r arg; do
    case "$arg" in
        @OUTPUT@) arg="$out/raw.elf";;
        @RUNTIME@) case "$mode" in control) arg=$stock;; without) continue;; candidate) arg=$archive;; esac;;
    esac
    set -- "$@" "$arg"
done <"$dir/args"
cwd=$(cat "$dir/cwd")
linker=$(cat "$dir/linker")
PATH=$(cat "$dir/PATH")
LD_LIBRARY_PATH=$(cat "$dir/LD_LIBRARY_PATH")
export PATH LD_LIBRARY_PATH
printf '%s\0' "$@" >"$out/replay.argv.nul"
cd -- "$cwd"
if ! env -i LC_ALL=C PATH="$PATH" LD_LIBRARY_PATH="$LD_LIBRARY_PATH" "$linker" "$@" --dependency-file="$out/link.d" -Map="$out/link.map" --why-extract="$out/link.extract" --trace >"$out/link.trace" 2>&1; then
    rm -f -- "$out/raw.elf"
    if [ "$mode" = without ]; then
        sed -n 's/^rust-lld: error: undefined symbol: //p' "$out/link.trace" | sort -u >"$out/undefined"
        printf '%s\n' __divti3 __modti3 __udivti3 memcmp memcpy memmove memset strlen | cmp -s - "$out/undefined" ||
            die 'no-runtime negative did not report the exact eight roots'
        exit 0
    fi
    die 'pinned rust-lld replay failed (see link.trace)'
fi
[ "$mode" != without ] || die 'no-runtime link unexpectedly succeeded'
if [ "$mode" = control ]; then
    segment_hashes() {
        readelf -lW "$1" | awk '$1 == "LOAD" {print}' >"$2.load"
        [ "$(wc -l <"$2.load")" -eq 6 ] || die 'not the exact six expected PT_LOAD segments'
        while read -r kind offset va pa bytes rest; do
            head -c "$((offset + bytes))" "$1" | tail -c "$((bytes))" | sha256sum | cut -d ' ' -f 1
        done <"$2.load" >"$2.hashes"
    }
    segment_hashes "$baseline" "$out/baseline"
    segment_hashes "$out/raw.elf" "$out/raw"
    cmp -s "$out/baseline.load" "$out/raw.load" &&
        cmp -s "$out/baseline.hashes" "$out/raw.hashes" ||
        die 'replayed control does not exactly match original PT_LOAD bytes and geometry'
fi
sha256sum -c "$dir/inputs.sha256" > /dev/null || die 'link input changed during replay'
if [ "$mode" = candidate ]; then
    [ "$(sha "$archive")" = "$archive_sha" ] || die 'candidate archive changed during replay'
    grep -F -- "$archive(" "$out/link.trace" >/dev/null &&
        ! grep -F -- 'libcompiler_builtins-68b5b34057f62820.rlib' "$out/link.d" ||
        die 'archive replacement did not happen'
fi
sha256sum -- "$baseline" "$out/raw.elf" "$out/replay.argv.nul" "$out/link.d" "$out/link.map" "$out/link.extract" "$out/link.trace" >"$out/receipt.sha256"
