# Native core/alloc guest replay preflight

This is the smallest demonstrated path toward an OSDK guest that uses the
[paired native core and alloc](forge-pvh-core-alloc-witness.md) and only the
reviewed native runtime providers. It is not the earlier [runtime-only
guest boot](forge-pvh-tcg-pair.md), which retained stock core/alloc, and it is
not a full compiler_builtins archive. No enlarged guest build, guest boot,
KVM, or default change was attempted here.

## What was verified

- The exact native pair works through **normal Rustc target sysroot discovery
  and final linking**, not only the earlier manual LLD witness. Stage the
  sealed RLIB/RMETA pairs as `libcore-2c2044010f3fdaf7.{rlib,rmeta}` and
  `liballoc-4726be96f0d1a99a.{rlib,rmeta}`.
- Wrap the exact paired compiler_builtins metadata using
  `test/qualification/forge-core-alloc/carrier.sh RMETA FRESH_OUT`.
  This named diagnostic RLIB contains one symbol-free ELF relocatable
  member with a single non-allocatable, excluded `.rmeta` payload and no
  compiled Rust code, native libraries or executable sections. A
  round-trip comparison verifies the metadata bytes; a wrong input fails
  the digest check. Do not use a real stock compiler_builtins RLIB.
- Mount only those five files over the guest target library directory
  of the pinned Nov 9 toolchain. Keep host target libraries separate.
  The mini-witness's direct compiler invocation used the reviewed Forge
  plugin (`6e2e2933ee9f9df7cbc2df23570e0d97a85478ba3f1c6bca174761f8ee555dbb`)
  and the source/target flags from the paired witness. Request ordinary
  link output rather than `--emit=obj`; keep the Forge backend and no-fallback
  switches. Remove the explicit `--extern core`, `--extern alloc` and
  metadata search overrides from the manual test, and pass these inputs:
  `-C link-arg=/mnt/provider/start.o`,
  `-C link-arg=/mnt/provider/mem-forge.o`,
  `-C link-arg=--dependency-file=/mnt/cold/witness.deps`,
  `-C link-arg=-Map=/mnt/cold/witness.map`. There is no separate loose
  compiler_builtins metadata file in this guest sysroot.
- The tiny executable exited 0, 41, 42, 43 for correct, absent, invalid, and
  wrong IPv4 input. Its map attributed the real parser to native core,
  lossy UTF-8/heap work to native alloc and four memory functions to the
  reviewed Forge memory object. The carrier appeared in the complete LLD
  input list but contributed no linked sections. Omitting the memory
  object made the normal Rustc link fail on strlen/memcmp/memset/memcpy.
- A **real baseline guest dependency cannot be reused**: the retained
  funty 2.0.0 metadata from the validated mixed PVH image is accepted
  by the stock Nov 9 control but rejected by the native pair (E0460
  naming core). A bounded strict Forge compile of the exact same registry
  source, no features and the saved OSDK target flags, emitted a fresh
  funty archive; a dependent metadata check accepted it. This is a leaf
  source check, not the full original command replay or kernel build.

| Preflight artifact | SHA-256 |
| --- | --- |
| Excluded metadata carrier RLIB | `7d379443662112d5b4cd8314051512927a0d7cbc21bfc0043f8b0a949dfef870` |
| Normal-Rustc tiny ELF | `2db165ea331616b9def83a2287825280593eb567654f79bb68447c4c8b0f174f` |
| LLD dependency receipt | `9ac75a7c23c15bfb8f971afa9b8452e0668a1c77aff5b5e4509e3439157821a3` |
| LLD map receipt | `2a8aac8b1c1d92658888a98c70042d2b5f483a9bcfbaf408a8f75f1562979e6a` |
| Old funty metadata (stock-core control) | `fa550acb57629bc890d5ef02b8c12d120dbe245b182bb5bc4b704707d75bae6d` |
| Pinned funty registry source | `80ed0f32d074276978813085e7288e412f9100e9a082b0e3ae044006a8fc7fad` |
| Fresh Forge funty archive | `89f54d87c00425712831540d2d4e29a71c0b56b5a5843500ca0ef963c1987603` |

## Next executable OSDK replay

1. Pin the proven Asterinas source (0fb0860c0af7433a74af51f55e46dd0c69907b49),
   locked dependency graph, OSDK host binary, current reviewed Forge
   backend, PVH flags/patch, vDSO, both exact init archives, and linker.
   Reproduce a stock-pair control using the same backend and config if
   claiming that differences are solely due to the sysroot. The previously
   verified mixed ELF remains an additional historical baseline.
2. Use a new target tree. The target Rust dependency closure must be
   compiled against the new core/alloc identities, rather than exchanging
   the RLIBs underneath old metadata. Only host tools and host-only
   build-script/proc-macro artifacts can be considered for reuse, and only
   at matching fingerprints and pinned host toolchain. Preserve actual
   Cargo/OSDK guest options, and record every target rustc invocation.
3. For the one explicitly selected OSDK generated kernel package, use an
   absolute, path-checked Cargo wrapper that removes **exactly**
   `-Zbuild-std=core,alloc,compiler_builtins` and
   `-Zbuild-std-features=compiler-builtins-mem` from that package's target
   build. This is a private diagnostic override, analogous to the original
   prebuilt-sysroot qualification. Keep all other invocations unchanged.
   The target-only rustc launcher must pin the Forge plugin, refuse
   competing backend or incremental arguments, and preserve no-fallback
   behavior. Keep the diagnostic sysroot files read-only.
4. Before kernel link, recover and re-audit the exact memory and signed/
   unsigned integer-division runtime providers. The former is the verified
   source replay `cf6cd444…`; the latter is a separate provider check
   (Forge source 503049cc). Supply them explicitly at the final link only.
   No stock compiler_builtins objects or extra placeholder functions are
   permitted. Audit the complete LLD dependency list, map ownership,
   actual ELF, absence of undefined/dynamic symbols, and required runtime
   symbols. If the new guest requires a new helper, stop at that missing
   symbol rather than adding an unreviewed provider.
5. Keep output isolated; set CARGO_INCREMENTAL=0 for this diagnostic after
   pinning it in both sides. The preserved full target is approximately
   2.8 GiB, roughly 1.4 GiB of which was incremental; budget at least
   2.5 GiB free for a private nonincremental attempt including linker
   temporaries and a workspace reserve. Less than 2 GiB was available
   when preflight ran and other lanes were active, so no full target was
   started. Record every target compiler receipt and first actual blocker.
6. Only after the audited link passes, derive the OSDK PVH image by the
   exact header rewrite and run the paired QEMU TCG positive and
   missing-init controls. A guest boot here would still be a **diagnostic
   runtime slice + native core/alloc**, not admission of standalone full
   compiler_builtins or any normal fleet default.
