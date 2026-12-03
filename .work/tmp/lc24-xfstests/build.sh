set -eu
w=/asterinas/.work/tmp/lc24-xfstests
src=/asterinas/.work/wt/lc24-ext4-suites/test/initramfs/src/conformance/xfstests
x=/nix/store/biqwxi387kv5xdx9nmwy82cf4s68fsa7-xfstests
busy=/nix/store/g1l4zmkvr6wsmh26p67lpaxm6bxg5f99-busybox-x86_64-unknown-linux-gnu-1.37.0
stage=$w/stage
mkdir -p "$stage"/{dev,proc,sys,tmp,etc,var/tmp,opt/xfstests}
cd "$stage/opt/xfstests"
for entry in check common ltp randomize.awk src tools tests; do ln -sfn "$x/xfstests/$entry" "$entry"; done
cp -R "$src/ext4" .
cat "$src/ext2/prepare.sh" > ext4/prepare.common
ln -sfn prepare.common ext4/prepare.sh
runtime=$(awk '/^export PATH=/{print substr($0,13); exit}' "$x/xfstests/run_xfstests.sh")
test -n "$runtime"
sed "s|__RUNTIME_PATH__|$runtime|" "$src/run_xfstests.sh" > run_xfstests.sh
chmod +x run_xfstests.sh
ln -sfn "$busy/bin" "$stage/bin"
ln -sfn /proc/self/mounts "$stage/etc/mtab"
cat "$w/init" > "$stage/init"
chmod +x "$stage/init"
cd /
nix-store -qR "$x" "$busy" | cut -c2- | while read -r path; do find "$path" -print; done | cpio --quiet -o -H newc > "$w/guest.cpio"
cd "$stage"
find . -print | cpio --quiet -o -A -H newc -F "$w/guest.cpio"
gzip -1c "$w/guest.cpio" > "$w/guest.cpio.gz"
