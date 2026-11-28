#!/bin/sh
# SPDX-License-Identifier: MPL-2.0

set -eu

source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
output_dir=$1
mkdir -p "$output_dir"

for probe in layout clone; do
    archive=$output_dir/$probe/archive
    mkdir -p "$archive/dev"
    gcc -static -O2 -Wall -Wextra -Werror -o "$archive/init" "$source_dir/$probe.c"
    if [ "$probe" = layout ]; then
        mkdir -p "$archive/proc" "$archive/sys"
        set -- dev proc sys init
    else
        set -- dev init
    fi
    (
        cd "$archive"
        TZ=UTC touch -t 197001010000 "$@"
        printf '%s\n' "$@" | cpio --reproducible -o -H newc > ../initramfs.cpio
    )
done

for variant in unconditional at-qemu-address at-ram-base at-text-offset; do
    case "$variant" in
        unconditional) set -- ;;
        at-qemu-address) set -- -DEXPECT_ADDRESS=0x40200000 ;;
        at-ram-base) set -- -DEXPECT_ADDRESS=0x70000000 ;;
        at-text-offset) set -- -DEXPECT_ADDRESS=0x70200000 -DEXPECT_EL1=1 -DEXPECT_FDT=1 ;;
    esac
    output=$output_dir/entry/$variant
    mkdir -p "$output"
    gcc -c "$@" "$source_dir/entry.S" -o "$output/entry.o"
    relocations=$(objdump -r "$output/entry.o")
    case "$relocations" in
        *R_AARCH64*) exit 1 ;;
    esac
    objcopy -O binary -j .text "$output/entry.o" "$output/Image"
done
