#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -u

case "$1" in
    "$PJDFSTEST_DIR"/tests/*) case_name=${1#"$PJDFSTEST_DIR"/tests/} ;;
    *) echo "Unexpected pjdfstest path: $1" >&2; exit 2 ;;
esac
report=$REPORT_DIR/$case_name.tap
mkdir -p "$(dirname "$report")" || exit 2
timeout --kill-after=10 "$TEST_TIMEOUT" /bin/sh "$1" > "$report"
status=$?
cat "$report" || exit 1
exit "$status"
