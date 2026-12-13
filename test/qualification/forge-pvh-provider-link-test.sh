#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# Native x86-64 link controls with the same rust-lld as the OSDK guest.
set -eu
lld=$(realpath "$1")
stock=$(realpath "$2")
gate=$(realpath "$(dirname "$0")/forge-pvh-provider-link.sh")
d=$(mktemp -d "${3:-/tmp}/forge-pvh-link-controls.XXXXXX")
printf 'Link controls: %s\n' "$d"
cd "$d"
printf '.text\n.globl _start\n_start: ret\n' | as --64 -o root.o
for candidate in approved decoy; do
    printf '.section .text.%s,"ax"\n.weak __addtf3\n.type __addtf3,@function\n__addtf3: ret\n' "$candidate" |
        as --64 -o "$candidate.o"
    ar rcs "$candidate.a" "$candidate.o"
done
approved=$(sha256sum approved.a | cut -d ' ' -f 1)
expected_stock=0846208dbcb73062d5a47114af46a54734e74fedca78f608459d0604fcbd2036
[ "$(sha256sum "$stock" | cut -d ' ' -f 1)" = "$expected_stock" ]
export PVH_RUST_LLD="$lld" PVH_PROVIDER_ARCHIVE="$d/approved.a" PVH_PROVIDER_MEMBER=approved.o
export PVH_PROVIDER_SHA256="$approved"
invoke() {
    case_id=$1; shift
    PVH_LINK_RECEIPT="$d/$case_id" "$gate" -flavor gnu -static --gc-sections -e _start \
        root.o "$@" -o "$case_id.elf" >"$case_id.log" 2>&1
}
expect_failure() {
    label=$1; why=$2; shift 2
    if invoke "$label" "$@"; then
        printf 'expected rejection of %s\n' "$label" >&2
        exit 1
    fi
    grep -F "$why" "$label.log"
    test ! -e "$label.elf"
    test ! -e "$label/verified.sha256"
}
invoke only-approved approved.a
sha256sum -c only-approved/verified.sha256
expect_failure no-provider 'admitted provider archive not unique'
expect_failure picked-decoy 'competing __addtf3 definition in decoy.a' decoy.a approved.a
expect_failure lazy-decoy 'competing __addtf3 definition in decoy.a' approved.a decoy.a
! grep -Fq 'decoy.a' lazy-decoy/link.trace
expect_failure lazy-stock 'competing __addtf3 definition' approved.a "$stock"
! grep -Fq "$stock" lazy-stock/link.trace
PVH_PROVIDER_ARCHIVE="$stock" PVH_PROVIDER_SHA256="$expected_stock" \
    expect_failure re-pinned-stock 'stock LLVM November 9 archive is not a Forge provider' "$stock"
PVH_PROVIDER_MEMBER=absent.o expect_failure missing-member 'reviewed member missing or repeated' approved.a
PVH_PROVIDER_SHA256="$expected_stock" \
    expect_failure known-stock-digest 'stock LLVM November 9 archive is not a Forge provider' approved.a
PVH_PROVIDER_SHA256=0000000000000000000000000000000000000000000000000000000000000000 \
    expect_failure wrong-digest 'reviewed archive checksum mismatch' approved.a
printf 'Final provider link controls passed (one positive and eight refusals).\n'
