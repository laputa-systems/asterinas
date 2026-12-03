# SPDX-License-Identifier: MPL-2.0
set -eu

tools=$1
image=$2
fixture_dir=$(dirname "$0")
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
python3 "$fixture_dir/pressure-data.py" seed "$staging"
truncate -s 48M "$staging/image"
"$tools/mkfs.ext2" -q -F -b 4096 -I 128 -U 6c636f36-6164-4070-7465-723031323334 \
    -E hash_seed=11111111-2222-3333-4444-555555555555 "$staging/image"
for name in marker.txt pressure.bin victim.bin writeback.bin; do
    "$tools/debugfs" -w -R "write $staging/$name /$name" "$staging/image"
    for field in atime ctime mtime; do
        "$tools/debugfs" -w -R "set_inode_field /$name $field @1" "$staging/image"
    done
done
"$tools/debugfs" -f "$staging/writeback-bmap.commands" "$staging/image" > "$staging/writeback-bmap"
python3 "$fixture_dir/pressure-data.py" writeback-map "$staging"
"$tools/debugfs" -w -R "write $staging/writeback-blocks.txt /writeback-blocks.txt" "$staging/image"
for field in atime ctime mtime; do
    "$tools/debugfs" -w -R "set_inode_field /writeback-blocks.txt $field @1" "$staging/image"
done
"$tools/debugfs" -f "$staging/writeback-bmap.commands" "$staging/image" > "$staging/writeback-bmap-final"
cmp "$staging/writeback-bmap" "$staging/writeback-bmap-final"
"$tools/debugfs" -R "dump /writeback-blocks.txt $staging/writeback-blocks-final" "$staging/image"
cmp "$staging/writeback-blocks.txt" "$staging/writeback-blocks-final"
"$tools/e2fsck" -fn "$staging/image"
output_tmp=$(mktemp "${image}.tmp.XXXXXXXX")
cp "$staging/image" "$output_tmp"
chmod 644 "$output_tmp"
mv "$output_tmp" "$image"
