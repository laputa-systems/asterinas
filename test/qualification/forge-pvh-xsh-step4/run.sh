#!/bin/sh
set -eu
export LC_ALL=C
test "$#" = 6
kind=$1; kernel=$2; archive=$3; log=$4; ksha=$5; asha=$6
qemu=/usr/bin/qemu-system-x86_64
pin() { printf '%s  %s\n' "$2" "$1" | sha256sum -c >/dev/null; }
pin "$kernel" "$ksha"; pin "$archive" "$asha"
pin "$qemu" 14c01e9bd3cb1e3d6266712906b3fc1ad943716b14cbc697fe4e426c59388e68
pin /usr/share/qemu/bios-256k.bin ae6f6aa973aaccc143f57aa960fb035fd9de4daee4ad0cd713322f8c259e7650
pin /usr/share/qemu/pvh.bin 918ff03a118615c2f4611a5df2d9496aabe099b5cfaaf69e544ebf973305d59d
case "$kind" in okay) args='' ;; mismatch) args=' --expected 8';; *) exit 2;; esac
printf '%s\n' "$ksha" "$asha" >"$log.inputs"
status=0
timeout -k 5 90 "$qemu" -accel tcg -machine q35 -cpu max -m 1024 -smp 1 \
 -display none -monitor none -serial stdio -nic none -no-reboot \
 -kernel "$kernel" -initrd "$archive" \
 -append "console=ttyS0 earlycon loglevel=error panic=-1 -- /process-fs.xsh${args}" >"$log" 2>&1 || status=$?
printf '%s\n' "$status" >"$log.status"
[ "$status" -eq 0 ] || exit 1
pin "$kernel" "$ksha"; pin "$archive" "$asha"
tr -d '\r' <"$log" >"$log.norm"
expect() { [ "$(grep -Fxc "$1" "$log.norm")" -eq 1 ]; }
expect '[kernel] initramfs is ready'
expect '[kernel] running /init as the init process'
case "$kind" in
 okay)
  expect ASTER_STEP4_SPAWN_REAP_7_0_EOF_OK
  expect ASTER_STEP4_CREATE_READ_RENAME_UNLINK_OK
  expect "$(printf '\tThe init process terminates with code 0')"
  ! grep -Fq 'AssertionError.Failed' "$log.norm";;
 mismatch)
  grep -Fq 'assertion failed: status.exited_with(expected): evaluated to false' "$log.norm"
  expect "$(printf '\tThe init process terminates with code 768')"
  ! grep -Fq ASTER_STEP4_ "$log.norm";;
esac
