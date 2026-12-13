#!/bin/bash
# SPDX-License-Identifier: MPL-2.0
# Isolated qualification only. No ordinary Cargo/default toolchain change.
set -euo pipefail
export LC_ALL=C
die() { printf 'native-pair guest: %s\n' "$*" >&2; exit 2; }
disk_kib() { df -Pk "$1" | awk 'NR==2 {print $4}'; }
budget() {
    local got
    got=$(disk_kib "$1")
    [[ $got =~ ^[0-9]+$ ]] || die 'cannot measure scratch free space'
    if (( got < $2 )); then die "scratch has $got KiB free, needs $2 KiB"; fi
    printf '%s\n' "$got"
}
pin() {
    [[ -f $1 && $(sha256sum "$1" | cut -d' ' -f1) == "$2" ]] ||
        die "wrong pinned input: $1"
}
safe_path() {
    [[ $1 =~ ^/[a-zA-Z0-9_./+-]+$ && -e $1 ]] || die "invalid input path: $1"
    realpath "$1"
}

stdlib=/work/tc09/lib/rustlib/x86_64-unknown-none/lib
core=$stdlib/libcore-2c2044010f3fdaf7.rlib
alloc=$stdlib/liballoc-4726be96f0d1a99a.rlib
carrier=$stdlib/libcompiler_builtins-ec5498c06180fc36.rlib
rustc=/work/tc09/bin/rustc
cargo=/work/tc09/bin/cargo
lld=/work/tc09/lib/rustlib/x86_64-unknown-linux-musl/bin/rust-lld

check_sysroot() {
    pin "$core" 28d50a021b9a91876852f8ce14090807a58094d00f5e6906a662c454f37cd804
    pin "$stdlib/libcore-2c2044010f3fdaf7.rmeta" 112c5e597fb034b6ea713ca1d8c8549b273e086dd669f04bd86c81499e8f895d
    pin "$alloc" 97dc449dd1e5ef5241b7b2b28a9514046cfe34f9a7def948d8f87b89ad1b280f
    pin "$stdlib/liballoc-4726be96f0d1a99a.rmeta" 9c5097e9695c4aafc78d2d1b844fc3185820c8f152af93d82c0e6c2013ba3669
    pin "$carrier" 7d379443662112d5b4cd8314051512927a0d7cbc21bfc0043f8b0a949dfef870
    [[ $(find "$stdlib" -mindepth 1 -maxdepth 1 | wc -l) == 5 ]] ||
        die 'diagnostic guest sysroot has unapproved files'
}

