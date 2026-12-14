#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
# shellcheck source=common.sh
. "$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)/common.sh"
[ "$#" -eq 6 ] || fail 'usage: okay|mismatch KERNEL KERNEL_SHA256 ARCHIVE ARCHIVE_SHA256 FRESH_PREFIX'
kind=$1 kernel=$2 ksha=$3 archive=$4 asha=$5 prefix=$6
cases=$here/../forge-pvh-xsh-workload/cases.txt
mismatched=exact::startup
orphan=pid1::orphan
case "$kind" in
    okay) args=;;
    mismatch) args=" --corrupt $mismatched";;
    *) fail "unknown case: $kind";;
esac
[ ! -e "$prefix.serial" ] || fail "output exists: $prefix"
[ ! -e "$prefix-orphan.serial" ] || fail "output exists: $prefix-orphan"
boot() {
    kvm_vm "$2" "$3" -kernel "$kernel" -initrd "$archive" \
        -append "console=ttyS0 earlycon loglevel=error panic=-1 PATH=/bin:/usr/bin -- /w/driver.xsh --phase $1$args"
}
pin "$kernel" "$ksha"
pin "$archive" "$asha"
exit_status=$(boot cases "$prefix" 900)
if [ "$kind" = okay ]; then
    orphan_status=$(boot orphan "$prefix-orphan" 120) || orphan_status=none
fi
pin "$kernel" "$ksha"
pin "$archive" "$asha"
[ "$exit_status" -eq 0 ] || fail "$kind: QEMU exited $exit_status"
log=$prefix.norm
grep '^ASTER_XSH_WL_' "$log" >"$prefix.cases" || true
total=$(grep -c . "$cases")
status=0
while IFS= read -r id; do
    verdict=PASS
    source=$log
    if [ "$id" = "$orphan" ]; then
        [ "$kind" = okay ] || continue
        source=$prefix-orphan.norm
        [ -e "$source" ] || source=$prefix-orphan.serial
    elif [ "$kind" = mismatch ] && [ "$id" = "$mismatched" ]; then
        verdict=FAIL
    fi
    count=$(tr -d '\r' <"$source" | grep -c "^ASTER_XSH_WL_$verdict $id " || true)
    if [ "$count" -ne 1 ]; then
        printf 'missing %s %s (%s lines)\n' "$verdict" "$id" "$count" >&2
        status=1
    fi
done <"$cases"
[ "$status" -eq 0 ] || fail "$kind: case markers did not match $cases"
unique "$log" '[kernel] initramfs is ready'
unique "$log" '[kernel] running /init as the init process'
others=$((total - 1))
if [ "$kind" = okay ]; then
    [ "$orphan_status" = 0 ] || fail "orphan: QEMU did not exit cleanly ($orphan_status)"
    unique "$log" "ASTER_XSH_WL_SUMMARY passed=$others failed=0 skipped=0 total=$others"
    unique "$log" "$(printf '\tThe init process terminates with code 0')"
    unique "$prefix-orphan.norm" "ASTER_XSH_WL_SUMMARY passed=1 failed=0 skipped=0 total=1"
    unique "$prefix-orphan.norm" "$(printf '\tThe init process terminates with code 0')"
    absent "$log" '^ASTER_XSH_WL_(FAIL|SKIP) '
    absent "$log" 'AssertionError|assertion failed|panicked'
    absent "$prefix-orphan.norm" 'AssertionError|assertion failed|panicked'
else
    unique "$log" "ASTER_XSH_WL_SUMMARY passed=$((others - 1)) failed=1 skipped=0 total=$others"
    unique "$log" "$(printf '\tThe init process terminates with code 256')"
    absent "$log" "^ASTER_XSH_WL_PASS $mismatched "
fi
printf 'PASS %s %s cases\n' "$kind" "$total"
