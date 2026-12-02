# SPDX-License-Identifier: MPL-2.0

let
  pkgs = import ../../../distro/nixpkgs.nix { };
in
pkgs.e2fsprogs.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [ ./patches/e2fsprogs-journal-time.patch ];
})
