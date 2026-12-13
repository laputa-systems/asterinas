#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# Opt-in rust-lld wrapper for the Asterinas x86-64 PVH guest link only.
set -eu
export LC_ALL=C
die() { printf 'forge-pvh-link: %s\n' "$*" >&2; exit 2; }
: "${PVH_RUST_LLD:?}" "${PVH_PROVIDER_ARCHIVE:?}" "${PVH_PROVIDER_SHA256:?}" \
    "${PVH_PROVIDER_MEMBER:?}" "${PVH_LINK_RECEIPT:?}"
plain() {
    case "$1" in ''|*[!a-zA-Z0-9_./+-]*) die "unsupported link path: $1";; esac
}
abs() {
    plain "$1"
    case "$1" in /*) ;; *) die "expected an absolute link path: $1";; esac
}
for path in "$PVH_RUST_LLD" "$PVH_PROVIDER_ARCHIVE" "$PVH_LINK_RECEIPT"; do abs "$path"; done
plain "$PVH_PROVIDER_MEMBER"
case "$PVH_PROVIDER_MEMBER" in */*) die 'unexpected archive member';; *.o) ;; *) die 'expected an object member';; esac
printf '%s\n' "$PVH_PROVIDER_SHA256" | grep -Eq '^[a-f0-9]{64}$' || die 'expected reviewed archive SHA-256'
# The stock target sysroot can supply a weak __addtf3 that would pass a
# presence-only check. Refuse the exact Nov 9 stock archive even if re-pinned.
[ "$PVH_PROVIDER_SHA256" != 0846208dbcb73062d5a47114af46a54734e74fedca78f608459d0604fcbd2036 ] ||
    die 'stock LLVM November 9 archive is not a Forge provider'
archive=$(realpath -e -- "$PVH_PROVIDER_ARCHIVE") || die 'cannot resolve reviewed archive'
plain "$archive"
sha() { sha256sum -- "$1" | cut -d ' ' -f 1; }
[ "$(sha "$archive")" = "$PVH_PROVIDER_SHA256" ] || die 'reviewed archive checksum mismatch'
[ "$(head -c 8 -- "$archive")" = '!<arch>' ] || die 'expected a regular archive, not a thin archive'
ar t "$archive" | awk -v m="$PVH_PROVIDER_MEMBER" '$0 == m {n++} END {exit n != 1}' ||
    die 'reviewed member missing or repeated'
[ -x "$PVH_RUST_LLD" ] || die 'missing pinned rust-lld'
case "${1:-}:${2:-}" in -flavor:gnu) shift 2;; esac
out= take_out=no
for arg do
    if [ "$take_out" = yes ]; then
        [ -z "$out" ] || die 'repeated output argument'
        plain "$arg"
        out=$arg
        take_out=no
        continue
    fi
    case "$arg" in
        -o) take_out=yes;;
        @*|--reproduce*|--dependency-file*|--why-extract*|-Map*|--Map*) die "unexpected external link-control argument: $arg";;
    esac
done
[ -n "$out" ] && [ "$take_out" = no ] && [ ! -e "$out" ] && [ ! -L "$out" ] ||
    die 'expected a fresh, explicit rustc output'
umask 077
mkdir -- "$PVH_LINK_RECEIPT" || die 'link receipt directory must be new'
receipt=$PVH_LINK_RECEIPT
ok=no
cleanup() { [ "$ok" = yes ] || rm -f -- "$out"; }
trap cleanup EXIT
trap 'exit 2' HUP INT TERM
# No source or Cargo default is changed. This pulls the provider into the
# qualification ELF without requiring a kernel workload that uses f128.
"$PVH_RUST_LLD" -flavor gnu \
    --undefined=__addtf3 --dependency-file="$receipt/link.d" -Map="$receipt/link.map" \
    --why-extract="$receipt/link.extract" --trace-symbol=__addtf3 "$@" \
    >"$receipt/link.trace" 2>&1 || { cat "$receipt/link.trace" >&2; die 'rust-lld failed'; }

