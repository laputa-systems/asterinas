#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# Explicit qualification only: Forge guest Rust codegen with a pinned guest sysroot.
set -eu
die() { printf '%s\n' "forge-pvh: $*" >&2; exit 2; }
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

forge_guest_build() {
    # Validate the complete currently observed OSDK contract. No fail-open
    # pass-through if a new OSDK version changes cwd, shape, target or flags.
    [ "$(pwd -P)" = "$FORGE_PVH_RUN/osdk/asterinas-run-base" ] ||
        die "guest build outside the intended OSDK-generated base"
    [ "$#" -eq 10 ] && [ "$1" = build ] && [ "$2" = --features ] &&
        [ "$3" = pvh_boot ] && [ "$4" = --target ] &&
        [ "$5" = x86_64-unknown-none ] && [ "$6" = --target-dir ] &&
        [ "$7" = "$FORGE_PVH_RUN/target" ] &&
        [ "$8" = -Zbuild-std=core,alloc,compiler_builtins ] &&
        [ "$9" = -Zbuild-std-features=compiler-builtins-mem ] &&
        [ "${10}" = --profile=dev ] || die "unexpected generated guest Cargo argv"
    [ "$CARGO_TARGET_DIR" = "$FORGE_PVH_RUN/target" ] ||
        die "guest Cargo target root changed"
    [ "$RUSTC" = "$FORGE_PVH_RUSTC" ] && [ -z "${RUSTC_WRAPPER:-}" ] &&
        [ -z "${RUSTC_WORKSPACE_WRAPPER:-}" ] && [ -z "${CARGO_ENCODED_RUSTFLAGS:-}" ] &&
        [ -z "${__FORGE_LLVM_CODEGEN:-}" ] &&
        [ "$FORGE_EXPERIMENTAL_X86_NONE" = 1 ] && [ "$FORGE_NO_LLVM_FALLBACK" = 1 ] ||
        die "guest compiler environment changed"
    expected="-C link-arg=-Tx86_64.ld -C relocation-model=static -C relro-level=off -C force-unwind-tables=yes --check-cfg cfg(ktest) -C no-redzone=y -C target-feature=+ermsb"
    actual=${RUSTFLAGS:-}
    while [ "${actual# }" != "$actual" ]; do actual=${actual# }; done
    [ "$actual" = "$expected" ] || die "guest baseline RUSTFLAGS changed"
    # The prebuilt local-dev OSDK carries the repo paths it was built from.
    # Guard the actual generated dependency paths before Cargo can use them.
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
        [ -n "$path" ] && [ "$(absolute "$path")" = "$FORGE_PVH_REPO/$rel" ] ||
            die "OSDK dependency is not from selected repo: $dependency"
    done
    # Direct OSDK may strip parent RUSTFLAGS; inject only into the validated
    # Cargo subprocess, never into host Cargo metadata or OSDK startup.
    RUSTFLAGS="$actual -Zcodegen-backend=$FORGE_PVH_BACKEND"
    if [ -n "${FORGE_PVH_ADMITTED_SYSROOT:-}" ]; then
        # Only the guest flags carry the alternate sysroot and final-link
        # wrapper. Host Cargo, host build tools, and OSDK retain their sysroot.
        RUSTFLAGS="$RUSTFLAGS --sysroot=$FORGE_PVH_ADMITTED_SYSROOT -C linker=$FORGE_PVH_RUN/bin/forge-pvh-provider-link"
    fi
    export RUSTFLAGS
    mkdir "$FORGE_PVH_RUN/forward" || die "more than one generated guest Cargo build"
    printf '%s\n' "$@" >"$FORGE_PVH_RUN/forward/original-argv"
    set -- "$1" "$2" "$3" "$4" "$5" "$6" "$7" "${10}"
    printf '%s\n' "$@" >"$FORGE_PVH_RUN/forward/forwarded-argv"
    printf "%s\n" "$RUSTFLAGS" >"$FORGE_PVH_RUN/forward/rustflags"
    if [ -n "${FORGE_PVH_ADMITTED_SYSROOT:-}" ]; then
        printf '%s\n' 'Explicit diagnostic: admitted alternate guest sysroot; proving quad-add provider at final link' >&2
    else
        printf '%s\n' 'Explicit diagnostic: prebuilt LLVM-built Nov 9 guest sysroot; direct Forge guest Rust codegen' >&2
    fi
    "$FORGE_PVH_REAL_CARGO" "$@"
    : >"$FORGE_PVH_RUN/forward/completed"
}

if [ "${0##*/}" = cargo ]; then
    : "${FORGE_PVH_RUN:?internal launcher only}" "${FORGE_PVH_REAL_CARGO:?internal launcher only}"
    case "${1:-}" in
        build) forge_guest_build "$@";;
        metadata) exec "$FORGE_PVH_REAL_CARGO" "$@";;
        *) die "unexpected OSDK Cargo subcommand: ${1:-<missing>}";;
    esac
    exit
