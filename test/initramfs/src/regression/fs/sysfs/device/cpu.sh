#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

last_cpu=$(awk '$1 == "processor" { last = $3 } END { print last }' /proc/cpuinfo)
case "$last_cpu" in
    0) expected=0 ;;
    ''|*[!0-9]*) exit 1 ;;
    *) expected=0-$last_cpu ;;
esac
possible=$(cat /sys/devices/system/cpu/possible)
test "$possible" = "$expected"
