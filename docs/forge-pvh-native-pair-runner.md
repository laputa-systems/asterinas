# Guarded OSDK build with native core and alloc

This opt-in runner implements the path in the
[paired sysroot preflight](forge-pvh-native-pair-preflight.md).
It pins the pristine proven guest tree, exact toolchain, OSDK, Forge backend,
native sysroot, code-free compiler_builtins carrier, the two reviewed runtime
objects, vDSO, and initramfs. The integer triad object was recovered
byte-identically from the reviewed source. The script neither changes the
normal default nor runs a guest.

Run inside the pinned Alpine environment with the public inputs bound
read-only, the paired sysroot mounted over the pinned guest target library
directory, and the selected scratch root writable. Use the existing offline
registry cache; do not seed target Rust artifacts. The OSDK executable
expects the pristine tree mounted at /work/asterinas.

```sh
bash test/qualification/forge-pvh-native-pair.sh --budget-probe SCRATCH
bash test/qualification/forge-pvh-native-pair.sh \
    SCRATCH /work/asterinas CARGO_OSDK FORGE_PLUGIN \
    REVIEWED_MEMORY_OBJ REVIEWED_DIV_OBJ INITRAMFS OFFLINE_CARGO_HOME
```

The runner refuses less than 2.5 GiB free before creating a run, and checks a
512 MiB reserve before each recorded guest compiler invocation and final link.
Every run uses new target/temporary paths with guest incremental codegen
disabled. A compiler/link failure leaves its own logs intact. Prefer a
same-backend stock-pair control with identical configuration for any causal
comparison; the earlier paired TCG evidence is a separate runtime-only
diagnostic and a historical baseline.

The exact OSDK wrapper removes the two build-std arguments for only its
generated pvh_boot kernel package. It pins the Rustflags, records guest
compiler arguments, fails on a foreign backend, and keeps host compilation
separate. The linker admits the three diagnostic sysroot archives, fresh
target inputs, and the two reviewed runtime objects. It rejects ambiguous
runtime contributors, dependencies outside the expected roots, undefined or
dynamic output, and a carrier contributing code. The raw ELF is saved
before OSDK's e_machine rewrite; the shipped diagnostic checks that no
other bytes changed and that the Xen PVH note survives. The resulting pair,
if any, goes to the separately pinned TCG harness.

## First cold run

After the capacity gate cleared, a fresh target compiled 126 guest Rustc
invocations with direct Forge and no fallback, then stopped at aster-core.
The generated Cargo.lock, Cargo.toml, and x86_64.ld were byte-identical to the
preserved verified mixed-guest configuration. The first compiler-visible error
was three component proc-macro panics in init.rs (26, 43, 267):
"cannot get metadata." No kernel link ran.

Replaying the hidden host subprocess with the same inherited environment
isolated the cause: `cargo metadata --format-version 1` started a host rustc
capability probe with the **global guest RUSTFLAGS**. The strict wrapper
correctly refused "Forge backend leaked to host target". Without those
inherited flags the host metadata command succeeds. The runner now routes the
same guest flags through `CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS`, not
`RUSTFLAGS`, and pins the three generated configuration files before and
after Cargo. A fresh host-subprocess replay on the pinned surviving OSDK input reproduced
the rejection with global flags and accepted the same flags when target
scoped. The Cloud executor rolled back before the full retry entered
codegen, losing local native artifacts; regenerate and recheck the pinned
pair/runtime inputs before repeating the full bounded cold target.

**Status:** first cold target reached aster-core; no accepted native-pair
kernel link or boot is recorded.

## Recover the pinned inputs after a Cloud reset

Keep each artifact in a separate private directory and compare the bytes
before starting the runner. Missing pins are a stop condition, not permission
to select a stock archive or an alternate backend. The first native guest
link still has to pass the complete LLD/provider audit.

