#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

export PATH=/bin
mount -t sysfs sysfs /sys 2>/dev/null || mountpoint -q /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null || mountpoint -q /dev
export CONFORMANCE_TEST_SUITE="$1" CONFORMANCE_REPORT_DIR=/tmp/native
export PJDFSTEST_FS_TYPE=ext4 XFSTESTS_FS_TYPE=ext4 XFSTESTS_RUNLIST=short.list

status=0
/opt/run_conformance_test.sh || status=$?
cd "$CONFORMANCE_REPORT_DIR"

emit_report() {
    printf 'EXT4_REPORT_BEGIN %s\n' "$1"
    base64 "$2"
    printf 'EXT4_REPORT_END\n'
}

case "$CONFORMANCE_TEST_SUITE" in
pjdfstest)
    for report in */*.t.tap; do
        [ -f "$report" ] || exit 1
        emit_report "${report%.tap}" "$report"
    done
    ;;
xfstests)
    set -- ./*.xml
    [ "$#" = 1 ] && [ -f "$1" ] || exit 1
    emit_report xunit "$1"
    ;;
*) exit 2 ;;
esac
exit "$status"
