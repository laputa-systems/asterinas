# Paired native core and alloc: pinned executable witness

This is a freestanding x86-64 executable, not a full Forge sysroot or guest.
The earlier TCG witness retained stock core and alloc. This test builds and
uses both native archives but does not build all compiler_builtins, change
defaults, or imply KVM/Firecracker qualification.

## Reproduce

1. [Capture the actual OSDK guest invocations](forge-pvh-core-alloc-frontier.md).
   The exact argv hashes expected by the checked-in replay are core
   `a4206872de7c829f95aa5f855f8d92bc5162b83a6debc468f7db22f22e8bbf04`,
   alloc `5a820f99e6c99c91ce6d0052e6b8b9c6ec80491aaedc40c541f9d62416d98cca`,
   and compiler_builtins
   `d9ed689e39209f1c6d0731889295e0f33848e631339490673fb762ca1a5996c2`.
   This is the original dev codegen profile including debuginfo=2,
   static relocation, no red zone, and +ermsb.
2. In pinned Alpine, mask both the capture Cargo target tree
   `/mnt/cargo-target` and the stock
   `/work/tc09/lib/rustlib/x86_64-unknown-none/lib` with empty tmpfs mounts.
   The reviewed d3fd647 Forge backend
   (SHA-256 `6e2e2933ee9f9df7cbc2df23570e0d97a85478ba3f1c6bca174761f8ee555dbb`)
   is available read-only at `/mnt/plugin/librustc_codegen_forge.so`.
   Run the checked-in `replay.sh` from a fresh output directory:

   ```sh
   sh -c 'exec bash /mnt/replay.sh "$@"' -- core /mnt/captured/core /mnt/core-forge forge
   bash /mnt/replay.sh compiler_builtins /mnt/captured/compiler_builtins \
       /mnt/builtins-paired-meta metadata-only /mnt/core-forge/libcore.rmeta
   bash /mnt/replay.sh alloc /mnt/captured/alloc /mnt/alloc-forge-cold forge \
       /mnt/core-forge/libcore.rmeta /mnt/builtins-paired-meta/libcompiler_builtins.rmeta
   ```

   There is no builtins link or object request. The metadata frontend
   records the new core identity. Old LLVM-control builtins metadata was
   rejected with E0463 because it names its original core. The independent
   LLVM control follows the same sequence in a different scratch directory
   with `llvm-control` in place of `forge`, and its own matching metadata.
3. Copy the fixture source to `/mnt/witness.rs` and assemble `start.S` with
   GNU `as --64`. Keep stock target objects and Cargo objects masked, and
   compile the direct target witness:

   ```sh
   FORGE_EXPERIMENTAL_X86_NONE=1 FORGE_NO_LLVM_FALLBACK=1 /work/tc09/bin/rustc \
       /mnt/witness.rs --edition=2024 --crate-name witness --crate-type bin \
       --target x86_64-unknown-none -Cpanic=abort -Crelocation-model=static \
       -Cno-redzone=yes -Ccodegen-units=1 -Csave-temps \
       --emit=obj=/mnt/witness-temps/witness.o --out-dir /mnt/witness-temps \
       --extern core=/mnt/core-forge/libcore.rmeta \
       --extern alloc=/mnt/alloc-forge-cold/liballoc.rmeta \
       -L dependency=/mnt/builtins-paired-meta \
       -Zcodegen-backend=/mnt/plugin/librustc_codegen_forge.so
   ```

   The separate Forge allocator object retained by `-Csave-temps` defines
   only `__rust_no_alloc_shim_is_unstable_v2` (pinned mangling), not an
   alternate allocator. The LLVM control uses its own compiler-emitted
   allocator bitcode instead; that bitcode is never input to the Forge link.
