#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
die() { printf '%s\n' "build-kernel: $*" >&2; exit 2; }
absolute() {
    # OSDK passes rustflags through Cargo's space-separated RUSTFLAGS.
    case "$1" in
        /*) ;;
        *) die "expected absolute path: $1";;
    esac
    case "$1" in
        *[!a-zA-Z0-9_./+-]*) die "unsupported characters in path: $1";;
    esac
    [ -e "$1" ] || die "missing input: $1"
    realpath "$1"
}

guest_build() {
    [ "$(pwd -P)" = "$KQ_RUN/osdk/asterinas-run-base" ] ||
        die "guest build outside the intended OSDK-generated base"
    [ "$#" -eq 10 ] && [ "$1" = build ] && [ "$2" = --features ] &&
        [ "$3" = pvh_boot ] && [ "$4" = --target ] &&
        [ "$5" = x86_64-unknown-none ] && [ "$6" = --target-dir ] &&
        [ "$7" = "$KQ_RUN/target" ] &&
        [ "$8" = -Zbuild-std=core,alloc,compiler_builtins ] &&
        [ "$9" = -Zbuild-std-features=compiler-builtins-mem ] &&
        [ "${10}" = --profile=dev ] || die "unexpected generated guest Cargo argv"
    [ "$CARGO_TARGET_DIR" = "$KQ_RUN/target" ] || die "guest Cargo target root changed"
    [ "$RUSTC" = "$KQ_RUSTC" ] && [ -z "${RUSTC_WRAPPER:-}" ] &&
        [ -z "${RUSTC_WORKSPACE_WRAPPER:-}" ] && [ -z "${CARGO_ENCODED_RUSTFLAGS:-}" ] &&
        [ -z "${__FORGE_LLVM_CODEGEN:-}" ] &&
        [ "$FORGE_EXPERIMENTAL_X86_NONE" = 1 ] && [ "$FORGE_NO_LLVM_FALLBACK" = 1 ] ||
        die "guest compiler environment changed"
    expected="-C link-arg=-Tx86_64.ld -C relocation-model=static -C relro-level=off -C force-unwind-tables=yes --check-cfg cfg(ktest) -C no-redzone=y -C target-feature=+ermsb"
    actual=${RUSTFLAGS:-}
    while [ "${actual# }" != "$actual" ]; do actual=${actual# }; done
    [ "$actual" = "$expected" ] || die "guest baseline RUSTFLAGS changed"
    for dependency in asterinas ostd osdk-frame-allocator osdk-heap-allocator; do
        path=$(awk -v section="[dependencies.$dependency]" '
            /^\[/ { inside = ($0 == section); next }
            inside && /^path = "/ { sub(/^path = "/, ""); sub(/"$/, ""); print }
        ' Cargo.toml)
        case "$dependency" in
            asterinas) rel=kernel;;
            ostd) rel=ostd;;
            osdk-frame-allocator) rel=osdk/deps/frame-allocator;;
            osdk-heap-allocator) rel=osdk/deps/heap-allocator;;
        esac
        [ -n "$path" ] && [ "$(absolute "$path")" = "$KQ_REPO/$rel" ] ||
            die "OSDK dependency is not from selected repo: $dependency"
    done
    if [ "$KQ_BACKEND" = llvm ]; then
        RUSTFLAGS=$actual
        printf '%s\n' 'Explicit control: prebuilt LLVM-built Nov 9 guest sysroot; LLVM guest Rust codegen' >&2
    else
        RUSTFLAGS="$actual -Zcodegen-backend=$KQ_BACKEND"
        printf '%s\n' 'Explicit candidate: prebuilt LLVM-built Nov 9 guest sysroot; direct Forge guest Rust codegen' >&2
    fi
    export RUSTFLAGS
    mkdir "$KQ_RUN/forward" || die "more than one generated guest Cargo build"
    printf '%s\n' "$@" >"$KQ_RUN/forward/original-argv"
    set -- "$1" "$2" "$3" "$4" "$5" "$6" "$7" "${10}"
    printf '%s\n' "$@" >"$KQ_RUN/forward/forwarded-argv"
    printf '%s\n' "$RUSTFLAGS" >"$KQ_RUN/forward/rustflags"
    "$KQ_REAL_CARGO" "$@"
    : >"$KQ_RUN/forward/completed"
}

if [ "${0##*/}" = cargo ]; then
    : "${KQ_RUN:?internal launcher only}" "${KQ_REAL_CARGO:?internal launcher only}"
    case "${1:-}" in
        build) guest_build "$@";;
        metadata) exec "$KQ_REAL_CARGO" "$@";;
        *) die "unexpected OSDK Cargo subcommand: ${1:-<missing>}";;
    esac
    exit
