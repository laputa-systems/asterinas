#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
export LC_ALL=C
fail() { printf 'ext2 matrix: %s\n' "$*" >&2; exit 1; }
[ "$#" -eq 8 ] || fail 'usage: KERNEL KERNEL_SHA256 INITRD INITRD_SHA256 NOREAD_INITRD NOREAD_SHA256 BLANK_SEED FRESH_OUT'
kernel=$1 ksha=$2 initrd=$3 isha=$4 noread=$5 nsha=$6 seed=$7 out=$8
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
for tool in cmp debugfs e2fsck sha256sum; do
    command -v "$tool" >/dev/null || fail "missing $tool"
done
[ "$(sha256sum "$seed" | cut -d ' ' -f 1)" = 179e506b7cd3063720ebeb2b70278ca48119711f6459cfe2cbe487563dde660a ] ||
    fail 'blank seed is not the pinned synthetic image'
case "$out" in /mnt/*) ;; *) fail 'output must be under the disposable /mnt scratch';; esac
mkdir -m 700 "$out"
cp "$seed" "$out/written.ext2"
cp "$seed" "$out/blank.ext2"
boot() { sh "$here/ext2.sh" "$1" "$2" "$kernel" "$ksha" "$3" "$4" "$5" "$out/$6"; }
expect() {
    case " $(cat "$out/$1.summary") " in *" $2 "*) printf 'ok   %s %s\n' "$1" "$2";; *) printf 'FAIL %s %s\n' "$1" "$2"; status=1;; esac
}
status=0
boot write rw "$initrd" "$isha" "$out/written.ext2" writer
expect writer mount=rw; expect writer data=yes; expect writer unmount=ok; expect writer poweroff=yes
expect writer panic=no; expect writer qemu=0; expect writer disk=changed
if e2fsck -fn "$out/written.ext2" >"$out/writer.e2fsck" 2>&1; then
    printf 'ok   writer e2fsck-fn\n'
else
    printf 'FAIL writer e2fsck-fn\n'
    status=1
fi
cp "$out/written.ext2" "$out/clone.ext2"
sha256sum "$out/written.ext2" >"$out/written.sha256"
boot read ro "$initrd" "$isha" "$out/written.ext2" reader
expect reader mount=ro; expect reader data=yes; expect reader unmount=ok; expect reader poweroff=yes
expect reader writes=0; expect reader disk=unchanged; expect reader panic=no; expect reader qemu=0
boot blank ro "$initrd" "$isha" "$out/blank.ext2" blank
expect blank mount=ro; expect blank data=yes; expect blank unmount=ok; expect blank poweroff=yes
expect blank writes=0; expect blank disk=unchanged; expect blank qemu=0
boot noread ro "$noread" "$nsha" "$out/written.ext2" noread
expect noread mount=ro; expect noread data=yes; expect noread unmount=ok; expect noread poweroff=yes
expect noread writes=0; expect noread disk=unchanged; expect noread panic=no; expect noread qemu=0
boot read rw "$initrd" "$isha" "$out/clone.ext2" clone-reader
expect clone-reader mount=ro; expect clone-reader data=yes; expect clone-reader unmount=ok; expect clone-reader poweroff=yes
expect clone-reader writes=0; expect clone-reader disk=unchanged; expect clone-reader panic=no; expect clone-reader qemu=0
if cmp -l "$out/written.ext2" "$out/clone.ext2" >"$out/clone.cmp"; then
    printf 'ok   clone-reader bytes-unchanged\n'
else
    printf 'FAIL clone-reader bytes-unchanged\n'
    status=1
fi
debugfs -R 'stat /xsh-clean-reboot.bin' "$out/written.ext2" >"$out/written.stat" 2>&1
debugfs -R 'stat /xsh-clean-reboot.bin' "$out/clone.ext2" >"$out/clone.stat" 2>&1
debugfs -R 'imap /xsh-clean-reboot.bin' "$out/written.ext2" >"$out/record.imap" 2>&1
printf 'reader:       %s\n' "$(cat "$out/reader.summary")"
printf 'noread:       %s\n' "$(cat "$out/noread.summary")"
printf 'clone-reader: %s\n' "$(cat "$out/clone-reader.summary")"
printf 'clone bytes changed: %s\n' "$(wc -l <"$out/clone.cmp")"
printf 'clone byte offsets (decimal, octal old new): %s\n' "$(tr '\n' ';' <"$out/clone.cmp")"
printf 'record inode location: %s\n' "$(tr -s '\t\n' '  ' <"$out/record.imap")"
printf 'written atime: %s\n' "$(grep -E '^ *atime:' "$out/written.stat")"
printf 'clone atime:   %s\n' "$(grep -E '^ *atime:' "$out/clone.stat")"
exit "$status"