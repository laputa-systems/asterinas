set -eu
w=/asterinas/.work/tmp/lc24-pjd
src=/asterinas/.work/wt/lc24-ext4-suites/test/initramfs/src/conformance/pjdfstest
p=/nix/store/rp8bnhspaimfh1si92l0nrywr1k5bszd-pjdfstest-x86_64-unknown-linux-gnu-0.1
busy=/nix/store/g1l4zmkvr6wsmh26p67lpaxm6bxg5f99-busybox-x86_64-unknown-linux-gnu-1.37.0
stage=$w/stage
mkdir -p "$stage"/{dev,proc,sys,tmp,etc,opt,ext4}
test -d "$stage/opt/pjdfstest/tests" || cp -R "$p" "$stage/opt/pjdfstest"
chmod -R u+w "$stage/opt/pjdfstest"
cat "$src/conf" > "$stage/opt/pjdfstest/tests/conf"
cat "$src/runlists/ext4.list" > "$stage/opt/pjdfstest/runlists/ext4.list"
runtime=$(awk -F= '/^export PATH=/{print substr($0,13); exit}' "$p/run_pjdfstest_test.sh")
test -n "$runtime"
sed "s|__RUNTIME_PATH__|$runtime|" "$src/run_pjdfstest_test.sh" > "$stage/opt/pjdfstest/run_pjdfstest_test.sh"
cat "$src/capture-tap.sh" > "$stage/opt/pjdfstest/capture-tap.sh"
ln -sfn "$busy/bin" "$stage/bin"
cat "$w/init" > "$stage/init"
chmod +x "$stage/init"
cd /
nix-store -qR "$p" "$busy" | cut -c2- | while read -r path; do find "$path" -print; done | cpio --quiet -o -H newc > "$w/guest.cpio"
cd "$stage"
find . -print | cpio --quiet -o -A -H newc -F "$w/guest.cpio"
gzip -1c "$w/guest.cpio" > "$w/guest.cpio.gz"
