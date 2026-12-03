# SPDX-License-Identifier: MPL-2.0

let
  pkgs = import ../../../distro/nixpkgs.nix { };
  static = pkgs.pkgsCross.gnu64.pkgsStatic;
in
static.stdenv.mkDerivation {
  pname = "asterinas-qualification-probe";
  version = "lc07-r1";
  src = ./.;

  nativeBuildInputs = [ static.stdenv.cc ];

  dontConfigure = true;
  dontFixup = true;

  buildPhase = ''
    runHook preBuild
    "$CC" -O2 -static -Wall -Wextra -Werror -pthread -o probe probe.c lifecycle.c sync.c apps.c vfs-path.c memory.c locks-notify.c inet.c unix.c clocks.c diag.c identity.c tty.c reclaim.c dirty-writeback.c netconfig.c
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -D -m 0755 probe $out/init
    runHook postInstall
  '';
}
