#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

test_dir=$(dirname "$0")
cd "$test_dir"

./mem
./pci
./cpu.sh

echo "All device model tests passed."
