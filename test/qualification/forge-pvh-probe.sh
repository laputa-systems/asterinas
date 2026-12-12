#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# A no-boot, focused compiler witness. Not a kernel qualification run.
set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: sh forge-pvh-probe.sh /absolute/path/to/rustc /absolute/path/to/backend.so|--llvm-only" >&2
    exit 2
fi
rustc=$1
backend=$2
case $rustc in /*) ;; *) exit 2 ;; esac
case $backend in /*|--llvm-only) ;; *) exit 2 ;; esac
repo=$(CDPATH="" cd -- "$(dirname -- "$0")/../.." && pwd)
[ -f "$repo/ostd/src/arch/x86/boot/pvh/note.S" ]
host=$("$rustc" -vV | sed -n 's/^host: //p')
[ "$host" = x86_64-unknown-linux-musl ]
sysroot=$("$rustc" --print sysroot)
lld="$sysroot/lib/rustlib/$host/bin/rust-lld"
mkdir -p "$repo/.work"
out=$(mktemp -d "$repo/.work/forge-pvh.XXXXXX")
printf 'Results: %s\n' "$out"
cp "$repo/ostd/src/arch/x86/boot/pvh/note.S" "$out/note.S"
cat > "$out/probe.rs" <<'RUST'
#![no_std]
use core::{arch::{asm, global_asm}, sync::atomic::{AtomicU64, Ordering}};

static WORD: AtomicU64 = AtomicU64::new(0);

global_asm!(include_str!("note.S"),
    ".section .bsp_boot, \"ax\", @progbits",
    ".globl __pvh_boot",
    "__pvh_boot:",
    "ret",
    ".section .text.probe, \"ax\", @progbits",
    ".globl probe_asm",
    ".type probe_asm, @function",
    "probe_asm:",
    "lea rax, [rdi + 7]",
    "ret",
    ".size probe_asm, .-probe_asm",
);

unsafe extern "C" {
    fn probe_asm(value: u64) -> u64;
}

#[unsafe(no_mangle)]
pub extern "C" fn codegen_probe(value: u64) -> u64 {
    let mut v = WORD.fetch_add(value, Ordering::AcqRel);
    unsafe {
        asm!("rol {v}, 3", v = inout(reg) v, options(nomem, nostack));
        probe_asm(v)
    }
}
RUST
cat > "$out/driver.c" <<'C'
#include <stdint.h>
extern uint64_t codegen_probe(uint64_t);
int main(void) {
    uint64_t a = codegen_probe(5);
    uint64_t b = codegen_probe(11);
    return (a == 7 && b == 47) ? 0 : 1;
}
C

modes=llvm
[ "$backend" = --llvm-only ] || modes="llvm forge"
for mode in $modes; do
    set --
    [ "$mode" = llvm ] || set -- "-Zcodegen-backend=$backend"
    printf 'Compiling %s\n' "$mode"
    "$rustc" "$@" --edition=2024 --crate-name codegen_probe --crate-type lib \
        --target=x86_64-unknown-none -Copt-level=2 -Cpanic=abort \
        -Crelocation-model=static -Crelro-level=off -Cforce-unwind-tables=yes \
        -Cno-redzone=y -Ctarget-feature=+ermsb --emit=obj "$out/probe.rs" \
        -o "$out/$mode.o"
    LC_ALL=C readelf -rW "$out/$mode.o" > "$out/$mode.relocations"
    grep -Eq 'R_X86_64_32[[:space:]].* __pvh_boot \+ 0' "$out/$mode.relocations"
    "$lld" -flavor gnu -T "$repo/osdk/src/base_crate/x86_64.ld.template" \
        --defsym=__multiboot_boot=__pvh_boot -o "$out/$mode.elf" "$out/$mode.o"
    LC_ALL=C readelf -lW "$out/$mode.elf" > "$out/$mode.segments"
    LC_ALL=C readelf -nW "$out/$mode.elf" > "$out/$mode.notes"
    grep -Eq '^[[:space:]]+NOTE ' "$out/$mode.segments"
    grep -Eq 'Xen[[:space:]]+0x00000004.*0x00000012' "$out/$mode.notes"
    grep -Fq 'description data: 00 10 00 08' "$out/$mode.notes"
    cc -no-pie -o "$out/$mode.run" "$out/driver.c" "$out/$mode.o"
    "$out/$mode.run"
    printf '%s: object, linked PVH note, and native return values PASS\n' "$mode"
done
