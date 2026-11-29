#!/bin/sh
# usage: run-regression.sh <lane-dir> <label>
lane=$(cd "$1" && pwd); label=$2
out=/Users/josh/repos/laputa-systems/asterinas/target/qualification/$(date -u +%Y%m%dT%H%M%SZ)-$label
mkdir -p "$out/build"; : >"$out/qemu.log"
echo "$out"
docker run --rm --privileged --name "asterinas-$label" -e LC_ALL=C -v "$lane":/root/asterinas -v "$out/build":/root/asterinas/test/initramfs/build -v "$out/qemu.log":/root/asterinas/qemu.log -v asterinas-qualification-nix:/nix -w /root/asterinas asterinas/dev:0.19.0-20261012 make run_kernel AUTO_TEST=regression ENABLE_KVM=0 CONSOLE=ttyS0 >"$out/console.log" 2>&1
rc=$?; echo "$rc" >"$out/exit"; exit $rc