| Input | Rebuild entry point | Required SHA-256 |
| --- | --- | --- |
| Integrated Forge plugin | Forge source `d3fd647fd51661a3f245e423609a811590400751`, pinned Nov 9 musl build with the backend feature, same reviewed toolchain and environment | `6e2e2933ee9f9df7cbc2df23570e0d97a85478ba3f1c6bca174761f8ee555dbb` |
| Core RLIB / RMETA | Cold OSDK capture; paired witness `replay.sh core CAPTURE OUT forge` | `28d50a021b9a91876852f8ce14090807a58094d00f5e6906a662c454f37cd804` / `112c5e597fb034b6ea713ca1d8c8549b273e086dd669f04bd86c81499e8f895d` |
| Paired builtins RMETA | `replay.sh compiler_builtins CAPTURE OUT metadata-only CORE_RMETA` | `e8e848e84f64c74ac120226668a1b18d625bc1b21bac3077a8c2caa6fa7a7d32` |
| Alloc RLIB / RMETA | `replay.sh alloc CAPTURE OUT forge CORE_RMETA PAIRED_BUILTINS_RMETA` | `97dc449dd1e5ef5241b7b2b28a9514046cfe34f9a7def948d8f87b89ad1b280f` / `9c5097e9695c4aafc78d2d1b844fc3185820c8f152af93d82c0e6c2013ba3669` |
| Builtins metadata carrier | `carrier.sh PAIRED_BUILTINS_RMETA FRESH_OUT` | `7d379443662112d5b4cd8314051512927a0d7cbc21bfc0043f8b0a949dfef870` |
| Native memory object | Reviewed memory source fixture from Forge `d888ee5ed131e041a6b7cbc0a0d1ab443f412bbf`, compiled using the integrated plugin above as in the paired witness | `cf6cd4444492d6369a7c75bf710e24e7b635e52e6449d2515d62bf2f7afa8139` |
| Native integer division object | Forge `503049cc277576726d9b4ebb0515bae705af8dde`, `tests/asterinas-binary128-add-oracle/emit-quad-add.sh CAPTURE NEW_OUT FORGE_PLUGIN i128-div` | `a7f0f1022db13e309d8d6269bb061f2d2ff12d258fcab971bc58ea28d3974c91` |

The paired replay commands, exact capture hashes and mount paths are in the
[published witness](forge-pvh-core-alloc-witness.md). The narrow original
compiler_builtins capture used by the division fixture is the pinned Nov 9
OSDK capture with argv SHA-256
`f82ba3bb581ffe564611a725b477587365e6c5447684003c6628ae5d49029a0c`.
Run the division fixture's `run-i128-div-reference.sh FORGE_OBJECT` before
using its rebuilt object. The memory C guard-page/overlap checks and 52-body
graph audit must also pass independently. Restore no LLVM target objects
into the candidate guest sysroot; the assembly-only memory compiler child
may see its exact, separate LLVM-control metadata pair, not their RLIBs.

### Rollback-safe execution order

On the one bounded recovery attempt, the new OSDK capture again reproduced
all three pinned command hashes and both stock control metadata hashes.
The integrated Forge build reached its backend crates after isolating its
Cargo config, but the Cloud executor rolled back before a sealed plugin
or runtime pair was observed. No portable binary archive was made, and
no cold rerun, final link or boot was accepted. Keep the existing reviewed
source revisions as authority.

