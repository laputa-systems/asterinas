#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
test -f "$1"
script=$(realpath "$1")
root=$(mktemp -d "${2:-/tmp}/forge-pvh-controls.XXXXXX")
printf 'Test scratch retained at %s\n' "$root"
mkdir "$root/repo" "$root/repo/kernel" "$root/scratch" "$root/vdso" \
    "$root/tc" "$root/tc/bin"
stdlib=$root/tc/lib/rustlib/x86_64-unknown-none/lib
mkdir -p "$stdlib"
for crate in core alloc compiler_builtins; do
    printf '%s\n' fixture >"$stdlib/lib$crate-fixture.rlib"
done
printf '%s\n' fixture >"$root/backend.so"
printf '%s\n' fixture >"$root/initramfs"
printf '%s\n' fixture >"$root/vdso/vdso_x86_64.so"
printf '%s\n' '[package]' 'name = "asterinas"' >"$root/repo/kernel/Cargo.toml"
mkdir -p "$root/repo/ostd" "$root/repo/osdk/deps/frame-allocator" "$root/repo/osdk/deps/heap-allocator" "$root/repo/.cargo"
printf '%s\n' '[source.crates-io]' >"$root/repo/.cargo/config.toml"
git -C "$root/repo" init -q
git -C "$root/repo" add .
git -C "$root/repo" -c user.name=test -c user.email=test@invalid commit -qm fixture
cat >"$root/tc/bin/rustc" <<'EOF'
#!/bin/sh
case "$*" in
    -vV) printf '%s\n' 'commit-hash: 5b7b37aefcb5b2fba3c2392bc9065b9e4602d494' 'host: x86_64-unknown-linux-musl';;
    '--print sysroot') cd "$(dirname "$0")/.." && pwd -P;;
    *) exit 99;;
esac
EOF
cat >"$root/tc/bin/cargo" <<'EOF'
#!/bin/sh
set -eu
case "${1:-}" in
    -V) echo 'cargo 1.102.0-nightly (c07ac2c4d 2026-11-06)';;
    build)
        [ "$#" = 8 ] && [ "$8" = --profile=dev ] || exit 99
        base="-Zcodegen-backend=$FORGE_PVH_BACKEND"
        if [ -n "$FORGE_PVH_ADMITTED_SYSROOT" ]; then
            base="$base --sysroot=$FORGE_PVH_ADMITTED_SYSROOT -C linker=$FORGE_PVH_RUN/bin/forge-pvh-provider-link"
        fi
        case "$RUSTFLAGS" in *" $base") ;; *) exit 99;; esac
        if [ -n "$FORGE_PVH_ADMITTED_SYSROOT" ] &&
            [ "$(cat "$VDSO_LIBRARY_DIR/testcase")" != skipped-audit ]; then
            "$FORGE_PVH_RUN/bin/forge-pvh-provider-link" -static --gc-sections -e _start \
                "$VDSO_LIBRARY_DIR/fixture.o" "$PVH_PROVIDER_ARCHIVE" -o "$FORGE_PVH_RUN/linked.elf"
        fi
        printf '%s\n' "$@" >"$FORGE_PVH_RUN/fake-cargo-argv";;
    *) exit 99;;
esac
EOF
cat >"$root/vdso/fixture.S" <<'EOF'
.globl _start
.text
_start: ud2
.section .note.Xen,"a",@note
.p2align 2
.long 4, 4, 18
.asciz "Xen"
.long 0x401000
EOF
as --64 -o "$root/vdso/fixture.o" "$root/vdso/fixture.S"
ld -m elf_x86_64 -static -o "$root/vdso/sanity.elf" "$root/vdso/fixture.o"
cat >"$root/osdk" <<'EOF'
#!/bin/sh
set -eu
scenario=$(cat "$VDSO_LIBRARY_DIR/testcase")
disk=$FORGE_PVH_RUN/target
[ "$*" = "osdk build --boot-method vmm-direct --features pvh_boot --initramfs ${VDSO_LIBRARY_DIR%/*}/initramfs --output $FORGE_PVH_RUN/osdk" ] || exit 11
mkdir "$FORGE_PVH_RUN/osdk/asterinas-run-base" "$FORGE_PVH_RUN/osdk/asterinas"
cd "$FORGE_PVH_RUN/osdk/asterinas-run-base"
dep_repo=$FORGE_PVH_REPO
[ "$scenario" != wrong-osdk-source ] || dep_repo="$FORGE_PVH_RUN/elsewhere"
cat >Cargo.toml <<TOML
[dependencies.asterinas]
path = "$FORGE_PVH_REPO/kernel"
[dependencies.ostd]
path = "$dep_repo/osdk/../ostd"
[dependencies.osdk-frame-allocator]
path = "$FORGE_PVH_REPO/osdk/deps/frame-allocator"
[dependencies.osdk-heap-allocator]
path = "$FORGE_PVH_REPO/osdk/deps/heap-allocator"
TOML
std=-Zbuild-std=core,alloc,compiler_builtins
feat=-Zbuild-std-features=compiler-builtins-mem
export RUSTFLAGS="  -C link-arg=-Tx86_64.ld -C relocation-model=static -C relro-level=off -C force-unwind-tables=yes --check-cfg cfg(ktest) -C no-redzone=y -C target-feature=+ermsb"
case "$scenario" in
    no-forward) exit 0;;
    wrong-flag) feat=-Zbuild-std-features=panic_immediate_abort;;
    missing-flag) unset feat;;
    duplicate-flag) feat="$std $feat";;
    bad-target-root) disk=$FORGE_PVH_RUN/other;;
    bad-cwd) cd ..;;
    alternate-backend) RUSTFLAGS="-Zcodegen-backend=/fake/other $RUSTFLAGS";;
