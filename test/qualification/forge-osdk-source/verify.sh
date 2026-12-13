#!/bin/bash
# SPDX-License-Identifier: MPL-2.0
# Run inside pinned Alpine. Diagnostic, no normal toolchain changes or VM boot.
set -euo pipefail
export LC_ALL=C
pin() { printf '%s  %s\n' "$1" "$2" | sha256sum -c -; }
src=/work/asterinas
path=/work/tc09/bin:/usr/bin:/bin:/usr/sbin:/sbin
cargo=/work/tc09/bin/cargo
rustc=/work/tc09/bin/rustc
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
case "${1:-}" in
 host)
  test "$#" = 1
  test ! -e /work/osdk-target/debug/cargo-osdk
  pin 581047db3fcbc3729c5749c5862428518612ff10ee2198f4da105fd4163f6f55 "$cargo"
  pin 5fcbc97a7f522e5fc88dfe5d9071139a13b1ac027b0d87cfe48dafd514660d31 "$rustc"
  pin 64b27fc01b5fc0d11a1ced141fb8ea3d8fec1041aef6058731ed0d3abc7445ad "$src/osdk/Cargo.lock"
  (
    cd "$src/osdk"
    env -i PATH="$path" HOME=/work/home CARGO_HOME=/work/cargo-home CARGO_BUILD_JOBS=5 \
      OSDK_LOCAL_DEV=1 CARGO_PROFILE_DEV_DEBUG=0 \
      "$cargo" build --locked --offline --target-dir /work/osdk-target
  )
  pin 34ccab2ab284bd550c484c3499a32f1745bf62dae830c2e25e5f2c5d34755b8e /work/osdk-target/debug/cargo-osdk
  ;;
 init)
  test "$#" = 2
  [[ $2 = /* && ! -e $2 ]]
  mkdir "$2"
  cd "$2"
  as --64 "$here/init.S" -o init.o
  ld -m elf_x86_64 -nostdlib -static init.o -o init
  python3 -I "$here/pack.py" init init.cpio.gz no-init.cpio.gz
  pin 461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486 init.cpio.gz
  pin 2e78a4d30ab22c942efc0399e6932c058fb67d318339171e6cc3bab64a237332 no-init.cpio.gz
  ;;
 capture)
  test "$#" = 1
  [[ ! -e /mnt/osdk && ! -e /mnt/cargo-target && ! -e /mnt/captured ]]
  pin 34ccab2ab284bd550c484c3499a32f1745bf62dae830c2e25e5f2c5d34755b8e /work/osdk-target/debug/cargo-osdk
  pin 461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486 /work/init.cpio.gz
  pin 27cd7bf576a92fa48a891c05988f52fac35b7374d5b9650d6b035e477c5d93a3 /work/linux_vdso/vdso_x86_64.so
  cmp "$src/.cargo/config.toml" /mnt/.cargo/config.toml
  mkdir /mnt/captured
  cd "$src"
  status=0
  env -i PATH="$path" HOME=/work/home CARGO_HOME=/work/cargo-home CARGO_BUILD_JOBS=4 \
      TMPDIR=/tmp LD_LIBRARY_PATH=/work/tc09/lib CARGO_TARGET_DIR=/mnt/cargo-target \
      CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 RUSTC="$rustc" \
      RUSTC_WRAPPER="$here/../forge-core-alloc-capture.sh" FORGE_SYSROOT_CAPTURE_DIR=/mnt/captured \
      VDSO_LIBRARY_DIR=/work/linux_vdso /work/osdk-target/debug/cargo-osdk osdk build \
      --target-arch x86_64 --boot-method vmm-direct --features pvh_boot \
      --initramfs /work/init.cpio.gz -o /mnt/osdk >/mnt/capture.log 2>&1 || status=$?
  test "$status" -ne 0
  grep -F 'exit status: 99' /mnt/capture.log >/dev/null
  pin 4507d7da1a39eb2e416070cbd8e29cf9b31023c7a7b801ccd20591925f181d17 /mnt/osdk/asterinas-run-base/Cargo.lock
  pin 3a79bddb3b2ee10dbfda8cd7307722399e615223a113a1a641ea50a68fd5c483 /mnt/osdk/asterinas-run-base/Cargo.toml
  pin 515b7f1d1943e7d8b9eb59b5194c02023bce5c9e021865ddf3ab6815327c833c /mnt/osdk/asterinas-run-base/x86_64.ld
  pin a4206872de7c829f95aa5f855f8d92bc5162b83a6debc468f7db22f22e8bbf04 /mnt/captured/core/argv.nul
  pin d9ed689e39209f1c6d0731889295e0f33848e631339490673fb762ca1a5996c2 /mnt/captured/compiler_builtins/argv.nul
  pin 5a820f99e6c99c91ce6d0052e6b8b9c6ec80491aaedc40c541f9d62416d98cca /mnt/captured/alloc/argv.nul
  echo 'PASS: exact source-built OSDK guest commands (intentional alloc stop); not a guest link or boot'
  ;;
 *) echo 'usage: verify.sh host | init ABS_NEW_OUT | capture' >&2; exit 2 ;;
esac