1. **Use separate writable parents for OSDK and Forge.** Bind the surviving
   pinned Alpine toolchain/registry inputs read-only at `/work`. For the
   integrated Forge build bind its own writable scratch at `/mnt`, check
   out the exact d3fd647 source at `/mnt/forge`, and symlink
   `/mnt/cargo-home/registry` to `/work/cargo-home/registry`. Do not share the
   OSDK capture's parent `.cargo/config.toml`: it changes Forge's offline
   registry selection and causes a false dependency error. Build from
   `/mnt/forge` without that config:

   ```sh
   export PATH=/work/tc09/bin:/usr/bin:/bin LD_LIBRARY_PATH=/work/tc09/lib
   export CARGO_HOME=/mnt/cargo-home CARGO_TARGET_DIR=/mnt/target
   export CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
   export RUSTFLAGS=-Ctarget-feature=-crt-static
   cargo build --locked --offline -p rustc_codegen_forge
   sha256sum /mnt/target/debug/librustc_codegen_forge.so
   ```

   Use exactly this backend build for the full guest and paired native
   core/alloc. Build the separate 503049cc division checkout with the same
   canonical Alpine paths and command in its own fresh scratch.
   Do not run a workspace-wide Cargo fetch; the selected backend's exact
   lock closure is already in the preserved cache.
2. **Checkpoint pinned stage outputs before starting the next long stage.**
   Retrieve the actual OSDK capture using the capture wrapper and exact
   generated flags in the paired witness. Its old LLVM-control metadata
   copies are only used for the reviewed memory fixture and its assembler
   stub: core
   `3862bfc86290b2c5c8d2d8337d8c4b2146991f7224c20aa5fa7c78d2e0a3be17`,
   compiler_builtins
   `0d84ae4c48d95bc57aaddbe5861585f423b61cc027bee77c0b177c4195a88833`.
   Keep these metadata files separate from the candidate pair. Preserve
   captured source/argv receipts before reclaiming only the private Cargo
   capture target. Do not remove the original OSDK/PVH baseline or another
   lane's artifacts. Stage the native pair and carrier using the checked-in
   commands above. Regenerate the exact memory and division objects and run
   their independent checks before adding them to the candidate.
3. **Seal only the exact artifacts.** Stage a private envelope containing
   these relative paths and no logs, credentials, raw build directory,
   absolute host paths, original LLVM object archives, or unrelated files:

   ```text
   plugin/librustc_codegen_forge.so
   sysroot/libcore-2c2044010f3fdaf7.rlib
   sysroot/libcore-2c2044010f3fdaf7.rmeta
   sysroot/liballoc-4726be96f0d1a99a.rlib
   sysroot/liballoc-4726be96f0d1a99a.rmeta
   sysroot/libcompiler_builtins-ec5498c06180fc36.rlib
   providers/mem-forge.o
   providers/forge-i128-div-probe.o
   SHA256SUMS
   ```

   Put the **expected**, not self-reported, hashes from the table in
   SHA256SUMS. Require exactly these eight explicit payload files and
   `sha256sum -c SHA256SUMS` before packaging. To make a repeatable
   capsule, from the envelope root, pass the following fixed list to
   GNU tar and a bounded compression worker:

   ```sh
   set -eu
   sha256sum -c SHA256SUMS
   tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - \
       SHA256SUMS plugin/librustc_codegen_forge.so \
       sysroot/libcore-2c2044010f3fdaf7.rlib \
       sysroot/libcore-2c2044010f3fdaf7.rmeta \
       sysroot/liballoc-4726be96f0d1a99a.rlib \
       sysroot/liballoc-4726be96f0d1a99a.rmeta \
       sysroot/libcompiler_builtins-ec5498c06180fc36.rlib \
       providers/mem-forge.o providers/forge-i128-div-probe.o |
       zstd -T1 -3 -o ../forge-native-pair-inputs.tar.zst
   sha256sum ../forge-native-pair-inputs.tar.zst
   ```

   Store only a verified capsule privately if a workspace checkpoint
   destination is available. On restore, require matching capsule digest,
   the exact listed files, and all individual pins; no artifact release
   or public sharing is needed. The source revisions and individual
   hashes stay authoritative.
4. **Retry only once all pins survive.** Start a fresh guarded receiver with
   the recorded capacity margin and target-only Forge flags. Require every
   expected compiler receipt, a real audited native final link, and
   OSDK's two-byte-only header change before paired TCG. Do not substitute
   the earlier runtime-only guest for this result.
