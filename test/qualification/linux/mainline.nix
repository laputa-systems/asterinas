# SPDX-License-Identifier: MPL-2.0

let
  pin = builtins.fromJSON (builtins.readFile ./mainline.json);
  pkgs = import ../../../distro/nixpkgs.nix { };
  cross = pkgs.pkgsCross.gnu64;
in
cross.linuxManualConfig {
  pname = "asterinas-performance-linux";
  inherit (pin) version;
  src = cross.fetchurl {
    url = "https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/snapshot/linux-${pin.rev}.tar.gz";
    inherit (pin) sha256;
  };
  configfile = ./config;
  modDirVersion = pin.version;
  extraMakeFlags = [
    "KBUILD_BUILD_USER=asterinas"
    "KBUILD_BUILD_HOST=qualification"
  ];
}