guest_cargo() {
    if [[ ${1:-} == metadata ]]; then exec "$cargo" "$@"; fi
    [[ $(pwd -P) == "$Q_RUN/osdk/asterinas-run-base" ]] || die 'unexpected Cargo working directory'
    [[ $# == 10 && $1 == build && $2 == --features && $3 == pvh_boot &&
       $4 == --target && $5 == x86_64-unknown-none && $6 == --target-dir &&
       $7 == "$Q_RUN/target" && $8 == -Zbuild-std=core,alloc,compiler_builtins &&
       $9 == -Zbuild-std-features=compiler-builtins-mem && ${10} == --profile=dev ]] ||
        die 'unexpected OSDK-generated guest Cargo argv'
    [[ $RUSTC == "$rustc" && -z ${RUSTC_WRAPPER:-} && -z ${RUSTC_WORKSPACE_WRAPPER:-} &&
       -z ${CARGO_ENCODED_RUSTFLAGS:-} && -z ${__FORGE_LLVM_CODEGEN:-} &&
       $CARGO_TARGET_DIR == "$Q_RUN/target" && $CARGO_INCREMENTAL == 0 ]] ||
        die 'unexpected compiler environment'
    local rf=${RUSTFLAGS:-} path dep rel
    while [[ $rf == ' '* ]]; do rf=${rf# }; done
    [[ $rf == '-C link-arg=-Tx86_64.ld -C relocation-model=static -C relro-level=off -C force-unwind-tables=yes --check-cfg cfg(ktest) -C no-redzone=y -C target-feature=+ermsb' ]] ||
        die 'OSDK guest flags changed'
    for dep in asterinas ostd osdk-frame-allocator osdk-heap-allocator; do
        path=$(awk -v sec="[dependencies.$dep]" '/^\[/ {insec=($0==sec);next} insec && /^path = "/ {sub(/^path = "/,"");sub(/"$/,"");print}' Cargo.toml)
        case "$dep" in
            asterinas) rel=kernel;;
            ostd) rel=ostd;;
            osdk-frame-allocator) rel=osdk/deps/frame-allocator;;
            osdk-heap-allocator) rel=osdk/deps/heap-allocator;;
        esac
        [[ $(safe_path "$path") == "$Q_REPO/$rel" ]] ||
            die "unexpected generated dependency path: $dep"
    done
    # OSDK writes its manifest and linker script, not the resolved lock.
    # Supply only the exact historical guest lock to a fresh generated dir.
    if [[ ! -e Cargo.lock ]]; then cp "$Q_RESOLVED_LOCK" Cargo.lock; fi
    pin Cargo.lock 4507d7da1a39eb2e416070cbd8e29cf9b31023c7a7b801ccd20591925f181d17
    pin Cargo.toml 3a79bddb3b2ee10dbfda8cd7307722399e615223a113a1a641ea50a68fd5c483
    pin x86_64.ld 515b7f1d1943e7d8b9eb59b5194c02023bce5c9e021865ddf3ab6815327c833c
    mkdir "$Q_RUN/forward" || die 'more than one OSDK guest Cargo build'
    sha256sum Cargo.lock Cargo.toml x86_64.ld >"$Q_RUN/forward/same-input.sha256"
    printf '%s\0' "$@" >"$Q_RUN/forward/original-argv.nul"
    set -- "$1" "$2" "$3" "$4" "$5" "$6" "$7" "${10}" --locked
    printf '%s\0' "$@" >"$Q_RUN/forward/forwarded-argv.nul"
    # The component proc macro runs host-only cargo metadata. Do not
    # leak guest codegen into its Rustc capability probe.
    [[ -z ${CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS:-} ]] || die 'competing target flags'
    unset RUSTFLAGS
    export CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS="$rf -Zcodegen-backend=$Q_PLUGIN -Clinker=$Q_RUN/bin/pvh-linker"
    export RUSTC_WRAPPER="$Q_RUN/bin/record-rustc"
    "$cargo" "$@"
    sha256sum -c "$Q_RUN/forward/same-input.sha256" >/dev/null
    touch "$Q_RUN/forward/completed"
}

record_rustc() {
    local real=$1 arg prev= crate= target= seen=0 receipt
    [[ $real == "$rustc" ]] || die 'Cargo selected a different rustc'
    shift
    for arg in "$@"; do
        case "$prev" in
            --target) target=$arg;;
            --crate-name) crate=$arg;;
        esac
        case "$arg" in
            --target=*) target=${arg#*=};;
            -Zcodegen-backend=*) [[ $arg == "-Zcodegen-backend=$Q_PLUGIN" ]] || die 'competing backend'; ((seen+=1));;
            -Cincremental=*|incremental=*) die 'unexpected incremental codegen';;
        esac
        prev=$arg
    done
    if [[ $target == x86_64-unknown-none && -n $crate && $crate != ___ ]]; then
        [[ $crate =~ ^[a-zA-Z0-9_]+$ && $crate != core && $crate != alloc && $crate != compiler_builtins &&
           $seen == 1 && $FORGE_NO_LLVM_FALLBACK == 1 ]] || die "unexpected guest compiler dispatch: $crate"
        budget "$Q_RUN" 524288 >/dev/null
        receipt=$(mktemp -d "$Q_RUN/rustc/$crate.XXXXXXXX")
        printf '%s\0' "$real" "$@" >"$receipt/argv.nul"
        pwd -P >"$receipt/cwd"
        "$real" "$@"
        touch "$receipt/completed"
        return
    fi
    [[ $seen == 0 || $target == x86_64-unknown-none ]] || die 'Forge backend leaked to host target'
    exec "$real" "$@"
}

allow_link_file() {
    local f
    f=$(realpath "$1")
    case "$f" in
        "$core"|"$alloc"|"$carrier"|"$Q_MEM"|"$Q_DIV") ;;
        "$Q_RUN/target/"*.rlib|"$Q_RUN/target/"*.o|"$Q_RUN/target/"*.a|"$Q_RUN/tmp/"*.o)
            case "${f##*/}" in
                libcore-*|liballoc-*|libcompiler_builtins-*|libgcc*|libclang_rt*) die "unapproved runtime: $f";;
            esac;;
        "$Q_RUN/osdk/asterinas-run-base/x86_64.ld") ;;
        *) die "unexpected final linker input: $f";;
    esac
}

