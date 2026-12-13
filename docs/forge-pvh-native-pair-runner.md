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
