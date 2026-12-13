#!/bin/sh
set -eu
export LC_ALL=C
[ "$#" -eq 7 ] || exit 2
phase=$1; kernel=$2; initrd=$3; disk=$4; log=$5; ksha=$6; isha=$7
pin() { printf '%s  %s\n' "$2" "$1" | sha256sum -c >/dev/null; }
case "$disk" in /mnt/*.ext2) ;; *) exit 2;; esac
[ -f "$disk" ] && [ ! -L "$disk" ] && [ "$(stat -c %s "$disk")" -eq 16777216 ]
case "$phase" in
 write) ro=off; evidence=ASTER_XSH_DISK_WRITE_CLOSED_OK; mount=ASTER_XSH_EXT2_MOUNT_RW;;
 read) ro=on; evidence=ASTER_XSH_DISK_FRESH_BOOT_READ_OK; mount=ASTER_XSH_EXT2_MOUNT_RO;;
 blank) ro=on; evidence=ASTER_XSH_DISK_BLANK_READ_REJECTED; mount=ASTER_XSH_EXT2_MOUNT_RO;;
 *) exit 2;;
esac
qemu=/usr/bin/qemu-system-x86_64
pin "$qemu" 14c01e9bd3cb1e3d6266712906b3fc1ad943716b14cbc697fe4e426c59388e68
pin /usr/share/qemu/bios-256k.bin ae6f6aa973aaccc143f57aa960fb035fd9de4daee4ad0cd713322f8c259e7650
pin /usr/share/qemu/pvh.bin 918ff03a118615c2f4611a5df2d9496aabe099b5cfaaf69e544ebf973305d59d
pin "$kernel" "$ksha"; pin "$initrd" "$isha"
sha256sum "$kernel" "$initrd" "$disk" >"$log.inputs"
status=0
timeout -k 5 90 "$qemu" -accel tcg -machine q35 -cpu max -m 1024 -smp 1 \
 -display none -monitor none -serial stdio -nic none -no-reboot \
 -blockdev "node-name=witness-file,driver=file,filename=$disk,cache.direct=off,cache.no-flush=off,read-only=$ro" \
 -blockdev "node-name=witness-ext2,driver=raw,file=witness-file,read-only=$ro" \
 -device virtio-blk-pci,drive=witness-ext2,serial=xsh-clean-reboot,write-cache=off,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off \
 -kernel "$kernel" -initrd "$initrd" \
 -append "console=ttyS0 earlycon loglevel=error panic=-1 -- /persist.xsh --phase $phase" >"$log" 2>&1 || status=$?
printf '%s\n' "$status" >"$log.status"
[ "$status" -eq 0 ]
pin "$kernel" "$ksha"; pin "$initrd" "$isha"
sha256sum "$disk" >"$log.disk-after"
before=$(awk 'NR==3{print $1}' "$log.inputs")
after=$(awk '{print $1}' "$log.disk-after")
tr -d '\r' <"$log" >"$log.norm"
expect() { [ "$(grep -Fxc "$1" "$log.norm")" -eq 1 ]; }
expect '[kernel] running /init as the init process'
expect "$mount"; expect "$evidence"; expect ASTER_XSH_EXT2_UNMOUNT_OK
expect ASTER_XSH_EXT2_POWER_OFF_REQUEST
! grep -Eq 'Uncaught panic|poweroff unexpectedly returned|^err:' "$log.norm"
if [ "$phase" = write ]; then [ "$before" != "$after" ]; else [ "$before" = "$after" ]; fi
