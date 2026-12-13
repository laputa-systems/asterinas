# Opt0 native core and alloc: paired PVH guest receipt

This is an opt-in x86-64 Asterinas diagnostic, not a default transition, an
entire native compiler_builtins archive, or a KVM/Firecracker qualification.
Guest source is `0fb0860c0af7433a74af51f55e46dd0c69907b49`; the host
opt0 backend is rebuilt from Forge `d3fd647fd51661a3f245e423609a811590400751`
and pinned by the adjacent native-pair runner. The guest keeps identical
native core/alloc archive bytes and the existing executable-code-free
compiler_builtins metadata carrier. Only the reviewed memory object and
the exact four-entry signed/unsigned div/rem object provide builtins.
Quartet source: Forge `f01665126781d0a36dd8ac7bc6adf66273e55b06`.

A fresh locked OSDK target recorded 134 target dispatches. 131 completed,
two were expected unsuccessful autocfg probes, and the final generated
kernel reached LLD. The original triad link refused only `__umodti3`,
referenced by native core's u128 lower/upper hexadecimal formatters.
Replaying only that final Rustc command preserved every persistent final
CGU byte and all linker operands modulo Rustc's fresh temporary path;
the actual generated symbols.o was captured, not synthesized.

The final diagnostic relink changed only the additional reviewed provider
object (quartet replacing triad) and relocated the temporary symbol and
empty raw-dylibs paths and the output path. It used the original resolved
guest lock, linker script, generated source/config and declared native
operands. The complete LLD dependency set contained **136 inputs** and
**637 x86-64 ELF relocatable members**, no LLVM bitcode or stock runtime
objects. Map ownership: native core 2,624 sections, native alloc 1,002,
metadata carrier zero. The five memory roots reached 74 retained
allocatable provider sections through 123 distinct relocation edges;
the four division/remainder roots reached 14 sections through 14 edges.
All nine entries were unique at their linked addresses, every retained
provider relocation stayed within its retained closure, and no undefined
symbols, interpreter, or dynamic segment survived.

The ELF entry was `0x08001248`, with Xen PVH note type 0x12 describing
physical entry `0x08001238`. The replay performed the exact two-byte
OSDK `make_elf_for_qemu` normalization at offset 18, with all other bytes
identical. Paired QEMU 11.0.5 TCG, q35, one vCPU, pinned firmware and
initramfs, verified:

| image | /init | missing /init |
| --- | --- | --- |
| earlier mixed stock-core/alloc control | 33, one PID 1 marker | 65, no marker |
| native core/alloc + scoped runtime | 33, one PID 1 marker | 65, no marker |

The missing-init kernel reached initramfs and reported that it had
neither an initramfs init nor a usable root filesystem. Positive marker:
`ASTERINAS_PVH_INIT_PID1_OK`.

| evidence | SHA-256 |
| --- | --- |
| Raw linked ELF | `66410c1fac975b3c59ce7a5d158c097945b2a8c6521f0f3a7c9a7416019cb193` |
| OSDK-equivalent normalized ELF | `33ea85a42856e90bc50b47458aa933222a4944aceff1e33fbd462ac97086db9b` |
| LLD dependencies | `a8a681796df80ad3859cd58715388eefb1368fcdf445b13fe15c6e1a2430b6cc` |
| LLD map | `dc8300abaed4f39b7b3d5cc9d20639847f947639872759b7d69f4fb7986feeee` |
| LLD extraction | `fa5bd23dc155edf9959b043436253fe3ce4f3f2dbeda8b2f72544a4ee12bb696` |
| Four statuses | `e1587075e1249395021ebe66628cd75e5e449947ccdf45c493be9746abf7b` |

See [runner and recovery](forge-pvh-native-pair-runner.md) and
[paired TCG harness](../test/qualification/forge-pvh-tcg-pair.sh).
Only the captured final relink ran with the quartet for this receipt;
the updated cold runner pin does not imply a second cold build completed.
No binaries or runtime artifacts were published.
