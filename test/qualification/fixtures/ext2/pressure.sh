# SPDX-License-Identifier: MPL-2.0
set -eu

tools=$1
image=$2
staging=$(mktemp -d)
output_tmp=
cleanup() {
    rm -rf "$staging"
    if [ -n "$output_tmp" ]; then rm -f "$output_tmp"; fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
export LC_ALL=C SOURCE_DATE_EPOCH=0 E2FSPROGS_FAKE_TIME=1
printf 'lc06-adapter\n' > "$staging/marker.txt"
head -c 33554432 /dev/zero | tr '\000' P > "$staging/pressure.bin"
python3 - "$staging/victim.bin" <<'VICTIM'
import sys

with open(sys.argv[1], "wb") as stream:
    for page in range(1024):
        stream.write(page.to_bytes(8, "little") + bytes([page % 251]) * 4088)
VICTIM
truncate -s 48M "$staging/image"
"$tools/mkfs.ext2" -q -F -b 4096 -I 128 -U 6c636f36-6164-4070-7465-723031323334 \
    -E hash_seed=11111111-2222-3333-4444-555555555555 "$staging/image"
for name in marker.txt pressure.bin victim.bin; do
    "$tools/debugfs" -w -R "write $staging/$name /$name" "$staging/image"
    for field in atime ctime mtime; do
        "$tools/debugfs" -w -R "set_inode_field /$name $field @1" "$staging/image"
    done
done
"$tools/e2fsck" -fn "$staging/image"
output_tmp=$(mktemp "${image}.tmp.XXXXXXXX")
cp "$staging/image" "$output_tmp"
chmod 644 "$output_tmp"
mv "$output_tmp" "$image"
