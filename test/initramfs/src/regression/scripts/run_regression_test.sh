#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

SCRIPT_DIR=/test
PART="${REGRESSION_TEST_PART:-all}"

case "$PART" in
    all | fs-network | rest) ;;
    *)
        echo "Error: unknown REGRESSION_TEST_PART: $PART"
        exit 1
        ;;
esac

for dir in $(find -L "${SCRIPT_DIR}" -mindepth 1 -maxdepth 1 -type d); do
    case "${dir##*/}" in
        fs | network) dir_part=fs-network ;;
        *) dir_part=rest ;;
    esac
    if [ "$PART" != all ] && [ "$PART" != "$dir_part" ]; then
        echo "Leaving $dir to part $dir_part"
    elif [ -x "${dir}/run_test.sh" ]; then
        echo "Running test in $dir"
        (cd "$dir" && ./run_test.sh)
        echo "All test in $dir passed."
    else
        echo "Skipping $dir (no executable TEST_SCRIPT)"
    fi
done

echo "All regression tests passed."
