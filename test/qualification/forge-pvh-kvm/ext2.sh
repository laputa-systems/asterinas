#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
# shellcheck source=common.sh
. "$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)/common.sh"
[ "$#" -eq 8 ] || fail 'usage: write|read|blank|noread ro|rw KERNEL KERNEL_SHA256 INITRD INITRD_SHA256 /mnt/DISK.ext2 FRESH_PREFIX'
phase=$1 device=$2 kernel=$3 ksha=$4 initrd=$5 isha=$6 disk=$7 prefix=$8
case "$phase:$device" in write:rw|read:ro|read:rw|blank:ro|noread:ro) ;; *) fail "unsupported phase/device: $phase $device";; esac
case "$disk" in /mnt/*.ext2) ;; *) fail 'scratch disk must be /mnt/*.ext2';; esac
[ -f "$disk" ] && [ ! -L "$disk" ] && [ "$(wc -c <"$disk")" -eq 16777216 ] || fail 'scratch disk must be a 16 MiB regular file'
[ ! -e "$prefix.serial" ] || fail "output exists: $prefix"
if [ "$device" = ro ]; then ro=on; else ro=off; fi
pin "$kernel" "$ksha"
pin "$initrd" "$isha"
before=$(sha256sum "$disk" | cut -d ' ' -f 1)
exit_status=$(kvm_vm "$prefix" 120 \
    -blockdev "node-name=witness-file,driver=file,filename=$disk,cache.direct=off,cache.no-flush=off,read-only=$ro" \
    -blockdev "node-name=witness-ext2,driver=raw,file=witness-file,read-only=$ro" \
    -device virtio-blk-pci,drive=witness-ext2,serial=xsh-clean-reboot,write-cache=off,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off \
    -trace enable=virtio_blk_handle_read -trace enable=virtio_blk_handle_write \
    -trace enable=virtio_blk_req_complete -trace enable=blk_co_pwritev -D "$prefix.trace" \
    -kernel "$kernel" -initrd "$initrd" \
    -append "console=ttyS0 earlycon loglevel=error panic=-1 -- /persist.xsh --phase $phase")
pin "$kernel" "$ksha"
pin "$initrd" "$isha"
after=$(sha256sum "$disk" | cut -d ' ' -f 1)
log=$prefix.norm
has() { if grep -Fxq -- "$1" "$log"; then echo yes; else echo no; fi; }
case "$phase" in
    write) data=ASTER_XSH_DISK_WRITE_CLOSED_OK;;
    read) data=ASTER_XSH_DISK_FRESH_BOOT_READ_OK;;
    blank) data=ASTER_XSH_DISK_BLANK_READ_REJECTED;;
    noread) data=ASTER_XSH_DISK_NOREAD_OK;;
esac
if [ "$(has ASTER_XSH_EXT2_UNMOUNT_OK)" = yes ]; then
    unmount=ok
else
    unmount=$(grep -m1 '^unmount ext2: ' "$log" | sed 's/^unmount ext2: //; s/ /_/g')
    unmount=${unmount:-absent}
fi
init=$(sed -n 's/.*The init process terminates with code \([0-9]*\).*/\1/p' "$log" | head -1)
if grep -Eq 'Uncaught panic|panicked' "$log"; then panic=yes; else panic=no; fi
[ "$before" = "$after" ] && disk=unchanged || disk=changed
requests=$(sed 's/^[0-9]*@[0-9.]*://' "$prefix.trace" | awk '
    { ev = $1; split("", kv); for (i = 2; i < NF; i += 2) kv[$i] = $(i + 1) }
    ev == "virtio_blk_handle_read" { kind[kv["req"]] = "READ"; reads++ }
    ev == "virtio_blk_handle_write" { kind[kv["req"]] = "WRITE"; writes++; spans = spans kv["sector"] "+" kv["nsectors"] "," }
    ev == "virtio_blk_req_complete" {
        k = (kv["req"] in kind) ? kind[kv["req"]] : "OTHER"; delete kind[kv["req"]]
        if (k == "OTHER") other++
        if (kv["status"] != 0) failed = failed k ":" kv["status"] ","
    }
    ev == "blk_co_pwritev" { backend++ }
    END { printf "reads=%d writes=%d write_spans=%s other=%d failed=%s backend_writes=%d", reads, writes, spans, other, failed, backend }')
printf 'phase=%s device=%s mount=%s data=%s unmount=%s poweroff=%s init=%s panic=%s qemu=%s disk=%s %s\n' \
    "$phase" "$device" "$(if [ "$(has ASTER_XSH_EXT2_MOUNT_RW)" = yes ]; then echo rw; elif [ "$(has ASTER_XSH_EXT2_MOUNT_RO)" = yes ]; then echo ro; else echo none; fi)" \
    "$(has "$data")" "$unmount" "$(has ASTER_XSH_EXT2_POWER_OFF_REQUEST)" "${init:-none}" "$panic" "$exit_status" "$disk" "$requests" |
    tee "$prefix.summary"