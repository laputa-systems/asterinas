#!/bin/bash
# Offline replay of the separately sealed opt0 diagnostic link inputs.
set -euo pipefail
[[ $# == 7 ]] || { echo 'usage: ALPINE PROVISIONED_TOOLS WORKSPACE MEMORY_OBJ QUARTET_OBJ FRESH_LINK_OUTPUT AUDIT_SCRIPT' >&2; exit 2; }
alpine=$(realpath "$1"); tools=$(realpath "$2"); w=$(realpath "$3")
mem=$(realpath "$4"); div=$(realpath "$5"); audit=$(realpath "$7")
c=$w/link-capsule
mkdir -m 700 -- "$6"; out=$(realpath "$6")
lld=$tools/tc09/lib/rustlib/x86_64-unknown-linux-musl/bin/rust-lld
pin() { printf '%s  %s\n' "$2" "$1" | sha256sum -c --quiet; }
pin "$mem" cf6cd4444492d6369a7c75bf710e24e7b635e52e6449d2515d62bf2f7afa8139
pin "$div" 4f33f989d9ea85cd70528d7049e586152b16a78104e4b73b27662cdd31465f9d
pin "$lld" 60af7aeccb86fd2592997a17197ffd2d3f5e121a9d7953459d6825d0f70667e9
pin "$w/sysroot/libcore-2c2044010f3fdaf7.rlib" 28d50a021b9a91876852f8ce14090807a58094d00f5e6906a662c454f37cd804
pin "$w/sysroot/liballoc-4726be96f0d1a99a.rlib" 97dc449dd1e5ef5241b7b2b28a9514046cfe34f9a7def948d8f87b89ad1b280f
pin "$w/sysroot/libcompiler_builtins-ec5498c06180fc36.rlib" 7d379443662112d5b4cd8314051512927a0d7cbc21bfc0043f8b0a949dfef870
(cd "$c"; sha256sum -c --quiet SHA256SUMS)
[[ -z $(find "$c/replay-input/raw-dylibs" -mindepth 1 -print -quit) ]]
mkdir -p "$c/replay-output" "$out"/{memory,division}
touch "$out/memory/mem-forge.o" "$out/division/forge-i128-div-quartet.o"
bwrap --ro-bind "$alpine" / --ro-bind "$tools" /work --ro-bind "$c" /mnt \
  --ro-bind "$w/sysroot" /work/tc09/lib/rustlib/x86_64-unknown-none/lib \
  --bind "$out" /mnt/replay-output \
  --ro-bind "$mem" /mnt/replay-output/memory/mem-forge.o \
  --ro-bind "$div" /mnt/replay-output/division/forge-i128-div-quartet.o \
  --dev /dev --proc /proc --tmpfs /tmp \
  --chdir /mnt/guest-scratch/forge-native-pair.XXDpgonO/osdk/asterinas-run-base \
  --clearenv --setenv PATH /usr/bin:/bin --setenv LD_LIBRARY_PATH /work/tc09/lib \
  /bin/bash -euo pipefail -c '
    mapfile -d "" -t argv </mnt/replay-input/argv.nul
    exec /work/tc09/lib/rustlib/x86_64-unknown-linux-musl/bin/rust-lld "${argv[@]}" \
      /mnt/replay-output/memory/mem-forge.o /mnt/replay-output/division/forge-i128-div-quartet.o \
      -Map=/mnt/replay-output/kernel.map --dependency-file=/mnt/replay-output/kernel.deps \
      --why-extract=/mnt/replay-output/kernel.why
  ' >"$out/link.log" 2>&1
pin "$out/guest.raw.elf" 66410c1fac975b3c59ce7a5d158c097945b2a8c6521f0f3a7c9a7416019cb193
env -u PYTHONOPTIMIZE python3 "$audit" "$w" "$out" "$mem" "$div" | tee "$out/audit.log"
cp --reflink=auto "$out/guest.raw.elf" "$out/guest.pvh.elf"
printf '\003\000' | dd of="$out/guest.pvh.elf" bs=1 seek=18 conv=notrunc status=none
pin "$out/guest.pvh.elf" 33ea85a42856e90bc50b47458aa933222a4944aceff1e33fbd462ac97086db9b
sha256sum "$out/guest.raw.elf" "$out/guest.pvh.elf"
printf '%s\n' 'Link and provider audit complete; paired PVH/TCG is a separate gate.'