4. Compile and qualify the pinned
   [memory provider source fixture](https://github.com/laputa-systems/forge/tree/d888ee5ed131e041a6b7cbc0a0d1ab443f412bbf/tests/asterinas-memory-native)
   with matching original LLVM-control core metadata SHA-256
   `3862bfc86290b2c5c8d2d8337d8c4b2146991f7224c20aa5fa7c78d2e0a3be17`.
   For this replay the integration plugin pin from step 2 replaces the
   fixture's older plugin pin. The source lives at `/mnt/runtime/memory.rs`;
   its `pinned` link points to the exact rust-src compiler-builtins `src`
   directory. The cold assembler stub needs only the matching control pair
   of metadata files in the otherwise empty target sysroot. LLVM MC is used
   for literal global assembly only, not for Rust function codegen in the
   Forge memory input. Verify the fixture's three upstream source digests,
   disassembly graph and vector/guard-page checks in both modes.
5. Invoke the checked-in `link.sh` from the host with the pinned Rust LLD,
   an explicit launcher for its musl loader if needed, the sealed input
   manifest for the mode, six inputs in order, and fresh output path:

   ```sh
   bash link.sh forge PINNED_LLD forge.inputs.sha256 START_O WITNESS_O \
     GENERATED_ALLOCATOR_O NATIVE_CORE_RLIB NATIVE_ALLOC_RLIB NATIVE_MEMORY_O \
     FRESH_OUTPUT STOCK_LLVM_BUILTINS_RLIB_FOR_NEGATIVE
   ```

   The sixth input is solely the qualified memory fixture object, not a
   compiler_builtins archive. No linked integer division, floating-point,
   or other compiler-runtime provider was needed. In `llvm-control`, use
   `llvm.inputs.sha256` and omit the final optional competitor.

## Verified receipt

Two cold native replays produced byte-identical core (16 ELF64 x86-64 REL
CGUs) and alloc (four) rlibs and metadata, and paired compiler-builtins
metadata only. A fresh link of the repeated native archives reproduced the
same ELF. The memory input itself passed the reviewed independent 52-body
no-cycle/indirect-call check, and alignment, overlap, guard-page and DF vectors.
The supplied native/LLVM artifacts must match all six hashes in their
respective checked-in input manifests.

| Artifact / receipt | SHA-256 |
| --- | --- |
| Forge core metadata | `112c5e597fb034b6ea713ca1d8c8549b273e086dd669f04bd86c81499e8f895d` |
| Forge alloc metadata | `9c5097e9695c4aafc78d2d1b844fc3185820c8f152af93d82c0e6c2013ba3669` |
| Paired compiler_builtins metadata only | `e8e848e84f64c74ac120226668a1b18d625bc1b21bac3077a8c2caa6fa7a7d32` |
| Forge executable | `34878f39f19b0ed9ab34ed04ab5fc370be9cc64a9cdec778dd31b7338122c990` |
| LLVM control executable | `93837a5d548d22640be0203f85f4e14d2d9a7057f86699947f61a93c7f75d171` |
| Forge map | `57fb7241dde192bee873d97e657fd59f91cd3905d7b7f5b05648eb02ab2e2e45` |
| Forge LLD dependencies | `5a6ade4e25031a70771998f15b4363850841e8fc625cdbe17e73a57ddd8b9c96` |
| Shared four-case exit TSV | `d738947e44bcaf7e20b08f0a095b2d130fc936127265ee51b7b1afa5992ccff0` |

Both links exited 0 for the correct input and 41 / 42 / 43 for absent
argument / malformed address / wrong address. The Forge witness directly
calls `Ipv4Addr::parse_ascii` at 0x20d7c0 (native core) and
`String::from_utf8_lossy` at 0x216a80 (native alloc); the latter must produce
exact replacement characters, actually allocate, and later deallocate.
The four required memory roots are attributed to the native memory object.
There is no interpreter, dynamic segment or undefined symbol. Each of four
omission links failed with that input's named missing symbol. Swapping
the real LLVM core failed the sealed input digest check. Appending the
actual stock builtins archive (SHA-256 `0846208dbcb73062d5a47114af46a54734e74fedca78f608459d0604fcbd2036`)
could still link, but was rejected by the complete linker dependency
audit even as an unused competitor.

Next gate: extend this native core/alloc pair into the exact OSDK guest
replay, with independently qualified compiler-runtime objects and final
provider attribution. The original paired TCG test used stock core/alloc
and provides only the baseline for that new comparison.
