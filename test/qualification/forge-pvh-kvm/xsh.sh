#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
# shellcheck source=common.sh
. "$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)/common.sh"
[ "$#" -eq 6 ] || fail 'usage: startup|sqlite|negative|okay|mismatch KERNEL KERNEL_SHA256 ARCHIVE ARCHIVE_SHA256 FRESH_PREFIX'
kind=$1 kernel=$2 ksha=$3 archive=$4 asha=$5 prefix=$6
case "$kind" in
    startup) args=' -- /startup.xsh';;
    sqlite) args=' -- /sqlite.xsh --database /tmp/settings.sqlite';;
    negative) args=;;
    okay) args=' -- /process-fs.xsh';;
    mismatch) args=' -- /process-fs.xsh --expected 8';;
    *) fail "unknown case: $kind";;
esac
[ ! -e "$prefix.serial" ] || fail "output exists: $prefix"
pin "$kernel" "$ksha"
pin "$archive" "$asha"
exit_status=$(kvm_vm "$prefix" 120 -kernel "$kernel" -initrd "$archive" \
    -append "console=ttyS0 earlycon loglevel=error panic=-1$args")
pin "$kernel" "$ksha"
pin "$archive" "$asha"
[ "$exit_status" -eq 0 ] || fail "$kind: QEMU exited $exit_status"
log=$prefix.norm
unique "$log" '[kernel] initramfs is ready'
case "$kind" in
    negative)
        grep -Fq 'neither an initramfs init nor a usable root filesystem was available' "$log" ||
            fail 'no missing init/rootfs diagnostic'
        absent "$log" 'running /init|^ready$|^1 rows updated$|^feature = enabled$';;
    startup|sqlite)
        unique "$log" '[kernel] running /init as the init process'
        grep -Fq 'The init process terminates with code 0' "$log" || fail 'init did not exit 0'
        if [ "$kind" = startup ]; then
            unique "$log" ready
        else
            unique "$log" '1 rows updated'
            unique "$log" 'feature = enabled'
            awk '/^1 rows updated$/{a=NR} /^feature = enabled$/{b=NR} END{exit !(a && b==a+1)}' "$log" ||
                fail 'SQLite lines are not consecutive'
        fi;;
    okay)
        unique "$log" '[kernel] running /init as the init process'
        unique "$log" ASTER_STEP4_SPAWN_REAP_7_0_EOF_OK
        unique "$log" ASTER_STEP4_CREATE_READ_RENAME_UNLINK_OK
        unique "$log" "$(printf '\tThe init process terminates with code 0')"
        absent "$log" 'AssertionError.Failed';;
    mismatch)
        unique "$log" '[kernel] running /init as the init process'
        grep -Fq 'assertion failed: status.exited_with(expected): evaluated to false' "$log" ||
            fail 'the deliberate status assertion did not fail'
        unique "$log" "$(printf '\tThe init process terminates with code 768')"
        absent "$log" ASTER_STEP4_;;
esac
printf 'PASS %s\n' "$kind"