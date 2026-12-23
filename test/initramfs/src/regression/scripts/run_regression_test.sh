#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

SCRIPT_DIR=/test
failed=0

(cd /test/security && ./capability/execve)
echo "CAPABILITY EXECVE PASSED"

for dir in $(find -L "${SCRIPT_DIR}" -mindepth 1 -maxdepth 1 -type d); do
    if [ -x "${dir}/run_test.sh" ]; then
        echo "Running test in $dir"
        if (cd "$dir" && ./run_test.sh); then
            echo "All test in $dir passed."
        else
            echo "DIRECTORY FAILED: $dir"
            failed=1
        fi
    else
        echo "Skipping $dir (no executable TEST_SCRIPT)"
    fi
done

[ "$failed" = 0 ]
echo "All regression tests passed."