# Parse only the pinned LLD single-target dependency layout. Require the
# complete list, not just the extracted members: a lazy competing archive may
# never appear in --trace-symbol or the link map.
awk -v target="$out:" '
    NR == 1 && $1 == target && $2 == "\\" && NF == 2 {ok = 1; next}
    ok && !end && NF == 1 {print $1; end = 1; next}
    ok && !end && NF == 2 && $2 == "\\" {print $1; next}
    ok && end && (NF == 0 || (NF == 1 && /:$/)) {next}
    {bad = 1}
    END {exit !(ok && end && !bad)}
' "$receipt/link.d" >"$receipt/link.inputs" || die 'unrecognized LLD dependency list'
: >"$receipt/provider.tsv"
while IFS= read -r path; do
    plain "$path"
    input=$(realpath -e -- "$path") || die "unavailable linker input: $path"
    plain "$input"
    [ -f "$input" ] || die "not a regular linker input: $path"
    case "$input" in
        */x86_64.ld) continue;; # Only the OSDK-generated linker script.
    esac
    # GNU nm supports regular Rust rlibs, including the metadata members.
    # Reject LTO inputs instead of silently relying on linker-plugin state.
    magic=$(od -An -tx1 -N8 "$input" | tr -d ' \n')
    case "$magic" in
        213c617263683e0a|7f454c46*) ;;
        *) die "unexpected non-native linker input: $path";;
    esac
    nm -g --defined-only --format=posix -- "$input" >"$receipt/nm.input" 2>"$receipt/nm.diagnostics" ||
        die "cannot inspect linker input: $path"
    # A regular archive may itself contain embedded bitcode or corrupt files.
    # The pinned Rust archives sometimes contain these two no-symbol metadata
    # members. No other diagnostics are harmless in this admission check.
    if grep -Ev '^nm: (lib\.rmeta|lib\.rmeta-link): no symbols$' "$receipt/nm.diagnostics" >&2; then
        die "unreadable member of linker input: $path"
    fi
    count=$(awk '$1 == "__addtf3" {n++} END {print n+0}' "$receipt/nm.input")
    [ "$count" -gt 0 ] || continue
    [ "$input" = "$archive" ] || die "competing __addtf3 definition in $path"
    [ "$count" -eq 1 ] || die 'expected exactly one __addtf3 in the admitted archive'
    printf '%s\t%s\n' "$path" "$PVH_PROVIDER_MEMBER" >>"$receipt/provider.tsv"
done <"$receipt/link.inputs"
[ "$(wc -l < "$receipt/provider.tsv")" -eq 1 ] || die 'admitted provider archive not unique in final link inputs'
provider=$(cut -f 1 "$receipt/provider.tsv")
owner="$provider($PVH_PROVIDER_MEMBER)"
address=$(awk -v owner="$owner" '
    $5 ~ /:\(/ {input = substr($5, 1, index($5, ":(") - 1)}
    NF == 5 && $5 == "__addtf3" {
        if (input != owner) wrong = 1
        n++; print $1
    }
    END {exit (n != 1 || wrong)}
' "$receipt/link.map") || die 'LLD did not assign __addtf3 to the exact reviewed member'
nm --defined-only --format=posix -- "$out" >"$receipt/elf.nm" || die 'cannot inspect final ELF'
awk -v addr="$address" '
    BEGIN {sub(/^0+/, "", addr)}
    $1 == "__addtf3" && $2 ~ /^[TtWw]$/ {
        n++; sub(/^0+/, "", $3); if ($3 == addr) match_addr++
    }
    END {exit !(n == 1 && match_addr == 1)}
' "$receipt/elf.nm" || die 'final ELF does not contain the admitted symbol at its map address'
[ "$(sha "$archive")" = "$PVH_PROVIDER_SHA256" ] || die 'reviewed archive changed during link'
sha256sum -- "$PVH_RUST_LLD" "$archive" "$out" "$receipt/link.d" "$receipt/link.map" \
    "$receipt/link.extract" "$receipt/link.trace" >"$receipt/verified.sha256"
rm -- "$receipt/nm.input" "$receipt/nm.diagnostics" "$receipt/elf.nm"
ok=yes
