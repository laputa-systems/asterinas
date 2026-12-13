#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
# shellcheck source=common.sh
. "$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)/common.sh"
[ "$#" -eq 5 ] || fail 'usage: KERNEL KERNEL_SHA256 INIT_ARCHIVE NO_INIT_ARCHIVE FRESH_OUT'
kernel=$1 ksha=$2 with_init=$3 without_init=$4 out=$5
marker=ASTERINAS_PVH_INIT_PID1_OK
pin "$kernel" "$ksha"
pin "$with_init" 461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486
pin "$without_init" 2e78a4d30ab22c942efc0399e6932c058fb67d318339171e6cc3bab64a237332
readelf -h -lW -nW "$kernel" >/dev/null || fail 'kernel ELF unreadable'
readelf -nW "$kernel" | grep -Eq 'Xen +0x00000004.*0x00000012' || fail 'missing Xen PVH entry note'
mkdir -m 700 "$out"
run_case() {
    prefix=$out/$1 archive=$2 expected=$3
    exit_status=$(kvm_vm "$prefix" 90 -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
        -kernel "$kernel" -initrd "$archive" \
        -append 'console=ttyS0 earlycon loglevel=error i8042.exist rdinit=/init')
    [ "$exit_status" -eq "$expected" ] || fail "$1: QEMU exited $exit_status (expected $expected)"
    unique "$prefix.norm" '[kernel] initramfs is ready'
    if [ "$expected" -eq 33 ]; then
        unique "$prefix.norm" '[kernel] running /init as the init process'
        unique "$prefix.norm" "$marker"
    else
        absent "$prefix.norm" "$marker"
        grep -Fq 'neither an initramfs init nor a usable root filesystem was available' "$prefix.norm" ||
            fail "$1: no missing init/rootfs diagnostic"
    fi
    printf '%s\t%s\n' "$1" "$exit_status" >>"$out/exit.tsv"
}
run_case init "$with_init" 33
run_case missing-init "$without_init" 65
pin "$kernel" "$ksha"
printf 'PASS: KVM PID 1 marker with QEMU exit 33; missing init rejected with exit 65 and no marker\n'