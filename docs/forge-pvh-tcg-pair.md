# Paired PVH TCG check for a compiler-builtins-only diagnostic

This is a boot witness, not an admission check for a provider archive. Keep the
[link and provider receipt](forge-pvh-provider-handoff.md) next to it. The
candidate must have independently verified same-input LLD provenance: unchanged
guest inputs and stock `core` and `alloc`, replacing only the reviewed
`compiler_builtins` providers. Record the exact raw and OSDK postprocessed
candidate SHA-256 from that check. The script does not accept the baseline as a
candidate. A guest boot alone does not prove any particular runtime routine was
executed or establish a full Forge sysroot, KVM, or Firecracker result.

## Baseline and setup

- Baseline image SHA-256:
  `34e18c3d7cfb741b112c8db8bbc8544bba05c016d8a1de90ab2d0e5167bda963`.
  Built from Asterinas `0fb0860c0af7433a74af51f55e46dd0c69907b49`, Forge
  guest backend digest
  `8c65638e532d0a71546b8e204cbef777184048095d430f2b613d9464f58483e8`
  and the stock pinned Nov 9 `core`, `alloc` and `compiler_builtins`.
- Use the preserved `init.cpio.gz` and `no-init.cpio.gz` archives; exact
  SHA-256 values are enforced in the script. The first 557-byte archive runs
  a static assembly `/init` that checks its own PID, writes the marker to
  `/dev/console`, then calls guest poweroff. The second 51-byte archive has
  no `/init`; it is not a corrupt-archive or early kernel-failure test.
- Run inside the Alpine 3.24.2 environment used for the baseline, with the
  pinned QEMU system x86_64 11.0.5-r0 package
  (APK SHA-256 `f6ec68f51bd96e0a078a7109cfa4d5af039c6357896a9afa8e840a286e6a65db`).
  The runner hashes the installed executable and the preserved SeaBIOS/PVH
  firmware files before running. Mount baseline, archive and candidate inputs
  read-only and use a fresh output directory. No NIC, host disk or KVM is used.

## Replay

```sh
# Baseline only
sh test/qualification/forge-pvh-tcg-pair.sh \
    BASELINE INITRD MISSING_INITRD FRESH_OUT

# Repeat both baseline controls, then run the exact diagnostic candidate twice.
sh test/qualification/forge-pvh-tcg-pair.sh \
    BASELINE INITRD MISSING_INITRD FRESH_OUT \
    CANDIDATE_RAW_ELF CANDIDATE_OSDK_ELF CANDIDATE_OSDK_SHA256
```

The candidate's raw ELF must be x86-64; OSDK's `make_elf_for_qemu` changes
only the two little-endian `e_machine` bytes at offset 18 to `EM_386`.
The TCG image remains ELF64. The fixture pins the original Xen note type
`0x12`, its physical entry `0x08001238` and the ELF entry `0x08001248`.
Both inputs and the supplied candidate are rehashed after replay. Boot uses
QEMU TCG / q35 / max CPU / 1 vCPU / 1 GiB, the same console command line,
and a bounded timeout.

| Input | Required QEMU status | Required guest behavior |
| --- | --- | --- |
| Init archive | 33 | Initramfs ready, kernel launches `/init`, exactly one whole-line `ASTERINAS_PVH_INIT_PID1_OK` |
| Missing-init archive | 65 | Initramfs ready, explicit no init/rootfs diagnostic, no marker |

A timeout, failed loader, or generic panic is not a passing negative.
The QEMU exit device exposes `(value << 1) | 1`, so the expected guest device
writes are 16 and 32 respectively. See the per-case logs and `exit.tsv`.

## Baseline receipt

Fresh replay of the preserved mixed image produced exactly 33 and 65 and
the expected marker/diagnostic. Preflight refused swapped archive roles, the
baseline supplied as the candidate, alteration outside the OSDK
`e_machine` transformation, and an altered Xen note type. None of those
preflight negatives launched a guest. This receipt does not include a native
compiler_builtins replacement candidate.

## Reviewed runtime replacement boot receipt

The exact paired replay passed on QEMU TCG 11.0.5. The existing Forge guest
and stock Nov 9 `core` / `alloc` inputs were unchanged. The link replaced the
stock `compiler_builtins` archive with the reviewed native memory and
integer-division objects. The captured link map uniquely attributed
`memcmp`, `memcpy`, `memmove`, `memset`, `strlen`, `__divti3`,
`__modti3` and `__udivti3` to those objects, with 65 retained native code
sections reachable from those roots and no stock `compiler_builtins` input.

| Witness | Init archive | Missing-init archive |
| --- | --- | --- |
| Mixed baseline with stock sysroot | 33 / one PID 1 marker | 65 / explicit no init/rootfs / no marker |
| Same-input relink with reviewed native runtime | 33 / one PID 1 marker | 65 / explicit no init/rootfs / no marker |

Both positive serial transcripts were byte-identical. The two negative
transcripts differ because the relink changes symbol addresses.

| Artifact | SHA-256 |
| --- | --- |
| Raw candidate ELF | `3730d6d9ae9bf39f486192d93fe8a52d3a82dc4cb94979ec5b3708df4b033a2b` |
| OSDK candidate ELF | `6b08c6859d7d092f3e91431ef77cd94864c670163468c5ca23a495a7dec8ce90` |
| Link map | `71445eb486a06fd5723ddf066562b55533956274196528e18d0b26841c6bc677` |
| Reviewed Forge memory object | `bf212bfe71fad9ad299b16be567bba00a094d984b22fd01404af2bcb0ec48404` |
| Reviewed Forge integer-division object | `a7f0f1022db13e309d8d6269bb061f2d2ff12d258fcab971bc58ea28d3974c91` |
| Both positive serial logs | `ac3a71e45d3f661ed973f4cc7f188114bcbebca0379dacc2c72693a71e1d9f16` |
| Baseline missing-init serial log | `052d952b53d122db0c69c445a2d028413a32adf8a7a1e96e72b26fdaa08d4054` |
| Candidate missing-init serial log | `ec3b230ffc98d853631ec6fc87bc65969b320207898a2095d08a3bc9e6acea56` |
| Four-case exit TSV | `e1587075e1249395021ebe66628cd75e5e51e449947ccdf45c493be9746abf7b` |

This proves the exact relinked guest booted to PID 1; it does not certify
that each individual helper executed during that boot. No full Forge
sysroot, default change, KVM, or Firecracker validation.

See the [exact linker replay](forge-pvh-runtime-replay.md) to regenerate the provider evidence.
