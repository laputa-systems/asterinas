#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

debugfs=$1
fixture=$2
output=$3
scratch=$4
block=$("$debugfs" -R 'bmap /marker.txt 0' "$fixture")
test "$block" -gt 0
dd if="$fixture" of="$scratch/replay-block" bs=4096 skip="$block" count=1
printf P | dd of="$scratch/replay-block" conv=notrunc
cp "$fixture" "$output.tmp"
{
    printf 'journal_open -c -v 3\n'
    printf 'journal_write -b %s %s/replay-block\n' "$block" "$scratch"
    printf 'journal_close\n'
} > "$scratch/replay-commands"
"$debugfs" -w -f "$scratch/replay-commands" "$output.tmp"
mv "$output.tmp" "$output"