fi

[ "$#" -eq 8 ] || [ "$#" -eq 9 ] ||
    die "usage: $0 SCRATCH ASTERINAS_REPO CARGO TOOLCHAIN CARGO_OSDK BACKEND INITRAMFS VDSO_DIR [CARGO_CACHE_SEED]"
scratch=$(absolute "$1")
repo=$(absolute "$2")
cargo=$(absolute "$3")
toolchain=$(absolute "$4")
osdk=$(absolute "$5")
backend=$(absolute "$6")
initramfs=$(absolute "$7")
vdso=$(absolute "$8")
rustc=$(absolute "$toolchain/bin/rustc")
[ "$cargo" = "$(absolute "$toolchain/bin/cargo")" ] || die "Cargo is not from the selected toolchain"
case "$(env -i PATH=/usr/bin:/bin "$cargo" -V)" in
    'cargo 1.102.0-nightly (c07ac2c4d 2026-11-06)') ;;
    *) die "expected the fleet November 9 Cargo";;
esac
for file in "$cargo" "$osdk" "$rustc"; do [ -f "$file" ] && [ -x "$file" ] || die "not executable: $file"; done
[ -f "$backend" ] && [ -s "$backend" ] && [ -f "$initramfs" ] && [ -s "$initramfs" ] ||
    die "backend and initramfs must be nonempty files"
[ -s "$vdso/vdso_x86_64.so" ] || die "missing x86-64 vDSO"
[ -d "$scratch" ] && [ "$scratch" != / ] && [ -d "$repo/kernel" ] || die "wrong scratch or Asterinas repository"
case "$scratch/" in "$repo/"*|"$toolchain/"*) die "scratch overlaps a source input";; esac
case "$repo/" in "$scratch/"*) die "scratch contains the source repository";; esac
rust_info=$(env -i PATH=/usr/bin:/bin "$rustc" -vV)
printf '%s\n' "$rust_info" | grep -qx 'commit-hash: 5b7b37aefcb5b2fba3c2392bc9065b9e4602d494' || die "expected the fleet November 9 rustc"
printf '%s\n' "$rust_info" | grep -qx 'host: x86_64-unknown-linux-musl' || die "expected the Linux x86-64 musl host"
[ "$(env -i PATH=/usr/bin:/bin "$rustc" --print sysroot)" = "$toolchain" ] || die "rustc resolves a different sysroot"
admitted=
provider=
linker=
if [ -n "${FORGE_PVH_ADMITTED_SYSROOT:-}" ]; then
    : "${PVH_PROVIDER_SHA256:?reviewed archive digest required}" "${PVH_PROVIDER_MEMBER:?reviewed archive member required}"
    admitted=$(absolute "$FORGE_PVH_ADMITTED_SYSROOT")
    [ "$admitted" != "$toolchain" ] || die "admitted sysroot equals stock toolchain"
    case "$admitted/" in "$scratch/"*) die "admitted sysroot must be outside work scratch";; esac
    linker=$(absolute "$toolchain/lib/rustlib/x86_64-unknown-linux-musl/bin/rust-lld")
    [ -x "$linker" ] || die "missing same-toolchain host rust-lld"
fi
stdlib=${admitted:-$toolchain}/lib/rustlib/x86_64-unknown-none/lib
for crate in core alloc compiler_builtins; do
    # find avoids glob/shell-variable interference with the supplied inputs.
    count=$(find "$stdlib" -maxdepth 1 -type f -name "lib$crate-*.rlib" -print | wc -l)
    [ "$count" -eq 1 ] || die "expected exactly one stock $crate rlib"
done
if [ -n "$admitted" ]; then
    provider=$(absolute "$stdlib"/libcompiler_builtins-*.rlib)
    # No symlink-to-stock or overlay pointing back into the host sysroot.
    [ "${provider%/*}" = "$stdlib" ] || die "alternate provider was not staged in the admitted sysroot"
    [ "$(sha256sum -- "$provider" | cut -d ' ' -f 1)" = "$PVH_PROVIDER_SHA256" ] ||
        die "admitted archive checksum mismatch"
fi

run=$(mktemp -d "$scratch/forge-pvh.XXXXXX")
printf 'Qualification scratch: %s\n' "$run"
mkdir "$run/bin" "$run/target" "$run/osdk" "$run/home" "$run/cargo-home" "$run/tmp" "$run/.cargo"
cp "$0" "$run/bin/cargo"
chmod 500 "$run/bin/cargo"
if [ -n "$admitted" ]; then
    cp "$(dirname "$0")/forge-pvh-provider-link.sh" "$run/bin/forge-pvh-provider-link"
    chmod 500 "$run/bin/forge-pvh-provider-link"