fi

[ "$#" -eq 9 ] ||
    die "usage: $0 SCRATCH ASTERINAS_REPO CARGO TOOLCHAIN CARGO_OSDK llvm|BACKEND INITRAMFS VDSO_DIR CARGO_CACHE_SEED"
scratch=$(absolute "$1")
repo=$(absolute "$2")
cargo=$(absolute "$3")
toolchain=$(absolute "$4")
osdk=$(absolute "$5")
if [ "$6" = llvm ]; then
    backend=llvm
else
    backend=$(absolute "$6")
    [ -f "$backend" ] && [ -s "$backend" ] || die "backend must be a nonempty file"
fi
initramfs=$(absolute "$7")
vdso=$(absolute "$8")
seed=$(absolute "$9")
rustc_bin=$(absolute "$toolchain/bin/rustc")
[ "$cargo" = "$(absolute "$toolchain/bin/cargo")" ] || die "Cargo is not from the selected toolchain"
case "$(env -i PATH=/usr/bin:/bin "$cargo" -V)" in
    'cargo 1.102.0-nightly (c07ac2c4d 2026-11-06)') ;;
    *) die "expected the fleet November 9 Cargo";;
esac
for file in "$cargo" "$osdk" "$rustc_bin"; do [ -f "$file" ] && [ -x "$file" ] || die "not executable: $file"; done
[ -f "$initramfs" ] && [ -s "$initramfs" ] || die "initramfs must be a nonempty file"
[ -s "$vdso/vdso_x86_64.so" ] || die "missing x86-64 vDSO"
[ -d "$scratch" ] && [ "$scratch" != / ] && [ -d "$repo/kernel" ] || die "wrong scratch or Asterinas repository"
case "$scratch/" in "$repo/"*|"$toolchain/"*) die "scratch overlaps a source input";; esac
case "$repo/" in "$scratch/"*) die "scratch contains the source repository";; esac
rust_info=$(env -i PATH=/usr/bin:/bin "$rustc_bin" -vV)
printf '%s\n' "$rust_info" | grep -qx 'commit-hash: 5b7b37aefcb5b2fba3c2392bc9065b9e4602d494' || die "expected the fleet November 9 rustc"
printf '%s\n' "$rust_info" | grep -qx 'host: x86_64-unknown-linux-musl' || die "expected the Linux x86-64 musl host"
[ "$(env -i PATH=/usr/bin:/bin "$rustc_bin" --print sysroot)" = "$toolchain" ] || die "rustc resolves a different sysroot"
stdlib=$toolchain/lib/rustlib/x86_64-unknown-none/lib
for crate in core alloc compiler_builtins; do
    count=$(find "$stdlib" -maxdepth 1 -type f -name "lib$crate-*.rlib" -print | wc -l)
    [ "$count" -eq 1 ] || die "expected exactly one stock $crate rlib"
done

run=$(mktemp -d "$scratch/kernel.XXXXXX")
printf 'Build scratch: %s\n' "$run"
mkdir "$run/bin" "$run/target" "$run/osdk" "$run/home" "$run/cargo-home" "$run/tmp" "$run/.cargo"
cp "$0" "$run/bin/cargo"
chmod 500 "$run/bin/cargo"
[ -z "$(git -C "$repo" status --porcelain --untracked-files=no)" ] || die "selected checkout has tracked changes"
git -C "$repo" rev-parse HEAD >"$run/source-commit"
git -C "$repo" show HEAD:.cargo/config.toml >"$run/.cargo/config.toml"
for d in registry git; do
    [ ! -d "$seed/$d" ] || cp -RL "$seed/$d" "$run/cargo-home/$d"
