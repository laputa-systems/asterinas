# SPDX-License-Identifier: MPL-2.0

let
  pkgs = import ../../../../distro/nixpkgs.nix { };
  guest = import ../../../../test/initramfs/nix {
    target = "x86_64";
    enableConformanceTest = true;
  };
in
pkgs.runCommand "asterinas-ext4-suite-layout" { } ''
  mkdir -p "$out"/{etc,ext4,opt/xfstests,qual,sys,tmp,var/tmp}
  install -m 0755 ${./run.sh} "$out/qual/run-ext4-suite"
  install -m 0755 ${../../../../test/initramfs/src/conformance/run_conformance_test.sh} "$out/opt/run_conformance_test.sh"
  ln -s ${guest.busybox}/bin "$out/bin"
  cp -R ${../../../../test/initramfs/etc}/. "$out/etc/"
  ln -sfn /proc/self/mounts "$out/etc/mtab"
  ln -s ${guest.conformance.pjdfstest} "$out/opt/pjdfstest"
  for entry in ${guest.conformance.xfstests}/xfstests/*; do
    ln -s "$entry" "$out/opt/xfstests/"
  done
''
