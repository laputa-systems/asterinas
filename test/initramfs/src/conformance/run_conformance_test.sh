#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

CONFORMANCE_TEST_SUITE=${CONFORMANCE_TEST_SUITE:-ltp}
LTP_DIR=/opt/ltp
GVISOR_DIR=/opt/gvisor
KSELFTEST_DIR=/opt/kselftest
PJDFSTEST_DIR=/opt/pjdfstest
XFSTESTS_DIR=/opt/xfstests

suite_device() {
    if [ -n "$1" ]; then
        printf '%s\n' "$1"
        return
    fi
    sys=/sys/block
    [ -d "$sys" ] || sys=/sys/class/block
    for dev in "$sys"/*; do
        for attr in "$dev/serial" "$dev/device/serial"; do
            if [ -r "$attr" ] && [ "$(cat "$attr")" = "$2" ]; then
                printf '/dev/%s\n' "${dev##*/}"
                return
            fi
        done
    done
    echo "Missing block device with serial $2" >&2
    return 1
}

if [ "${CONFORMANCE_TEST_SUITE}" = "ltp" ]; then
    echo "Running LTP syscall tests..."
    if ! "${LTP_DIR}/run_ltp_test.sh"; then
        echo "Error: LTP syscall tests failed." >&2
        exit 1
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "gvisor" ]; then
    echo "Running gVisor syscall tests..."
    if ! "${GVISOR_DIR}/run_gvisor_test.sh"; then
        echo "Error: gVisor syscall tests failed." >&2
        exit 2
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "kselftest" ]; then
    echo "Running Linux kernel selftest..."
    if ! "${KSELFTEST_DIR}/run_kselftest.sh"; then
        echo "Error: Linux kernel selftest failed." >&2
        exit 3
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "pjdfstest" ]; then
    if [ "${PJDFSTEST_FS_TYPE:-ext2}" = ext4 ]; then
        disk=$(suite_device "${XFSTESTS_TEST_DEV:-}" vxfstest) || exit 4
        mkdir -p /ext4 && mount -t ext4 "$disk" /ext4 || exit 4
    fi
    echo "Running pjdfstest..."
    if ! "${PJDFSTEST_DIR}/run_pjdfstest_test.sh"; then
        echo "Error: pjdfstest failed." >&2
        exit 4
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "xfstests" ]; then
    if [ "${XFSTESTS_FS_TYPE:-ext2}" = ext4 ]; then
        XFSTESTS_TEST_DEV=$(suite_device "${XFSTESTS_TEST_DEV:-}" vxfstest) || exit 5
        XFSTESTS_SCRATCH_DEV=$(suite_device "${XFSTESTS_SCRATCH_DEV:-}" vxfsscratch) || exit 5
        export XFSTESTS_TEST_DEV XFSTESTS_SCRATCH_DEV
    fi
    echo "Running xfstests..."
    if [ -n "${XFSTESTS_RUNLIST:-}" ]; then
        set -- -R "${XFSTESTS_RUNLIST:-}"
    else
        set --
    fi
    if ! "${XFSTESTS_DIR}/run_xfstests.sh" "$@"; then
        echo "Error: xfstests failed." >&2
        exit 5
    fi
else
    echo "Error: Unknown test suite '${CONFORMANCE_TEST_SUITE}'." >&2
    exit 6
fi

echo "All conformance tests passed."
exit 0
