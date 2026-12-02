# SPDX-License-Identifier: MPL-2.0

let
  pkgs = import ../../../../distro/nixpkgs.nix { };
  pkgsX86 = import ../../../../distro/nixpkgs.nix { system = "x86_64-linux"; };
  gnu = pkgs.pkgsCross.gnu64;

  checkInterpreter = compiler: binary: loader: record: ''
    actual=$(${pkgs.patchelf}/bin/patchelf --print-interpreter ${binary})
    expected="${compiler.stdenv.cc.libc}/lib/${loader}"
    if [ "$actual" != "$expected" ]; then
      echo "${binary} interpreter $actual does not match libc $expected" >&2
      exit 1
    fi
    printf '%s\n' "$actual" > ${record}
  '';

  pthread = { compiler, lane, loader ? null, static ? false }:
    compiler.stdenv.mkDerivation {
      pname = "asterinas-c0-pthread-${lane}";
      version = "lc27-r1";
      src = ./.;
      nativeBuildInputs = [ compiler.stdenv.cc pkgs.patchelf ];
      dontConfigure = true;
      dontFixup = true;
      buildPhase = ''
        runHook preBuild
        "$CC" -O2 -Wall -Wextra -Werror -pthread ${if static then "-static -Wl,-Map=c0-pthread-link.map" else ""} \
          -DC0_LIBC=\"${lane}\" \
          -o c0-pthread-stress pthread-stress.c
        ${if static then ''
          libc_archive="${compiler.stdenv.cc.libc}/lib/libc.a"
          if ! grep -F "$libc_archive" c0-pthread-link.map >/dev/null; then
            echo "static musl link map does not reference $libc_archive" >&2
            exit 1
          fi
          if ${pkgs.patchelf}/bin/patchelf --print-interpreter ./c0-pthread-stress >/dev/null 2>&1; then
            echo "static musl executable unexpectedly has a program interpreter" >&2
            exit 1
          fi
          printf 'static-musl archive: %s\nno PT_INTERP\n' "$libc_archive" > libc-runtime.txt
        '' else checkInterpreter compiler "./c0-pthread-stress" loader "libc-runtime.txt"}
        runHook postBuild
      '';
      installPhase = ''
        runHook preInstall
        install -D -m 0755 c0-pthread-stress $out/bin/c0-pthread-stress
        install -D -m 0644 libc-runtime.txt $out/share/c0/libc-runtime.txt
        ${if static then ''install -D -m 0644 c0-pthread-link.map $out/share/c0/libc-link.map'' else ""}
        runHook postInstall
      '';
    };

  tmuxWorkload = gnu.stdenv.mkDerivation {
    pname = "asterinas-c0-tmux-supervisor";
    version = "lc27-r1";
    src = ./.;
    nativeBuildInputs = [ gnu.stdenv.cc pkgs.patchelf ];
    buildInputs = [ pkgsX86.tmux ];
    dontConfigure = true;
    dontFixup = true;
    buildPhase = ''
      runHook preBuild
      "$CC" -O2 -Wall -Wextra -Werror \
        -DC0_TMUX_PATH=\"${pkgsX86.tmux}/bin/tmux\" \
        -DC0_LIBC=\"glibc\" \
        -o c0-tmux-supervisor tmux-supervisor.c
      ${checkInterpreter gnu "./c0-tmux-supervisor" "ld-linux-x86-64.so.2" "supervisor-interpreter.txt"}
      ${checkInterpreter pkgsX86 "${pkgsX86.tmux}/bin/tmux" "ld-linux-x86-64.so.2" "tmux-interpreter.txt"}
      runHook postBuild
    '';
    installPhase = ''
      runHook preInstall
      install -D -m 0755 c0-tmux-supervisor $out/bin/c0-tmux-supervisor
      install -D -m 0644 supervisor-interpreter.txt $out/share/c0/supervisor-interpreter.txt
      install -D -m 0644 tmux-interpreter.txt $out/share/c0/tmux-interpreter.txt
      runHook postInstall
    '';
  };

  pthreadGlibc = pthread {
    compiler = gnu;
    lane = "glibc";
    loader = "ld-linux-x86-64.so.2";
  };
  pthreadMusl = pthread {
    compiler = pkgs.pkgsCross.gnu64.pkgsStatic;
    lane = "musl";
    static = true;
  };

  guestLayout = pkgs.runCommand "asterinas-c0-guest-layout-lc27-r1" { } ''
    mkdir -p $out/bin $out/qual/apps $out/etc $out/share
    ln -s ${pkgsX86.dash}/bin/dash $out/bin/sh
    ln -s ${pthreadGlibc}/bin/c0-pthread-stress $out/qual/apps/c0-pthread-glibc
    ln -s ${pthreadMusl}/bin/c0-pthread-stress $out/qual/apps/c0-pthread-musl
    ln -s ${tmuxWorkload}/bin/c0-tmux-supervisor $out/qual/apps/c0-tmux-supervisor-glibc
    ln -s ${pkgsX86.ncurses}/share/terminfo $out/share/terminfo
    printf '%s\n' 'root:x:0:0:root:/root:/bin/sh' > $out/etc/passwd
  '';
in
{
  pthread-glibc = pthreadGlibc;
  pthread-musl = pthreadMusl;
  tmux-supervisor-glibc = tmuxWorkload;
  guest-layout = guestLayout;
}