done
if [ "$backend" = llvm ]; then set --; else set -- "$backend"; fi
sha256sum "$cargo" "$rustc_bin" "$osdk" "$@" "$initramfs" "$vdso/vdso_x86_64.so" \
    "$stdlib"/libcore-*.rlib "$stdlib"/liballoc-*.rlib "$stdlib"/libcompiler_builtins-*.rlib >"$run/inputs.sha256"
printf '%s\n' "$backend" >"$run/backend"
(
    cd "$repo/kernel"
    env -i PATH="$run/bin:$toolchain/bin:/usr/local/bin:/usr/bin:/bin" \
        HOME="$run/home" TMPDIR="$run/tmp" CARGO_HOME="$run/cargo-home" \
        CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=8 CARGO_TARGET_DIR="$run/target" CARGO_BUILD_BUILD_DIR="$run/target/build" \
        RUSTC="$rustc_bin" VDSO_LIBRARY_DIR="$vdso" \
        FORGE_EXPERIMENTAL_X86_NONE=1 FORGE_NO_LLVM_FALLBACK=1 \
        KQ_RUN="$run" KQ_REPO="$repo" KQ_REAL_CARGO="$cargo" KQ_RUSTC="$rustc_bin" KQ_BACKEND="$backend" \
        "$osdk" osdk build --boot-method vmm-direct --features pvh_boot --initramfs "$initramfs" --output "$run/osdk"
) >"$run/osdk.log" 2>&1 || die "OSDK failed; see $run/osdk.log"
[ -f "$run/forward/completed" ] || die "OSDK did not forward the validated guest build"
[ "$(git -C "$repo" rev-parse HEAD)" = "$(cat "$run/source-commit")" ] &&
    [ -z "$(git -C "$repo" status --porcelain --untracked-files=no)" ] || die "selected checkout changed during build"
find "$run/target" -path '*/x86_64-unknown-none/*' -path '*fingerprint/*' -type f \( -name 'lib-*.json' -o -name 'bin-*.json' \) |
    LC_ALL=C sort >"$run/guest-fingerprints"
units=$(wc -l <"$run/guest-fingerprints")
[ "$units" -gt 0 ] || die "no guest Cargo fingerprints"
with_backend=$(xargs grep -l -F -- '-Zcodegen-backend=' <"$run/guest-fingerprints" | wc -l)
if [ "$backend" = llvm ]; then
    [ "$with_backend" -eq 0 ] || die "LLVM control fingerprints name a codegen backend"
else
    exact=$(xargs grep -l -F -- "-Zcodegen-backend=$backend\"" <"$run/guest-fingerprints" | wc -l)
    [ "$exact" -eq "$units" ] && [ "$with_backend" -eq "$units" ] ||
        die "only $exact of $units guest units name the Forge backend"
fi
printf '%s guest units; backend %s\n' "$units" "$backend" >"$run/guest-units"
elf=$run/osdk/asterinas/asterinas-osdk-bin.elf
[ -s "$elf" ] || die "expected boot ELF missing: $elf"
LC_ALL=C readelf -h -l "$elf" >"$run/elf.txt" || die "linked ELF headers unreadable"
LC_ALL=C readelf -nW "$elf" >>"$run/elf.txt" || die "linked ELF has no readable Xen PVH note"
if ! { grep -qw LOAD "$run/elf.txt" && grep -qw NOTE "$run/elf.txt" &&
    grep -Eq 'Xen[[:space:]]+0x00000004[[:space:]].*0x00000012' "$run/elf.txt"; }; then
    die "expected linked Xen PVH note missing (requires GNU readelf)"
fi
sha256sum "$elf" >"$run/output.sha256"
cat "$run/guest-units" "$run/output.sha256"