#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

cd /test/process
sed -n '/^\.\/group_session$/,$p' run_test.sh > /tmp/process-rest.sh
echo "Running test in /test/process (from group_session)"
sh -e /tmp/process-rest.sh
echo "All test in /test/process passed."

for dir in $(find -L /test -mindepth 1 -maxdepth 1 -type d); do
    case "$dir" in
        /test/device|/test/fs|/test/hello_world|/test/intel_tdx|/test/io|/test/ipc|/test/memory|/test/network|/test/process) continue ;;
    esac
    if [ -x "$dir/run_test.sh" ]; then
        echo "Running test in $dir"
        (cd "$dir" && ./run_test.sh)
        echo "All test in $dir passed."
    fi
done

echo "Regression tail diagnostic completed."
