#!/bin/sh
set -eu
export LC_ALL=C
kind=$1; kernel=$2; archive=$3; log=$4; ksha=$5
qemu=/usr/bin/qemu-system-x86_64
pin() { printf '%s  %s\n' "$2" "$1" | sha256sum -c >/dev/null; }
pin "$kernel" "$ksha"
pin "$qemu" 14c01e9bd3cb1e3d6266712906b3fc1ad943716b14cbc697fe4e426c59388e68
pin /usr/share/qemu/bios-256k.bin ae6f6aa973aaccc143f57aa960fb035fd9de4daee4ad0cd713322f8c259e7650
pin /usr/share/qemu/pvh.bin 918ff03a118615c2f4611a5df2d9496aabe099b5cfaaf69e544ebf973305d59d
case "$kind" in
 startup) args=' -- /startup.xsh';;
 sqlite) args=' -- /sqlite.xsh --database /tmp/settings.sqlite';;
 negative) args=;;
 *) exit 2;;
esac
status=0
timeout -k 5 90 "$qemu" -accel tcg -machine q35 -cpu max -m 1024 -smp 1 \
 -display none -monitor none -serial stdio -nic none -no-reboot \
 -kernel "$kernel" -initrd "$archive" \
 -append "console=ttyS0 earlycon loglevel=error panic=-1${args}" >"$log" 2>&1 || status=$?
printf '%s\n' "$status" >"$log.status"
[ "$status" = 0 ] || { echo "bad QEMU status: $status" >&2; exit 1; }
tr -d '\r' <"$log" >"$log.norm"
expect() { [ "$(grep -Fxc "$1" "$log.norm")" = 1 ]; }
expect '[kernel] initramfs is ready'
if [ "$kind" = negative ]; then
  grep -Fq 'neither an initramfs init nor a usable root filesystem was available' "$log.norm"
  ! grep -Eq 'running /init|^ready$|^1 rows updated$|^feature = enabled$' "$log.norm"
else
  expect '[kernel] running /init as the init process'
  grep -Fq 'The init process terminates with code 0' "$log.norm"
  case "$kind" in
    startup) expect 'ready';;
    sqlite)
      expect '1 rows updated'; expect 'feature = enabled'
      awk '/^1 rows updated$/{a=NR} /^feature = enabled$/{b=NR} END{exit !(a && b==a+1)}' "$log.norm";;
  esac
fi
