# SPDX-License-Identifier: MPL-2.0

let
  pkgs = import ../../../distro/nixpkgs.nix { };
in
pkgs.xfsprogs.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [ ./patches/xfsprogs-sort-xattrs.patch ];
})
