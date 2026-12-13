# Exact Nov 9 PVH compiler-runtime link replay

This is an opt-in qualification of one direct-PVH x86-64 debug link, not a
release, sysroot upgrade, build-std replacement, or all-Forge guest. The
baseline has Forge guest codegen but stock Nov 9 LLVM `core`, `alloc`, and
`compiler_builtins`. The candidate replaces only the latter's native linker
input; stock `core` and `alloc` are intentionally unchanged.

## Capture and replay

1. Check out Asterinas `0fb0860c0af7433a74af51f55e46dd0c69907b49` into a
   dedicated checkout. Rebuild/capture the mixed baseline as documented in
   the paired TCG witness. Use the exact Nov 9 musl rustc, OSDK, Forge backend,
   vDSO, target/profile, isolated Cargo/target directories, and pinned inputs.
   Keep the generated `asterinas-run-base` working directory, linker script,
   and target archives. Do not change global Cargo or rustup configuration.
2. Capture just the top-level guest link. In the generated
   `asterinas-run-base` directory run
   `cargo rustc --features pvh_boot --target x86_64-unknown-none --profile dev -- -Clinker="$capture_script"`
   with the saved guest flags and standalone pinned Cargo, using prebuilt
   target `core`/`alloc`/`compiler_builtins` (no `-Zbuild-std`). If reconstructing
   the compiler invocation directly from the warm build instead, pass that
   same linker flag to the binary's rustc only. Use absolute paths:
   `capture_script` is the executable `forge-pvh-capture-link.sh`,
   `PVH_CAPTURE` is an unused receipt directory and `PVH_RUST_LLD` is the
   pinned `rust-lld` in the Nov 9 musl sysroot. Export the two `PVH_*`
   variables only for that invocation. The wrapper refuses the wrong linker,
   stock archive, linker script, or unmodeled arguments. It copies transient
   objects before rustc deletes them and records argv, resolved inputs, their
   SHA-256 values, cwd, and linker environment.
3. Review `inputs.sha256` and pin its digest independently, rather than
   regenerating it after an input changes. Keep capture and build directories
   in place; their machine-local paths and large receipts are not committed.
   Compare the captured control against the original mixed TCG witness:
   `sh forge-pvh-replay-link.sh "$capture" "$manifest_sha" "$original_elf" "$fresh_control"`.
   The original witness SHA-256 is embedded; all six PT_LOAD ranges must
   match in geometry and bytes. Whole-file hashes can differ in ELF machine
   header and debug metadata.
4. Run the same invocation with a different fresh output directory and
   append `--without-runtime -`. The link must fail on exactly `memcpy`,
   `memmove`, `memset`, `memcmp`, `strlen`, `__divti3`, `__modti3`, and
   `__udivti3`. This isolates post-GC live demand. LLD may extract many
   additional reference members beforehand, including floating-point helpers
   and probestack; none survive this exact link. Never mix stock native
   members into the replacement archive.
5. Hash the two independently verified pinned-source Forge ET_REL objects;
   name them `reviewed-forge-memory.o` and `reviewed-forge-division.o`.
   Create the regular archive with
   `ar crsD "$runtime_archive" reviewed-forge-memory.o reviewed-forge-division.o`.
   Verify the listed member names and payload hashes. Use a new output
   directory and append `"$runtime_archive" "$runtime_sha"` to the replay.
   It replaces the single stock archive argument, preserving all other
   inputs and emitting LLD dependency, map and extraction receipts.
6. Independently inspect the candidate before boot: all eight live roots
   must have exactly one definition at the reviewed member's map address;
   follow retained memory comparison and integer division code to the native
   worker sections and check for recursion and unintended providers; confirm
   no unresolved or dynamic symbols and no stock builtins archive in the
   LLD evidence. Verify the Xen PVH note and supply both the raw ELF and the
   OSDK-normalized ELF (only the two e_machine bytes change) to
   `forge-pvh-tcg-pair.sh`. This script does not constitute full sysroot
   qualification, native KVM qualification, or a performance result.

The unchanged mixed witness retained eight public runtime entry points and
two local workers (ten code sections, 1,776 bytes). Its pinned LLVM core
and alloc contributed 174 and 35 text sections respectively. This is why
the replacement can be bounded to one exact link but must not be described
as eliminating LLVM from the guest.

## Reviewed replay result

The exact audited candidate used two Forge-only member payloads: memory
`bf212bfe71fad9ad299b16be567bba00a094d984b22fd01404af2bcb0ec48404`
and division
`a7f0f1022db13e309d8d6269bb061f2d2ff12d258fcab971bc58ea28d3974c91`.
The regular archive digest was
`a6cd746d423aff5697158bd9515eade4092e259f3a7f4bad71c31998cbe452b1`.
Final ownership and native control closure passed for all eight roots and
65 reachable candidate code sections, including comparison closures and
`u128_div_rem`. Candidate raw ELF
`3730d6d9ae9bf39f486192d93fe8a52d3a82dc4cb94979ec5b3708df4b033a2b`;
OSDK-normalized ELF
`6b08c6859d7d092f3e91431ef77cd94864c670163468c5ca23a495a7dec8ce90`.
Both the baseline and the candidate reached PID1 under the pinned QEMU
TCG runner with the pinned initrd; both failed with the expected diagnostic
and no PID1 marker for the missing-init control.