fi
# Use the selected pristine checkout, not a relocated copy whose sources
# would collide with the local-dev OSDK's embedded dependency paths.
[ -z "$(git -C "$repo" status --porcelain --untracked-files=no)" ] || die "selected checkout has tracked changes"
git -C "$repo" rev-parse HEAD >"$run/source-commit"
git -C "$repo" show HEAD:.cargo/config.toml >"$run/.cargo/config.toml"
if [ "$#" -eq 9 ]; then
    seed=$(absolute "$9")
    for d in registry git; do
        [ ! -d "$seed/$d" ] || cp -RL "$seed/$d" "$run/cargo-home/$d"
    done
fi
sha256sum "$cargo" "$rustc" "$osdk" "$backend" "$initramfs" "$vdso/vdso_x86_64.so" \
    "$stdlib"/libcore-*.rlib "$stdlib"/liballoc-*.rlib "$stdlib"/libcompiler_builtins-*.rlib >"$run/inputs.sha256"
(
    cd "$repo/kernel"
    # Clean env eliminates wrappers, alternate compiler flags, rustup aliases
    # and fallback. External utilities remain on the explicit system PATH.
    env -i PATH="$run/bin:$toolchain/bin:/usr/local/bin:/usr/bin:/bin" \
        HOME="$run/home" TMPDIR="$run/tmp" CARGO_HOME="$run/cargo-home" \
        CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR="$run/target" CARGO_BUILD_BUILD_DIR="$run/target/build" \
        RUSTC="$rustc" VDSO_LIBRARY_DIR="$vdso" \
        FORGE_PVH_ADMITTED_SYSROOT="$admitted" PVH_RUST_LLD="$linker" PVH_PROVIDER_ARCHIVE="$provider" \
        PVH_PROVIDER_SHA256="${PVH_PROVIDER_SHA256:-}" PVH_PROVIDER_MEMBER="${PVH_PROVIDER_MEMBER:-}" \
        PVH_LINK_RECEIPT="$run/final-link" \
        FORGE_EXPERIMENTAL_X86_NONE=1 FORGE_NO_LLVM_FALLBACK=1 \
        FORGE_PVH_RUN="$run" FORGE_PVH_REPO="$repo" FORGE_PVH_REAL_CARGO="$cargo" FORGE_PVH_RUSTC="$rustc" FORGE_PVH_BACKEND="$backend" \
        "$osdk" osdk build --boot-method vmm-direct --features pvh_boot --initramfs "$initramfs" --output "$run/osdk"
) >"$run/osdk.log" 2>&1 || die "OSDK failed; see $run/osdk.log"
[ -f "$run/forward/completed" ] || die "OSDK did not forward the validated guest build"
[ "$(git -C "$repo" rev-parse HEAD)" = "$(cat "$run/source-commit")" ] &&
    [ -z "$(git -C "$repo" status --porcelain --untracked-files=no)" ] || die "selected checkout changed during build"
elf=$run/osdk/asterinas/asterinas-osdk-bin.elf
[ -s "$elf" ] || die "expected boot ELF missing: $elf"
if [ -n "$admitted" ]; then
    [ -s "$run/final-link/verified.sha256" ] || die "OSDK did not complete the audited provider link"
    # VmmDirect rewrites e_machine (bytes 18..19) for QEMU after rust-lld.
    # Bind the delivered artifact to the link hash allowing only this rewrite.
    [ "$(od -An -tu1 -j18 -N2 "$elf" | awk '{print $1, $2}')" = '3 0' ] ||
        die "expected Asterinas QEMU ELF header rewrite"
    restored=$( { head -c 18 "$elf"; printf '\076\000'; tail -c +21 "$elf"; } |
        sha256sum | cut -d ' ' -f 1)
    [ "$restored" = "$(sed -n '3s/ .*//p' "$run/final-link/verified.sha256")" ] ||
        die "OSDK output is not the verified ELF after the documented header rewrite"
fi
LC_ALL=C readelf -h -l "$elf" >"$run/elf.txt" || die "linked ELF headers unreadable"
LC_ALL=C readelf -nW "$elf" >>"$run/elf.txt" || die "linked ELF has no readable Xen PVH note"
grep -qw LOAD "$run/elf.txt" && grep -qw NOTE "$run/elf.txt" &&
    grep -Eq 'Xen[[:space:]]+0x00000004[[:space:]].*0x00000012' "$run/elf.txt" ||
    die "expected linked Xen PVH note missing (requires GNU readelf)"
sha256sum "$elf" >"$run/output.sha256"
printf 'Diagnostic ELF (not booted): %s\n' "$elf"
