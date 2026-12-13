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