esac
# Intentionally word-split only test-generated flags.
cargo build --features pvh_boot --target x86_64-unknown-none --target-dir "$disk" "$std" ${feat:-} --profile=dev
out="$FORGE_PVH_RUN/osdk/asterinas/asterinas-osdk-bin.elf"
if [ -n "$FORGE_PVH_ADMITTED_SYSROOT" ] && [ "$scenario" != skipped-audit ]; then
    cp "$FORGE_PVH_RUN/linked.elf" "$out"
    printf '\003\000' | dd of="$out" bs=1 seek=18 conv=notrunc status=none
    [ "$scenario" != changed-after-link ] || printf x >>"$out"
else
    cp "$VDSO_LIBRARY_DIR/sanity.elf" "$out"
fi
EOF
chmod +x "$root/tc/bin/rustc" "$root/tc/bin/cargo" "$root/osdk"
launch() {
    printf '%s\n' "$1" >"$root/vdso/testcase"
    sh "$script" "$root/scratch" "$root/repo" "$root/tc/bin/cargo" "$root/tc" "$root/osdk" \
        "$root/backend.so" "$root/initramfs" "$root/vdso"
}
log=$root/run.log
# Explicit adversarial ambient values must not reach the guest.
RUSTC_WRAPPER=/fake/wrapper __FORGE_LLVM_CODEGEN=1 launch good >"$log" 2>&1
scratch=$(sed -n 's/^Qualification scratch: //p' "$log")
test -f "$scratch/forward/completed" && test -f "$scratch/output.sha256"
cmp "$scratch/forward/forwarded-argv" "$scratch/fake-cargo-argv"
! grep -q 'build-std' "$scratch/fake-cargo-argv"
negative() {
    if launch "$1" >"$log" 2>&1; then echo "unexpected success: $1" >&2; exit 1; fi
    scratch=$(sed -n 's/^Qualification scratch: //p' "$log")
    test ! -f "$scratch/fake-cargo-argv"
    grep -Fq "$2" "$log" || grep -Fq "$2" "$scratch/osdk.log"
    printf 'rejected %s\n' "$1"
}
negative wrong-flag 'unexpected generated guest Cargo argv'
negative missing-flag 'unexpected generated guest Cargo argv'
negative duplicate-flag 'unexpected generated guest Cargo argv'
negative no-forward 'OSDK did not forward'
negative bad-target-root 'unexpected generated guest Cargo argv'
negative bad-cwd 'outside the intended OSDK-generated base'
negative alternate-backend 'guest baseline RUSTFLAGS changed'
negative wrong-osdk-source 'OSDK dependency is not from selected repo'
test -z "$(git -C "$root/repo" status --porcelain)"
printf '%s\n' 'launcher shell controls passed'

if [ "$#" -ge 3 ]; then
    lld=$(realpath "$3")
    linker=$root/tc/lib/rustlib/x86_64-unknown-linux-musl/bin
    mkdir -p "$linker"
    ln -s "$lld" "$linker/rust-lld"
    sysroot=$root/approved-sysroot
    stage=$sysroot/lib/rustlib/x86_64-unknown-none/lib
    mkdir -p "$stage"
    cp "$stdlib"/libcore-*.rlib "$stdlib"/liballoc-*.rlib "$stage"
    printf '.text\n.weak __addtf3\n.type __addtf3,@function\n__addtf3: ret\n' |
        as --64 -o "$root/approved.o"
    ar rcs "$stage/libcompiler_builtins-fixture.rlib" "$root/approved.o"
    PVH_PROVIDER_SHA256=$(sha256sum "$stage"/libcompiler_builtins-*.rlib | cut -d ' ' -f 1)
    PVH_PROVIDER_MEMBER=approved.o
    FORGE_PVH_ADMITTED_SYSROOT=$sysroot
    export PVH_PROVIDER_SHA256 PVH_PROVIDER_MEMBER FORGE_PVH_ADMITTED_SYSROOT
    launch good >"$log" 2>&1
    scratch=$(sed -n 's/^Qualification scratch: //p' "$log")
    test -f "$scratch/final-link/verified.sha256" && test -f "$scratch/output.sha256"
    for case_id in skipped-audit changed-after-link; do
        if launch "$case_id" >"$log" 2>&1; then echo "unexpected success: $case_id" >&2; exit 1; fi
        scratch=$(sed -n 's/^Qualification scratch: //p' "$log")
        case "$case_id" in
            skipped-audit) grep -F 'did not complete the audited provider link' "$log";;
            changed-after-link) grep -F 'output is not the verified ELF' "$log";;
        esac
        test ! -f "$scratch/output.sha256"
    done
    printf '%s\n' 'admitted sysroot mock forward, link and ELF receipt controls passed'
fi
