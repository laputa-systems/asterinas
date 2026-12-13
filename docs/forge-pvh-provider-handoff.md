# Asterinas Forge PVH provider handoff

The [QEMU TCG boot witness](https://github.com/laputa-systems/asterinas/blob/e190e571f4779ca584531fe5e21ae49c7aac87c5/docs/forge-pvh-boot-witness.md#verified-forge-pid-1-boot-with-the-prebuilt-sysroot)
uses the exact prebuilt LLVM sysroot. Its boot ELF does not define
`__addtf3`: reaching PID 1 cannot prove the quad-add provider. This
diagnostic explicitly pulls that symbol into the actual OSDK final link
and requires one exact input archive/member to provide it.

## Candidate replay

Start with the clean source and matching local-dev OSDK from the PVH
witness (including the Xen note co-location and Forge CPUID fix), the
pinned Nov 9 musl host toolchain, a fresh writable scratch directory,
GNU binutils, the pinned vDSO, and the offline Cargo cache. The helper
does not build the candidate sysroot. Stage the complete reviewed
`x86_64-unknown-none` target lib directory together, preserving the
compiler-produced names and compatible crate metadata. Do not swap an
arbitrary object or rlib into the stock sysroot. From the independent
Forge audit, take the full SHA-256 of the regular
`compiler_builtins` rlib and the exact member containing `__addtf3`.
The checksum and member are an admission input, not a way to prove an
arbitrary archive was produced by Forge.

```sh
FORGE_PVH_ADMITTED_SYSROOT="$CANDIDATE_SYSROOT" \
PVH_PROVIDER_SHA256="$REVIEWED_RLIB_SHA256" \
PVH_PROVIDER_MEMBER="$REVIEWED_OBJECT_MEMBER" \
sh test/qualification/forge-pvh-prebuilt.sh \
  "$SCRATCH" "$ASTERINAS" "$CARGO" "$TOOLCHAIN" "$CARGO_OSDK" \
  "$FORGE_BACKEND" "$INITRAMFS" "$VDSO_DIR" "$OFFLINE_CARGO_CACHE"
```

The launcher refuses changes to the observed OSDK guest Cargo command and
adds the alternate sysroot to guest rustc flags only. It does not change
host toolchain resolution. With no alternate sysroot it preserves the
stock mixed-codegen diagnostic. Candidate mode uses the same
toolchain’s rust-lld and selects its native GNU link for the existing
x86-64 bare target; no extra compiler fallback or development-build
default is introduced.

The fresh link records its complete dependency list, map, extraction
and symbol trace. It checks all native link inputs for another global
definition, even from an unextracted archive, and requires the exact
reviewed member and symbol address in the ELF. The launcher hashes the
OSDK-delivered ELF after undoing only the documented QEMU machine
header rewrite in the hash stream; a changed or skipped output fails.
Keep the final-link receipt, separate compiler provenance receipts for
all guest crates and all sysroot archives, and the output checksum.
This is a provider linkage check, not the Forge standalone object audit,
quad arithmetic runtime oracle, or a VM run.

## Executed controls

- Pinned November 9 rust-lld 23.1.5 selected the expected member in a
  minimal no-libc link. Missing provider, wrong digest/member, a picked
  competing definition and two lazy competitors were rejected. The real
  pinned LLVM stock `compiler_builtins` was refused both as the
  nominated archive and as a lazy competing input. In the latter case
  its path isn't present in LLD's symbol trace; the complete dependency
  list catches it. Rejected links produce no accepted ELF.
- The exact Nov 9 rustc used the wrapper for an actual Rust
  `x86_64-unknown-none` no-std build and rejected the real stock provider.
- The OSDK forwarding fixture passed the mixed path, admitted path,
  eight existing launcher negatives, and new skipped-provider-audit and
  post-link ELF mutation negatives. This fixture drives a real rust-lld
  link of small assembly objects through the admitted path, not a kernel
  build or a substitute for the Forge archive.

Once a real Forge provider ships a digest, run the unbooted link gate,
validate the guest and sysroot toolchain receipts, then replay paired
positive/no-init QEMU TCG controls on that exact ELF. The earlier mixed
PID-1 result remains valid. A Forge-built sysroot, kernel replay with
that sysroot, and native Firecracker/KVM are not qualified by this work.

## Reduced replay with the actual Forge quad-add member

The Forge [integration baseline](https://github.com/laputa-systems/forge/commit/a1b8f6dbc63e978e3d65da3a54ba6695bc9e254f)
emitted a native `candidate.o` (SHA-256
`8186f7c7dea2a3834ff3bd8035b6d24d6e9af3e98c20b3cd17a3b7a2c443ef0e`).
This is a single provider object, **not** a compiler-builtins rlib or
a candidate sysroot. Using the Forge vector-driver inputs from that build
(`start.o`, `driver.o`, `vdata.o`), pinned Nov 9 rust-lld and an empty
isolated working directory, replay through the OSDK qualification wrapper:

```sh
ar rcsD forge-diagnostic.a "$FORGE_OBJECTS/candidate.o"
export PVH_RUST_LLD="$PINNED_RUST_LLD"
export PVH_PROVIDER_ARCHIVE="$PWD/forge-diagnostic.a"
export PVH_PROVIDER_MEMBER=candidate.o
export PVH_PROVIDER_SHA256=a36f3d177821f1cb3582bcdd6f1fcec7c49b299dfcc51319c7ad42ecaa4a135e
link() {
  name=$1; shift
  PVH_LINK_RECEIPT="$PWD/$name" "$ASTERINAS/test/qualification/forge-pvh-provider-link.sh" \
    -flavor gnu -static --gc-sections -e _start \
    "$FORGE_OBJECTS/start.o" "$FORGE_OBJECTS/driver.o" "$FORGE_OBJECTS/vdata.o" \
    "$@" -o "$name.elf"
}
link forge-only "$PVH_PROVIDER_ARCHIVE"
./forge-only.elf
if link missing; then exit 1; fi
if link competing "$PVH_PROVIDER_ARCHIVE" "$STOCK_NOV9_BUILTINS"; then exit 1; fi
test ! -e missing.elf && test ! -e competing.elf
```

Two clean output locations produced byte-identical archives and ELF
(`cdceffbde9eb9d696ca348d0444be6158b64fdaa0b9323307cc68acf3c92bb20`).
The linker map and native symbol table place `__addtf3` at
`0x6f4ed0` in `forge-diagnostic.a(candidate.o)`; the extraction
receipt attributes the reference to `driver.o`. The native vector
driver exited zero. Removing the archive gave an undefined symbol.
Adding the actual stock Nov 9 LLVM rlib after the Forge archive
was refused even though the unused LLVM definition did not appear
in the symbol trace. Neither negative left an ELF. The linker SHA-256 was
`60af7aeccb86fd2592997a17197ffd2d3f5e121a9d7953459d6825d0f70667e9`.

Do not combine this diagnostic archive with the stock sysroot. The next
gate is a complete provenance-checked Forge sysroot through real OSDK,
then the paired QEMU TCG replay. This reduced native link is not a
kernel boot, Firecracker run, or default change.