pvh_linker() {
    local arg prev= out= ct_core=0 ct_alloc=0 ct_carrier=0 f tag sym matches
    [[ $(pwd -P) == "$Q_RUN/osdk/asterinas-run-base" ]] || die 'link outside OSDK-generated base'
    [[ ${1:-} == -flavor && ${2:-} == gnu ]] || die 'unexpected linker flavor'
    for arg in "$@"; do
        if [[ $prev == -o ]]; then out=$arg; prev=; continue; fi
        case "$arg" in
            "$core") ((ct_core+=1));;
            "$alloc") ((ct_alloc+=1));;
            "$carrier") ((ct_carrier+=1));;
            @*|-l*|*.so|*.so.*|*.bc|--plugin*) die "unapproved link directive: $arg";;
            *.rlib|*.a|*.o) allow_link_file "$arg";;
        esac
        prev=$arg
    done
    [[ $ct_core == 1 && $ct_alloc == 1 && $ct_carrier == 1 &&
       $out == "$Q_RUN/target/"* && ${out##*/} == asterinas_osdk_bin* ]] ||
        die 'final link lacks exact native-pair archive set or unexpected kernel output'
    budget "$Q_RUN" 524288 >/dev/null
    mkdir "$Q_RUN/link" || die 'more than one final target link'
    printf '%s\0' "$@" >"$Q_RUN/link/original-argv.nul"
    "$lld" "$@" "$Q_MEM" "$Q_DIV" -Map="$Q_RUN/link/kernel.map" \
      --dependency-file="$Q_RUN/link/kernel.deps" --why-extract="$Q_RUN/link/kernel.why" \
      >"$Q_RUN/link/ld.log" 2>&1 || { cat "$Q_RUN/link/ld.log" >&2; exit 1; }
    awk 'NR==1 {next} NF==0 {exit} {print $1}' "$Q_RUN/link/kernel.deps" >"$Q_RUN/link/deps.txt"
    [[ -s $Q_RUN/link/deps.txt ]] || die 'missing complete LLD dependency list'
    while IFS= read -r f; do allow_link_file "$f"; done <"$Q_RUN/link/deps.txt"
    for f in "$core" "$alloc" "$carrier" "$Q_MEM" "$Q_DIV"; do
        [[ "$(grep -Fxc "$f" "$Q_RUN/link/deps.txt")" == 1 ]] || die "expected exact LLD input $f"
    done
    for f in "$core" "$alloc"; do
        grep -F "$f(" "$Q_RUN/link/kernel.map" >/dev/null || die "no map-owned sections from $f"
    done
    if grep -F "$carrier(" "$Q_RUN/link/kernel.map"; then die 'metadata carrier contributed sections'; fi
    for tag in memory division; do
        case "$tag" in
            memory) f=$Q_MEM; set -- memcpy memmove memset memcmp strlen;;
            division) f=$Q_DIV; set -- __divti3 __modti3 __udivti3 __umodti3;;
        esac
        for sym in "$@"; do
            matches=$(awk -v suffix=":(.text.$sym)" -v owner="$f" '$5 ~ /:\(/ && substr($5,length($5)-length(suffix)+1)==suffix {if($5!=owner suffix) bad=1; n++} END{if(bad) exit 2; print n+0}' "$Q_RUN/link/kernel.map") ||
                die "unapproved runtime owner: $sym"
            [[ $matches == 1 ]] || die "missing unique runtime owner: $sym"
        done
    done
    [[ -z $(nm -u "$out") ]] || die 'undefined symbols in native guest'
    readelf -lW "$out" >"$Q_RUN/link/segments.txt"
    if grep -Eq '^ *(INTERP|DYNAMIC) +' "$Q_RUN/link/segments.txt"; then die 'dynamic guest'; fi
    cp "$out" "$Q_RUN/link/raw-pvh.elf"
}

case "${0##*/}" in
    cargo) guest_cargo "$@"; exit;;
    record-rustc) record_rustc "$@"; exit;;
    pvh-linker) pvh_linker "$@"; exit;;
