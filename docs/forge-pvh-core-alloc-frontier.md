# Forge core and alloc: cold OSDK codegen checkpoint

This is an intermediate diagnostic, not a complete Forge sysroot. Start from
the pinned November 9 Linux-musl toolchain, compiler commit
5b7b37aefcb5b2fba3c2392bc9065b9e4602d494, target x86_64-unknown-none. The
working guest kernel source still uses the captured OSDK inputs and retains
the separately qualified diagnostic runtime. No KVM or default changed.

## What was observed

The fresh actual OSDK `cargo osdk build` was captured with
`test/qualification/forge-core-alloc-capture.sh`. The control capture used
LLVM for primary codegen up to the intentional alloc stop, to provide
Cargo's metadata dependencies; no product from that capture counts as a
Forge artifact. Direct rustc replays of the real `core` and `alloc` argument
vectors then selected the Forge backend explicitly, not via a fallback
wrapper. Both returned successfully and produced a link archive plus metadata:
core had many compiled CGU objects (about 3.6 MiB archive), alloc had four
(about 1.3 MiB). No runtime linker or boot was run in this diagnostic. Core had
no external crate; this first alloc compilation used the exact OSDK
LLVM-control `core` and `compiler_builtins` **metadata only**.

The workspace reconnected to an earlier snapshot immediately afterward.
The output archives and raw command logs from that pass did not survive, so
no artifact digest, deterministic replay, native-core-to-alloc composition,
or successful executable is asserted. The last codegen backend used was
the locally integrated Forge commit eb19a16d8e21a5f35aa171a3cfa8c3266d05e0b8
(binary SHA-256 071f61ee24d981ee53be1001cbf1be891bf2625608679d7b455c1d0e9f6af51c).

## Reproduce and qualify

1. Use a fresh writable OSDK workspace and target directory in Alpine,
   at the repository path expected by the locally built pinned OSDK.
   Place the exact cargo and rustc executables in PATH, use the existing
   frozen registry cache offline, and set RUSTC to /work/tc09/bin/rustc.
   The observed rustc binary SHA-256 was
   5fcbc97a7f522e5fc88dfe5d9071139a13b1ac027b0d87cfe48dafd514660d31.
   The OSDK host executable SHA-256 was
   34ccab2ab284bd550c484c3499a32f1745bf62dae830c2e25e5f2c5d34755b8e.
2. Use an absolute executable wrapper path (set its executable bit or use
   an executable wrapper invoking Bash) as RUSTC_WRAPPER. Set
   FORGE_SYSROOT_CAPTURE_DIR to an existing fresh directory, then run
   `cargo osdk build --target-arch x86_64 --boot-method vmm-direct --initramfs "$INITRD" -o "$OUT"`.
   The expected capture-only terminal error is rustc wrapper exit 99 on
   alloc. Keep the recorded cwd, OUT_DIR and raw NUL-delimited argv for
   both crates. The captured flags included debuginfo=2, static relocation,
   relro off, unwind tables on, red zone off, and +ermsb.
3. Re-run each recorded command in the recorded cwd with the pinned rustc
   binary, no RUSTC_WRAPPER, and a fresh output directory. Verify crate,
   canonical source, target, and pinned rustc before editing the argv.
   Change only the output directory and `--emit` to separate metadata and
   rlib paths, then append `-Zcodegen-backend=/absolute/verified-plugin.so`.
   Use a clean allowlisted environment (PATH, LD_LIBRARY_PATH, recorded
   OUT_DIR, FORGE_EXPERIMENTAL_X86_NONE=1, FORGE_NO_LLVM_FALLBACK=1).
   Do not carry over backend/cache/diagnostic flags, incremental state or
   prebuilt code. Keep full source and pinned toolchain manifests.
4. For the first alloc isolation, copy the explicitly named control
   `.rmeta` files into a metadata-only input directory. For the paired
   replay replace its core extern with the newly emitted Forge
   `.rmeta`, and label compiler_builtins metadata separately. The later
   link must not have either the stock core/alloc rlibs or the LLVM-control
   archive search paths. Record artifact digests, compiled ELF member
   inventory, and a second clean replay.
5. Link a small freestanding witness with the reviewed native core and alloc
   archives and independently qualified runtime objects. Require the final
   link map to attribute actual reached code to **both** archives, no LLVM
   competitor and no unresolved code. The witness should exercise a
   nontrivial allocator-backed operation through stock-source alloc and a
   non-inline core routine, with missing-provider and wrong-provider
   negatives. Only then expand to the same-input OSDK guest diagnostic.
   A full Forge compiler_builtins build remains a separate gate.

The earlier paired PVH TCG boot is a separate milestone and used stock
core and alloc, not the archives observed here.