esac
if [[ ${1:-} == --budget-probe && $# == 2 ]]; then budget "$(safe_path "$2")" 2621440; exit; fi
[[ $# == 9 ]] || die 'usage: SCRATCH REPO OSDK PLUGIN MEMORY_OBJ DIVISION_OBJ INITRD READONLY_CARGO_HOME RESOLVED_GUEST_LOCK'
scratch=$(safe_path "$1")
# Fail before creating any output; allowance includes independent lane pressure.
budget "$scratch" 2621440
repo=$(safe_path "$2"); osdk=$(safe_path "$3"); plugin=$(safe_path "$4")
mem=$(safe_path "$5"); div=$(safe_path "$6"); initrd=$(safe_path "$7"); cache=$(safe_path "$8"); lock=$(safe_path "$9")
[[ $repo == /work/asterinas && $(git -C "$repo" rev-parse HEAD) == 0fb0860c0af7433a74af51f55e46dd0c69907b49 &&
   -z $(git -C "$repo" status --porcelain --untracked-files=no) ]] || die 'expected pristine exact guest source'
pin "$cargo" 581047db3fcbc3729c5749c5862428518612ff10ee2198f4da105fd4163f6f55
pin "$rustc" 5fcbc97a7f522e5fc88dfe5d9071139a13b1ac027b0d87cfe48dafd514660d31
pin "$lld" 60af7aeccb86fd2592997a17197ffd2d3f5e121a9d7953459d6825d0f70667e9
pin "$osdk" 34ccab2ab284bd550c484c3499a32f1745bf62dae830c2e25e5f2c5d34755b8e
pin "$plugin" 2f3ccff8580f27ec37ecff241a104285f366181c81a3bb609247b50b860bfa77
pin "$initrd" 461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486
pin /work/linux_vdso/vdso_x86_64.so 27cd7bf576a92fa48a891c05988f52fac35b7374d5b9650d6b035e477c5d93a3
pin "$mem" cf6cd4444492d6369a7c75bf710e24e7b635e52e6449d2515d62bf2f7afa8139
pin "$div" 4f33f989d9ea85cd70528d7049e586152b16a78104e4b73b27662cdd31465f9d
pin "$lock" 4507d7da1a39eb2e416070cbd8e29cf9b31023c7a7b801ccd20591925f181d17
check_sysroot
run=$(mktemp -d "$scratch/forge-native-pair.XXXXXXXX")
printf 'private diagnostic run: %s\n' "$run"
mkdir "$run"/{bin,home,tmp,target,osdk,rustc,.cargo}
for name in cargo record-rustc pvh-linker; do install -m 500 "$0" "$run/bin/$name"; done
cp "$repo/.cargo/config.toml" "$run/.cargo/config.toml"
sha256sum "$stdlib"/* "$cargo" "$rustc" "$lld" "$osdk" "$plugin" "$mem" "$div" "$initrd" "$lock" /work/linux_vdso/vdso_x86_64.so >"$run/inputs.sha256"
(
    cd "$repo/kernel"
    exec env -i PATH="$run/bin:/work/tc09/bin:/usr/bin:/bin" HOME="$run/home" TMPDIR="$run/tmp" CARGO_HOME="$cache" \
      CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$run/target" CARGO_BUILD_BUILD_DIR="$run/target/build" \
      RUSTC="$rustc" VDSO_LIBRARY_DIR=/work/linux_vdso FORGE_EXPERIMENTAL_X86_NONE=1 FORGE_NO_LLVM_FALLBACK=1 \
      Q_RUN="$run" Q_REPO="$repo" Q_PLUGIN="$plugin" Q_MEM="$mem" Q_DIV="$div" Q_RESOLVED_LOCK="$lock" \
      "$osdk" osdk build --boot-method vmm-direct --features pvh_boot --initramfs "$initrd" --output "$run/osdk"
) >"$run/osdk.log" 2>&1 || die "OSDK failed: $run/osdk.log"
[[ -f $run/forward/completed && -s $run/link/raw-pvh.elf ]] || die 'missing audited final-link output'
raw=$run/link/raw-pvh.elf
post=$run/osdk/asterinas/asterinas-osdk-bin.elf
[[ -s $post && $(od -An -tx1 -j18 -N2 "$raw" | tr -d ' \n') == 3e00 &&
   $(od -An -tx1 -j18 -N2 "$post" | tr -d ' \n') == 0300 ]] || die 'unexpected OSDK e_machine transition'
cmp -n 18 "$raw" "$post"
tail -c +21 "$raw" | cmp - <(tail -c +21 "$post") || die 'OSDK changed bytes outside e_machine'
readelf -lW -nW "$post" >"$run/post-elf.txt"
grep -Eq '^ *NOTE +0x' "$run/post-elf.txt" && grep -Eq 'Xen +0x00000004.*0x00000012' "$run/post-elf.txt" ||
    die 'expected Xen PVH note missing'
sha256sum -c "$run/inputs.sha256" >/dev/null
sha256sum "$raw" "$post" >"$run/boot-handoff.sha256"
printf '%s\n' 'Link qualification only. No guest was booted.'
