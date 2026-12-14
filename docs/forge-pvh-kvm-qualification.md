# Forge PVH qualification under KVM

This receipt reruns the opt-in Forge PVH gates on real KVM. Earlier
receipts used TCG or a Cloud executor: [PVH qualification](forge-pvh-qualification.md),
[XSH consumer](forge-pvh-xsh-consumer.md), [Step 4](forge-pvh-xsh-step4.md)
and [ext2 restart](forge-pvh-xsh-ext2.md). None of the historical kernel ELFs
were recovered, so every kernel below is a fresh build with its own digest.
No default, release, merge or host configuration changed.

On 2026-12-13 the new Forge PR #8 head and LLVM passed the paired PVH,
XSH and Firecracker gates on threadripper.
Both still fail ext2 unmount after an exact read on a read-only device.
The native core/alloc build stopped at its missing source pin.

## Fresh KVM matrix

| Gate | LLVM | Forge PR #8 | Native core/alloc |
|---|---|---|---|
| Cold kernel build and backend audit | PASS | PASS | NOT RUN |
| QEMU PVH init and missing init | PASS | PASS | NOT RUN |
| XSH startup | PASS | PASS | NOT RUN |
| XSH SQLite | PASS | PASS | NOT RUN |
| XSH missing init | PASS | PASS | NOT RUN |
| Step 4 okay | PASS | PASS | NOT RUN |
| Step 4 deliberate mismatch | PASS | PASS | NOT RUN |
| Firecracker init and missing init | PASS | PASS | NOT RUN |
| ext2 writer and e2fsck -fn | PASS | PASS | NOT RUN |
| ext2 fresh reader on RO device | **FAIL** | **FAIL** | NOT RUN |
| ext2 RO mount on writable clone, atime discriminator | PASS | PASS | NOT RUN |
| ext2 no-read control and blank negative | PASS | PASS | NOT RUN |

Crabc and musl agree in every XSH and ext2 cell.
The clone passes as a discriminator because it exposes the unwanted write.
All 44 QEMU processes reported KVM present and enabled before execution.
None timed out. All four Firecracker processes showed VM and vCPU descriptors.

- QEMU PVH printed `ASTERINAS_PVH_INIT_PID1_OK` once and exited 33.
  Missing init exited 65 with
  `neither an initramfs init nor a usable root filesystem was available`
  and no PID 1 marker. Firecracker showed the same serial outcomes,
  both with `exit_code=0`. It logged unmapped writes at 0xf4 and 0x604 before shutdown.
- All XSH QEMU exits were 0. Startup printed `ready`.
  SQLite printed consecutive `1 rows updated` and `feature = enabled`.
  Both had init code 0. The negative emitted the missing-init diagnostic without success markers.
- Step 4 printed `ASTER_STEP4_SPAWN_REAP_7_0_EOF_OK` and
  `ASTER_STEP4_CREATE_READ_RENAME_UNLINK_OK`, init code 0.
  With `--expected 8`, it printed
  `assertion failed: status.exited_with(expected): evaluated to false`,
  init code 768 and no `ASTER_STEP4_` marker.

## Host and KVM proof

| Item | Value |
|---|---|
| Host | `threadripper`, Alpine 3.25.0_alpha20260805, Linux 7.2.9-2-stable |
| CPU | AMD Ryzen 9 9950X, 32 threads, `kvm_amd` nested=1 |
| `/dev/kvm` | `crw-rw-rw- root:kvm 10,232` |
| Raw ioctl probe | `kvm-probe.py`: API 12, KVM_CREATE_VM and KVM_CREATE_VCPU, guest `mov al,0x42; out 0x10,al; hlt` gave KVM_EXIT_IO then KVM_EXIT_HLT at RIP 0x1005, on the host and inside the container |
| QEMU | Alpine `qemu-system-x86_64` 11.0.5-r0 `14c01e9bd3cb1e3d6266712906b3fc1ad943716b14cbc697fe4e426c59388e68`; `bios-256k.bin` `ae6f6aa9…`, `pvh.bin` `918ff03a…` |
| Firecracker | v1.18.0 `b33f46cd6d88834cf6a4f8d184f08f219809c636236bffd286d233a60602a2ba`, existing private Buildlib install (Buildlib `c7f060e8352fee25a262134ee8f0d3d50e29f7b9`); a fresh `setup-firecracker.sh` run produced the same bytes |
| Container | ctrs, `alpine:3.24.2@sha256:d56c381f961d307a21b3ca004cf1e3910f106644aefb1f43e654c8a56c4fd395` plus QEMU, GCC 15.2.0-r5, binutils 2.45.1-r1, e2fsprogs 1.47.4-r0, python3 3.14.11-r0; `e2fsprogs-extra=1.47.4-r0` layer for `debugfs` |

Every QEMU run uses exactly one explicit `-accel kvm` and starts paused (`-S`).
`qmp-run.py` continues only after QMP `query-kvm` returns
`{"enabled": true, "present": true}`. It records the serial console, QEMU
stderr, QMP events and the QEMU exit separately. No run used TCG. Firecracker
evidence includes `anon_inode:kvm-vm` and `anon_inode:kvm-vcpu:0` sampled from
`/proc/PID/fd` while the VM ran.

Host changes made before this session and recorded here: `rustc-dev` and
`x86_64-unknown-none` were added to the user rustup toolchain
`nightly-2026-11-09-x86_64-unknown-linux-musl`, and `nightly-2026-11-13`
was auto-installed. This session made no host changes. No system packages,
sudo, host disks or real block devices were used.

## Kernels and inputs

Historical ELFs not recovered: LLVM control `3bf4b7d9a333e0b8…`, mixed Forge
control `34e18c3d7cfb741b…`, native core/alloc candidate `33ea85a42856e90b…`
and `6b08c6859d7d092f…`. Searches covered every ELF under the home
directory, ctrs images, Forge and Asterinas release assets and
`~/.local/share`. No native-pair capsule exists, so the link replay is
impossible, and the native core/alloc gates were not run.

The rerun used the committed launcher and the earlier controls used its predecessor.
Both built kernels from Asterinas
`68256e43c16f22501070c792c631006a8df5047f` (`origin/crabc/step2-new-pair`,
tree `474c52993d833296d8f53381109da21514f7a692`). That revision carries the
PVH-note retention, the prebuilt-sysroot launcher and the i8042 poweroff that
Firecracker needs. Each build used the same OSDK argv:
`cargo osdk build --boot-method vmm-direct --features pvh_boot`.
Build pins:

- toolchain `nightly-2026-11-09-x86_64-unknown-linux-musl`: cargo
  `581047db…`, rustc `5fcbc97a…`, `librustc_driver` `6bde5fe3…`
- prebuilt Nov 9 `x86_64-unknown-none` sysroot; the wrapper drops
  `-Zbuild-std`
- fresh `cargo-osdk` `58b8a92b…` (osdk `Cargo.lock` `64b27fc0…`)
- `linux_vdso` `8af571775a3d3a1df3e84fc9709b9d6b160c771a`
- `--network none`
- Forge builds set `FORGE_EXPERIMENTAL_X86_NONE=1` and
  `FORGE_NO_LLVM_FALLBACK=1`

The build audits all 129 guest Cargo fingerprints. Each Forge unit must name
the exact plugin, and no LLVM unit may name a backend. Every ELF has entry
`0x8001248` and Xen PVH note `0x08001238`.

| Fresh rerun | ELF SHA-256 |
|---|---|
| LLVM | `0b817cb1697c4035bd54c8b37e04245a20a1333bb93ccc757ea4d63a33ebf482` |
| Forge PR #8, plugin A below | `0c57f041688e919b1f024d156a5ec6cf451e5e0fe793560d838041a1e8162377` |

The committed `build-kernel.sh` at `adbb1c1abca8b984e122e4451a5ed5e7f77a8264`
(SHA-256 `d18e0905beebd3f4a65824990ee21b350513c9ffbc0cf2dc3390dcfc095bdea5`)
completed both builds. The LLVM input manifests matched exactly.
Byte comparison with the earlier `0616fb9a` control **FAIL**.
Section hashes differ for `.text`, `.rodata`, `.data`, `.debug_info`,
`.debug_str` and `.debug_line`. The first differing rodata contains
the per-run Cargo registry path and a different ordering of source names.
This does not isolate the script change.
Compare old and new launchers with identical in-container build paths
before attributing the 2,980 changed text bytes to the refactor.

## Uncached Forge builds

[PR #8](https://github.com/laputa-systems/forge/pull/8) remains open at
`debee9a01e6e2f101b07ab2766b60c4a7eb4c0f9`.
The cherry-pick of `be0fe2bc0c1ecd2589563326bbbde750eb69b36f`
has the same stable patch ID `cba784548491fe304d45fc86cbcedc9684dabf86`.
All four CPUID tests passed, including the new raw-register and hosted-mask comparison.

```sh
export RUSTUP_TOOLCHAIN=nightly-2026-11-09-x86_64-unknown-linux-musl
export RUSTFLAGS="-C target-feature=-crt-static"
export CARGO_BUILD_RUSTC_WRAPPER= RUSTC_WRAPPER=
cargo test --locked -p rustc_codegen_forge --target-dir "$T/pr8-test" --lib x86_cpuid_gate_tests
cargo build --release --locked -p rustc_codegen_forge --target-dir "$T/pr8-a"
cargo build --release --locked -p rustc_codegen_forge --target-dir "$T/pr8-b"
a=$T/pr8-a/release/librustc_codegen_forge.so
b=$T/pr8-b/release/librustc_codegen_forge.so
sha256sum "$a" "$b"
readelf -SW -n -x .rustc "$a" "$b"
cmp -l "$a" "$b"
```

The two fresh targets built concurrently from one checkout.
Whole-file reproducibility **FAIL**. Only 36 bytes differ.

| Build | Plugin SHA-256 | GNU build ID |
|---|---|---|
| A, used for the guest | `49726868809ee95ed5c9c79dd7800e7270dd9564a5f90063554faa2dbb7a3e95` | `280a574b86a9d46400dca96f1f6fd8f024a8a8f0` |
| B | `682a85e5a353a7fae71985263630b1e18378bdc9ba1585c3efbebce3cdbe882c` | `350299aefbd17eecbcaa1612e1ebb32136a21837` |

The only differences are the 20-byte `.note.gnu.build-id` payload
and 16 bytes at offset 0x28 in `.rustc`.
Both `.text` sections hash to `f9ced6b2b45d0adb6a366ff502526c4c7fc34327939d6efad39b82448cff7764`.
The first differing dependency metadata includes the absolute
`serde_core` and `serde` OUT_DIR paths to byte-identical generated `private.rs` files.
A two-crate control without Forge reproduced this path dependence.
Compile an rlib containing `include!(concat!(env!("OUT_DIR"), "/private.rs"));`
with identical `pub fn value() -> u32 { 42 }` files in two output directories.
Link each into a child dylib calling `dep::value()` with
`-Zembed-metadata=no -Ctarget-feature=-crt-static`.
The child `.rustc` differs when OUT_DIR follows the target and matches
when both use the same include path, even with separate output paths.
This supports a rustc metadata explanation. No Forge defect was demonstrated.
For byte comparison, rerun with each fresh target mounted at the same absolute path.

## Native core/alloc input failure

The fresh alternate to `33ea85a4` stopped at source verification.
At `250b2cae43977836faf2e4cf83702f22e74787ca` and its runner parent
`f4fa43da459f4c2cb4d7fbbff5cf786edbb049b7`,
`test/qualification/forge-pvh-native-pair.sh` requires a clean
`/work/asterinas` at `0fb0860c0af7433a74af51f55e46dd0c69907b49`.
The source bootstrap at `238ae82beb8edca4a51998e1892aa83ecbd8cf6a`
identifies tree `790f2b1808d6ac8ae0535ff86cf3252ad40702dc`.

```sh
guest=0fb0860c0af7433a74af51f55e46dd0c69907b49
tree=790f2b1808d6ac8ae0535ff86cf3252ad40702dc
git cat-file -t "$guest"
git log --all --reflog --format='%H %T' | grep "$tree"
gh api "repos/laputa-systems/asterinas/git/commits/$guest"
gh api "repos/laputa-systems/asterinas/git/trees/$tree"
```

Both configured remotes returned `upload-pack: not our ref`.
No local ref or reflog matched the tree.
GitHub returned HTTP 404 for both objects and served the review commit
`250b2cae4` through the same API.
The available `68256e43c` tree differs.
The offline `forge-pvh-native-pair-opt0-replay.sh` also needs the missing
`link-capsule`. No native guest, provider closure or boot result follows
from the stock-sysroot builds.

Restore the guest commit and verify its tree before cold capture.
Use the opt0 backend from Forge `d3fd647fd51661a3f245e423609a811590400751`
and the memory fixture from `d888ee5ed131e041a6b7cbc0a0d1ab443f412bbf`.
The original `503049cc277576726d9b4ebb0515bae705af8dde` triad lacks
`__umodti3`. The opt0 runner requires the reviewed quartet from
`f01665126781d0a36dd8ac7bc6adf66273e55b06`.
Run `forge-pvh-native-pair-audit.py` on the real link before booting.

## Previous controls before the cherry-pick

The following plugin labels apply only to the earlier run at Forge
`6eeee651c9bc07a5f6f43fedf25f902ce30fefda` and its diagnostic patch.

| Label | ELF SHA-256 | Backend |
|---|---|---|
| LLVM fresh | `0616fb9ab797c8da25a5a4eab70563dbf80129e5dc7e708ba6ba359af7da5a2e` | rustc LLVM |
| Forge PR #8 fresh | `037f3d92b1ad50d64fa287bbcc27c213e949aba19cf6869cb981466b303a6ebb` | plugin A `d873de23ca2a393d5586090d378e6da558ee123b68d688e6014628b69a7c4043` |
| Forge PR #8 fresh, plugin B | `2e2466834e9670c6f4120a88c52d4f144641e3311f4c60671cf0cb4c274d3fcf` | plugin B `1f1fefcc42ccc3287a69f436f9c7a1efdf6af1b0cb76ab0b3da3143dbd8bdd1a` |
| Diagnostic: PR #8 + `be0fe2bc` | `5b4d4939d145c8277912c795cf06256a46019925920218a657ebd6bf985b36ed` | `55e78112ae130f05f550582599a39b4daaa3a0d9889e30af744375d7e6c03292` (patch `babe6b73…`) |

The diagnostic kernel used a local patch and stock core/alloc.
Plugins were built with the owner command:
`RUSTUP_TOOLCHAIN=nightly-2026-11-09-x86_64-unknown-linux-musl RUSTFLAGS="-C target-feature=-crt-static" cargo build --release --locked -p rustc_codegen_forge --target-dir FRESH`.

The earlier plugins differed. Plugin A used the default `kache`
wrapper. Its `.text` (`1be583d8…`) equals that of the owner's
`698cc1e056ece5a17504c124a66ffac5b3143dc1d0644fc586ba21ff53fbc851`, but the
whole file differs; that match may reflect `kache` reuse. Plugin B set
`CARGO_BUILD_RUSTC_WRAPPER=`, and its `.text` (`ec113538…`) differs. Kernels
from A and B fail identically.

## Shared guest inputs

Guest inputs match the earlier receipts except where noted.

- Crabc XSH `cea5da89749987c2ed474c3a68b283f3cea1de559698af9a42ba5ac3754fc0d7`
  and musl XSH `7a0777644116bf6748d4756f4b7f54c7f06eda91999d36bc3f130c5427d402e6`.
- XSH archives: startup `9f09eb48…`/`44797025…`, SQLite
  `a8c11952…`/`2c5ec196…`, Step 4 `c1649368…`/`9c7bb90f…`, negative
  `fca45c36…` (Crabc/musl).
- PVH `init.cpio.gz` `461de04a…` and `no-init.cpio.gz` `2e78a4d3…`. Only
  `debian:bookworm-slim` (binutils 2.40-2, Python 3.11.2) reproduces them.
  Alpine binutils 2.45.1 links a different ELF, and Python 3.13 or later
  writes gzip OS byte 255.
- ext2 blank seed `179e506b…`.
- The fresh `disk-helper` is `9a91cff3…`, not the receipt's `c626c8c4…`.
  The ext2 initramfs therefore differs: Crabc `10a61971…` and musl
  `a58c2aa3…`. The no-read variants, `1f25e08f…` and `5d1c1c52…`, replace
  `persist.xsh` with `persist-noread.xsh`.

Every archive and blank image was packed twice with identical bytes.

## Earlier matrix at 6eeee651

PASS requires every runner assertion: pins checked before and after each
run, QEMU or Firecracker exit, unique serial markers and absent markers. A
zero exit alone never counts. Where a gate runs both XSH runtimes, Crabc
and musl give identical results.

| Gate | LLVM fresh | Forge PR #8 fresh | PR #8 + `be0fe2bc` (diagnostic) |
|---|---|---|---|
| QEMU PVH pair: `/init` exit 33, `ASTERINAS_PVH_INIT_PID1_OK`; missing init exit 65 with diagnostic | PASS | FAIL | PASS |
| XSH startup | PASS | FAIL | PASS |
| XSH SQLite | PASS | FAIL | PASS |
| XSH missing init | PASS | FAIL | PASS |
| Step 4 okay: both `ASTER_STEP4_` markers, init code 0 | PASS | FAIL | PASS |
| Step 4 deliberate mismatch: `--expected 8` assertion text, init code 768, no `ASTER_STEP4_` | PASS | FAIL | PASS |
| Firecracker PVH pair: PID 1 marker, `exit_code=0`; missing init rejected | PASS | FAIL | PASS |
| ext2 writer, then `e2fsck -fn` | PASS | FAIL (no boot) | PASS |
| ext2 fresh-VM reader, read-only device | FAIL: exact data, then unmount EIO | NOT RUN (no boot) | FAIL: same |
| ext2 blank-disk negative | PASS | NOT RUN (no boot) | PASS |
| Native core/alloc candidate `33ea85a4` | NOT RUN: ELF not recovered | | |

At `6eeee651` the serial log was empty. QMP reports
`SHUTDOWN {"guest": true, "reason": "guest-reset"}` 0.2 to 0.3 s after
`cont` under `-no-reboot`, and QEMU exits 0. Firecracker creates the VM and
vCPU, then logs `Unexpected exit reason on vcpu run: Shutdown` and exits with
`exit_code=1`. On AMD SVM, KVM resets the VMCB at the triple fault, so a
paused HMP capture showed only reset-vector state. The diagnostic kernel
differs only by `be0fe2bc`, so that commit is sufficient for boot.

## Fresh ext2 discriminator

All images are 16 MiB synthetic copies in scratch, bind-mounted at `/mnt`.
QEMU traced `virtio_blk_handle_read`, `virtio_blk_handle_write`,
`virtio_blk_req_complete` and `blk_co_pwritev`. Requests are paired with
their completions by request pointer. QEMU 11.0.5 has no FLUSH or GET_ID
event, so the remaining requests are classed OTHER.

| Phase (four runs: two kernels × two runtimes, identical) | Guest | Block trace |
|---|---|---|
| Writer: writable device, RW mount | exact write and readback, clean unmount, poweroff, `e2fsck -fn` clean | 12 WRITE, 5 OTHER |
| Reader: read-only device, RO mount, read record | exact `ASTER_XSH_DISK_FRESH_BOOT_READ_OK`, then unmount EIO; init code 768 and kernel `Uncaught panic: The init process terminates with code 768` | 1 WRITE (sector 32, 8 sectors), completion status 1; image unchanged |
| No-read: read-only device, RO mount, no read | clean unmount and poweroff | 0 WRITE |
| Blank: read-only fresh seed | NotFound rejection, clean unmount, poweroff | 0 WRITE |
| Clone reader: writable device, RO mount, read record | exact data, clean unmount, poweroff | the same 1 WRITE succeeds |

`cmp` of the clone against the written image shows one changed byte at
offset 17800. `debugfs imap` places inode 12 (`/xsh-clean-reboot.bin`) at
block 4, offset 0x580, with 128-byte inodes. The changed byte is therefore
`i_atime` low byte. The four one-based `cmp -l` positions were all 17801. The only
failed request in any run is that WRITE. The read-only refusal is atime
writeback from a read-only mount, not a FLUSH. This repeats the LLVM TCG
discriminator on KVM for both kernels and both runtimes. A clean unmount
followed by a fresh VM says nothing about crash durability.

All 20 disk VMs exited 0. All four `ext2-matrix.sh` invocations exited 1
with `FAIL reader panic=no`. The reader printed `unmount ext2: I/O error`.
The writer, blank and no-read controls printed `ASTER_XSH_DISK_WRITE_CLOSED_OK`,
`ASTER_XSH_DISK_BLANK_READ_REJECTED` and `ASTER_XSH_DISK_NOREAD_OK` respectively,
followed by `ASTER_XSH_EXT2_UNMOUNT_OK` and `ASTER_XSH_EXT2_POWER_OFF_REQUEST`.
The smallest fix to test separately is to prevent read-only atime writeback
while preserving writable errors. Require clean unmount and zero writes on both RO mounts.

| Kernel and runtime | Written image SHA-256 | atime byte, octal |
|---|---|---|
| forge-pr8-crabc | `b03cb569ba234775da52ab2ec48f10db09a5febac5f747b937cc76b4d5dd949f` | 362 to 365 |
| forge-pr8-musl | `e41e3c35b20b423399f7e395bdf53c3e4b4c523bc1fcab7bb609fc58dc0eeeef` | 365 to 367 |
| llvm-repeat-crabc | `7b49ff02707c7b83a17434a62f85d4ed08e925113c74a0859408775acda826a7` | 353 to 356 |
| llvm-repeat-musl | `b49b2d3f074165092e8cd16641b25f5c19552428a790e1ee2f0e7acc43c8b543` | 357 to 362 |

## Crabc XSH after the N3 scope cuts

On 2026-12-14 the gates were rerun with a Crabc-linked XSH built by crabc
`257a4bba9` (after the N3 scope cuts), replacing the `cea5da89` XSH. The
new XSH is `df64629c5d27674bc5c7b9659fa57e28e9d65c6c9c6cfc4f87101e2943be50fc`
(32,169,200 bytes; its `libc.a` is `dce05c231bb9ae5961af6e09ced5f60b9a040d4ba5e4e7be96e5aca3757599fc`).
The musl control stays `7a077764…` with its existing archives. Kernels are the
two from the fresh rerun above: LLVM
`0b817cb1697c4035bd54c8b37e04245a20a1333bb93ccc757ea4d63a33ebf482` and Forge PR #8
`0c57f041688e919b1f024d156a5ec6cf451e5e0fe793560d838041a1e8162377`.

Archives were packed with the tools named under Reproduce, each twice with
identical bytes. The same tools first reproduced every `cea5da89` archive
digest above. Only `/init` differs.

| Archive | SHA-256 |
|---|---|
| `crabc-startup.1.cpio` | `6b88ef53d4f462e63828a6873265e3bd8145d51171fe8311b4e0922d51f20b60` |
| `crabc-sqlite.1.cpio` | `60d25495834fb882b5a96432750aabf1cf9cf411318ddf47a002a1d0f16334ad` |
| `crabc-step4.1.cpio` | `920f37c7c57b2aa9287d163b183d05aa8d08528f1c1490d3de136b6b8bead42c` |
| `crabc-negative.1.cpio` | `fca45c36c7b788497c27b802987c5373919622b40efe83225cd7c2406b5fb27c` (no `/init`, so unchanged) |
| `crabc-ext2.1.cpio` | `22c67ff5bd0a59be998da2eff3af7fa2351a97f0600459f8da700465bb08d245` |
| `crabc-ext2-noread.1.cpio` | `887075eec8d763819b61636d18bc9a929a1a15dd0ab2d8705736e915fd9c358f` |

The ext2 archives reuse the `disk-helper` `9a91cff3…`. All 40 QEMU processes
(20 XSH, 20 disk) reported KVM present and enabled before execution, exited 0 and
did not time out. No run used TCG. The runs happened under host load average 48,
so each took 1.4 to 3.7 s instead of the 0.3 to 0.6 s of the `cea5da89` runs;
the musl control slowed the same way.

| Case (both kernels, Crabc `df64629c` and musl control) | Result | Serial markers |
|---|---|---|
| XSH startup | PASS | one `ready`, init code 0 |
| XSH SQLite | PASS | consecutive `1 rows updated`, `feature = enabled`, init code 0 |
| XSH missing init | PASS | missing init/rootfs diagnostic; no `running /init`, `ready` or SQLite lines |
| Step 4 okay | PASS | `ASTER_STEP4_SPAWN_REAP_7_0_EOF_OK` and `ASTER_STEP4_CREATE_READ_RENAME_UNLINK_OK`, init code 0 |
| Step 4 mismatch (`--expected 8`) | PASS | `assertion failed: status.exited_with(expected): evaluated to false`, init code 768, no `ASTER_STEP4_` |
| ext2 writer, then `e2fsck -fn` | PASS | `ASTER_XSH_DISK_WRITE_CLOSED_OK`, `ASTER_XSH_EXT2_UNMOUNT_OK`, `ASTER_XSH_EXT2_POWER_OFF_REQUEST`; 12 WRITE, 5 OTHER; e2fsck clean |
| ext2 RO reader | **FAIL** | `ASTER_XSH_DISK_FRESH_BOOT_READ_OK`, then `unmount ext2: I/O error`, init code 768; 1 failed WRITE (sector 32, 8 sectors); QMP `BLOCK_IO_ERROR`; image unchanged |
| ext2 writable-clone discriminator | PASS | exact data, clean unmount, power off; the same 1 WRITE succeeds |
| ext2 no-read | PASS | `ASTER_XSH_DISK_NOREAD_OK`, clean unmount, 0 WRITE |
| ext2 blank negative | PASS | `ASTER_XSH_DISK_BLANK_READ_REJECTED`, clean unmount, 0 WRITE |

Hypervisor exits: every QEMU process exited 0, and QMP reported
`SHUTDOWN` with `guest-reset` (22) or `guest-shutdown` (18), both
guest-initiated under `-no-reboot`. Nothing ended by the harness timeout.
The reader's only extra event is the `BLOCK_IO_ERROR` for the rejected write.
All four `ext2-matrix.sh` invocations exited 1 with `FAIL reader panic=no`,
as at `cea5da89`. The failure is kept visible and was not changed.

The clone differs from the written image by one `i_atime` low byte of inode 12
(offset 17801 one-based) in each run; the Forge musl clone also carries into
byte 17802 because the low byte wrapped. Written images:

| Kernel and runtime | Written image SHA-256 |
|---|---|
| llvm-repeat Crabc `df64629c` | `b1e9204b4b605046ebe6f9c60e6bd9086241a772b242cda37d1fdffec5c1bf84` |
| llvm-repeat musl | `109767cc3a50efb5fa1c58c5e437c0b27f376a922358104ce4d46739174355a4` |
| forge-pr8 Crabc `df64629c` | `fd54d6d332a03e907d6cd162bb0a14963ad6a4479f2414598c039d68ccd908f6` |
| forge-pr8 musl | `d57855efbff24ca72fc9502a303da1e08aee62f47a33391590883258291291fe` |

Each image embeds the wall-clock atime, so these digests differ per run.
Compared with `cea5da89`, every outcome, marker and block trace is unchanged.

## XSH guest workload

On 2026-12-14 a bounded XSH workload ran as PID 1 on both kernels with both
pinned XSH binaries. It is step 4 of the joint XSH and Asterinas guest
qualification. The XSH source is
`5cfbcda1b38030662a7b9135a9b4e225c169f90a`; the binaries are Crabc
`df64629c5d27674bc5c7b9659fa57e28e9d65c6c9c6cfc4f87101e2943be50fc` and the
musl control `7a0777644116bf6748d4756f4b7f54c7f06eda91999d36bc3f130c5427d402e6`.
No kernel or XSH was rebuilt. The kernels are LLVM `0b817cb1…` and Forge PR #8
`0c57f041…` from the fresh rerun above.

The pinned binaries have no native-test support, so
`test/qualification/forge-pvh-xsh-workload/pack.py` ports XSH's own stdlib
test files mechanically onto the `qt` module. The port only renames the
`xsht` test calls; no test body changes. The archive
holds the binary at `/init`, the XSH core tools in `/bin` and no POSIX
shell. The driver mounts `/proc`, because Asterinas does not mount it for
init. It then runs each case in a child `xsh` and prints one marker per
case: `ASTER_XSH_WL_PASS ID`, `ASTER_XSH_WL_FAIL ID` or
`ASTER_XSH_WL_SKIP ID`, then `ASTER_XSH_WL_SUMMARY`.
`test/qualification/forge-pvh-kvm/xsh-workload.sh` needs exactly one PASS
marker for every id in `cases.txt`. It also requires a zero-failure summary,
init code 0 and no `FAIL`, `SKIP` or assertion text. The PID 1 orphan
case boots separately, with a 120 s limit, so that a hang there cannot hide
the other results. In `mismatch` mode the driver corrupts the expected
output of `exact::startup`. The runner then requires that case to fail,
110 others to pass and init to exit with code 256.

Fresh archives, each packed twice with identical bytes:

| Archive | SHA-256 |
|---|---|
| musl `7a077764…` | `d17a0525cc35de635275aeaa3742b85f1827fe5fae4c0393d0e2804507a9d4b7` |
| Crabc `df64629c…` | `c3081da4d1910b71f6a7e272ddee3ab229d293fbd8b5ad150b0f8bf07b7ac219` |

| Selected cases (112) | Count | LLVM musl | LLVM Crabc | Forge musl | Forge Crabc |
|---|---|---|---|---|---|
| `exact::startup`, `exact::sqlite-settings` | 2 | PASS | PASS | PASS | PASS |
| `core::core-{wc,sort,awk,traversal,json}-small` | 5 | PASS | PASS | PASS | PASS |
| `consolidation::{spawn,pipeline}` | 2 | PASS | PASS | PASS | PASS |
| `par-map-work-list` | 15 | PASS | PASS | PASS | PASS |
| `stdlib/sqlite` | 19 | PASS | PASS | PASS | PASS |
| `stdlib/numeric` | 5 | PASS | PASS | PASS | PASS |
| `stdlib/regex` | 6 | PASS | PASS | PASS | PASS |
| `stdlib/fs` | 19 | PASS | PASS | PASS | PASS |
| `stdlib/process` | 15 | PASS | PASS | PASS | PASS |
| `stdlib/unix_process` | 13 | PASS | PASS | PASS | PASS |
| `stdlib/unix_poll` | 6 | PASS | PASS | PASS | PASS |
| `guest/lifecycle`: exit statuses, TERM/INT/KILL, pipeline through EOF, files | 4 | PASS | PASS | PASS | PASS |
| `pid1::orphan` | 1 | **FAIL** (hang) | **FAIL** (hang) | **FAIL** (hang) | **FAIL** (hang) |
| `mismatch` negative | — | PASS | PASS | PASS | PASS |

Every one of the 12 QEMU processes reported KVM present and enabled before
execution. The eight case and negative boots exited 0 through a guest
`SHUTDOWN` (`guest-reset`). The four orphan boots hit the 120 s limit and
were killed (`timed_out: true`). Each `okay` runner exited 1 with
`missing PASS pid1::orphan` after the summary
`ASTER_XSH_WL_SUMMARY passed=111 failed=0 skipped=0 total=111` and init
code 0. Each `mismatch` runner exited 0 with `PASS mismatch 112 cases`.
Timings are waived; the host load average was 28 to 48.

The following 61 cases were not run. `not-run.tsv` lists each id with its
reason, and `pack.py` rejects any case that is neither selected nor listed.

| Reason | Count |
|---|---|
| Needs an `xsht` facility the plain runner lacks: trace, mocks, fakes, `run_xsh` options, child environment overlays or in-process error kinds | 27 |
| Runs `sh`; the guest has no POSIX shell | 24 |
| The guest runs as root, so the test skips itself | 4 |
| Needs `unshare` | 1 |
| `stdlib/net_redirects`: needs Perl and guest networking, and the guest has no network device | 5 |

### PID 1 orphan reaping hangs: Asterinas kernel

The orphan case fails on both kernels with both binaries, so it is not a
Crabc or Forge failure. It hangs the guest whenever a process exits while it
still has a child. The child is never moved to init, and PID 1 can no longer
reap the exited parent. This reproducer run as `/init`'s script
(`9486d2a12a15447b43461c2817d5653ce3c7a8bc578edea5cc5dfcdc441939e2`) shows it:

```xsh
if !p"/proc/self".exists()? {
  linux.mount(b"proc", p"/proc", fstype: "proc")?
}
p"/tmp/r".mkdir(parents: true)?
p"/tmp/r/child.xsh".write("time.sleep(1s)\nexit 5\n")?
p"/tmp/r/parent.xsh".write("let c = spawn process.command_argv(p\"/init\", [\"/init\", \"/tmp/r/child.xsh\"], detach: true)?\nprint f\"{c.pid}\"\ntime.sleep(2s)\n")?
let parent = spawn process.command_argv(p"/init", ["/init", "/tmp/r/parent.xsh"], stdout: p"/tmp/r/out")?
time.sleep(4s)
let rows = process.list()? |> where .pid >= parent.pid
let table = [f"{r.pid}:{r.parent_pid}:{r.status}" for r in rows].join(" ")
print f"REPRO {table}"
let status = wait parent?
print f"REPRO parent reaped ok={status.ok}"
```

On the Linux host the same musl XSH prints `REPRO 21372:21359:Z`, then
`REPRO parent reaped ok=true`: the orphan was reparented and reaped. In the
guest, all four kernel and binary pairs print `REPRO 3:1:Z 5:3:Z`, and the
`wait` never returns. Child 5 still names its exited parent 3, and each VM
ran until its 30 s limit with KVM enabled. If the child is still running when its parent exits
(a detached or new-session child), it shows state `D` and never finishes.
If XSH cancels and reaps its children before exiting, nothing goes wrong,
which is why the lifecycle cases pass. In the workload's orphan boot the
guest prints `ASTER_XSH_WL_INIT mounted /proc` and nothing more. QMP
`info registers` sampling of two hung runs put RIP in
`ostd::arch::irq::ops::enable_local_and_halt` in 75 of 80 samples. The vCPU
is idle, so the tasks are blocked rather than spinning.

Smallest next action (Asterinas): run the reproducer against
`move_children_to_reaper_process` and the PID 1 wait path in
`kernel/core/src/process/exit.rs` at `68256e43c`, where the PID namespace
integration moves children to the reaper. Then rerun `xsh-workload.sh okay`
on both kernels. No Crabc-only or Forge-only failure was found.

## PID 1 orphan reaping fix

On 2026-12-14 branch `fix/orphan-reparent` removed the orphan hang. It
cherry-picks the PVH note (`d46f828004`, from `ba75324a78`) and the
read-only ext2 fix (`b68130519d`, from `a0dedcc658`), so the kernel source
is the ext2 fix lane's source plus `e5b89a99a2`.

The hang was a self-deadlock, not a reparenting rule. `exit_internal` takes
`pid_ns_graph_lock` when the exiting thread is not the main thread, so that it
can remove that thread's IDs. It held the guard until the function returned,
including across `exit_process`. When the process still had a child,
`move_children_to_reaper_process` locked the same non-reentrant mutex and the
task slept forever. Every later wait, clone and reap then blocked on that
lock, which is why the vCPU idled. XSH calls `exit_group` from its main
thread while worker threads run, so a worker thread is usually the last one
to exit. Processes without children return before taking the lock, which is
why the lifecycle cases passed. `e5b89a99a2` holds the guard only while the
thread's IDs are removed and the task set is updated. `origin/main` has the
same code.

The regression test `test/initramfs/src/regression/process/exit/exit_reparent.c`
is listed in `process/run_test.sh`. A subreaper forks a child. The child
forks a grandchild that exits at once, waits for it with `WNOWAIT`, starts a
thread and exits its main thread. The thread then calls `exit_group(7)`. The
subreaper must reap the child with status 7 and the grandchild with status 5.
The binary was built with the host Alpine GCC 15.2.0 (`gcc -static -Wall
-Werror -D__asterinas__ ... -lpthread`,
`e165cd4e9ce3a114f7e5e6bba628fd7eee47883e508f2ce332054c7d7a0f5e06`) and
booted as `/init` from a one-file archive
(`b10fd5c4417541e69cd961586a76a1b5b5d568a8c09ae7bfd40314cc0a0c2748`). A scratch
driver called `kvm_vm` from `common.sh` with a 60 s limit. The Nix
regression suite was not run.

| Kernel | Result |
|---|---|
| Linux host (native) | PASS: `2 tests passed, 0 tests failed` |
| Base: the ext2 lane's fresh LLVM `bd65e088…` (same kernel source as `b68130519d`) | **FAIL**: no output after `running /init`; killed at 60 s (`timed_out: true`) |
| Fresh LLVM from `e5b89a99a2` | PASS: `2 tests passed, 0 tests failed`, init code 0 |
| Fresh Forge PR #8 from `e5b89a99a2` | PASS: `2 tests passed, 0 tests failed`, init code 0 |
| Fresh LLVM from `fix/orphan-reparent-main` plus the PVH note (detached, not pushed) | PASS: `2 tests passed, 0 tests failed`, init code 0 |

The committed `build-kernel.sh` (`d18e0905…`) built the kernels, 129 guest
units each. They used a fresh `cargo-osdk`
`b58321821060a87b64b22b3c3db0b3ed7e1fecda69be356f02e0f6928b08ab60`, built from
`e5b89a99a2` with `OSDK_LOCAL_DEV=1`.

| Fresh kernel from `e5b89a99a2` | ELF SHA-256 |
|---|---|
| LLVM | `94a8f5a37e2b4f8b1f2dbb52466cfb818de2f382a0fd547f1c690aead882c663` |
| Forge PR #8, plugin A `49726868…` | `dd61043ca959c4fa64f6ff3b04bcd3168de56e66541d478b738519e97e003a5d` |
| LLVM, `fix/orphan-reparent-main` plus PVH note `e55a3ebb0a` | `2366c0b77ef968154ad6134dba7c312f5ba5fa30d6b35f510e48b1947e222a49` |

| Gate (both fresh kernels, Crabc `c3081da4…` and musl `d17a0525…`) | Result |
|---|---|
| `xsh-workload.sh okay` | PASS `okay 112 cases`: `passed=111 failed=0`, then `ASTER_XSH_WL_PASS pid1::orphan parent=1 outcome=reaped`, init code 0 in both boots |
| `xsh-workload.sh mismatch` | PASS `mismatch 112 cases`: `passed=110 failed=1`, init code 256 |
| `xsh.sh startup` (Crabc `6b88ef53…`, musl `44797025…`) | PASS |
| `ext2-matrix.sh` from `fix/ext2-ro-atime` (`98f642e7…`) | exit 0, 40 `ok`, no `FAIL` |

All 36 QEMU processes reported KVM present and enabled, and none timed out.
Timings are waived; the host load average was 18 to 28.

## Reproduce

The runners live in `test/qualification/forge-pvh-kvm/`. Build the container
image from the Alpine digest and packages above. Run each gate inside it with
`--device /dev/kvm --network none` and `-u` set to the invoking user; run
Firecracker on the host. Each output path must not exist yet.

```sh
d=test/qualification/forge-pvh-kvm
sh $d/build-kernel.sh SCRATCH ASTERINAS_68256e43 CARGO TOOLCHAIN CARGO_OSDK llvm|PLUGIN INIT_CPIO_GZ VDSO SEED_REGISTRY
python3 -I $d/kvm-probe.py
sh $d/boot-pair.sh KERNEL KERNEL_SHA256 init.cpio.gz no-init.cpio.gz OUT
sh $d/xsh.sh startup|sqlite|negative|okay|mismatch KERNEL KERNEL_SHA256 ARCHIVE ARCHIVE_SHA256 PREFIX
sh $d/xsh-workload.sh okay|mismatch KERNEL KERNEL_SHA256 ARCHIVE ARCHIVE_SHA256 PREFIX
sh $d/firecracker.sh FIRECRACKER tools/firecracker_args.sh KERNEL KERNEL_SHA256 init.cpio.gz no-init.cpio.gz OUT
sh $d/ext2-matrix.sh KERNEL KERNEL_SHA256 INITRD INITRD_SHA256 NOREAD_INITRD NOREAD_SHA256 BLANK_SEED /mnt/OUT
```

Pack XSH archives with `forge-pvh-xsh-initramfs.py`. Pack the workload archive from `test/qualification` with
`PYTHONPATH=. python3 -B forge-pvh-xsh-workload/pack.py XSH XSH_SHA256 XSH_REPOSITORY 5cfbcda1b38030662a7b9135a9b4e225c169f90a OUT.cpio`. Pack ext2 archives with
`forge-pvh-xsh-ext2/pack.py`, using a fixture copy whose `persist.xsh` is
replaced by `persist-noread.xsh` for the no-read variant. Disk images, logs and
binaries are kept out of Git.

The scratch drivers `final-qemu.sh` and `final-fc.sh` used the fresh ELF
pairs above and fresh output roots. Run the listed commands in that order
for both kernels, then run the disk matrix for each kernel and runtime.
The kernel builder used a separate empty scratch directory per backend,
the Nov 9 toolchain at `/work/tc09` and the pinned positive PVH initramfs.

| Fixture | SHA-256 |
|---|---|
| `init.cpio.gz` | `461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486` |
| `no-init.cpio.gz` | `2e78a4d30ab22c942efc0399e6932c058fb67d318339171e6cc3bab64a237332` |
| `crabc-negative.1.cpio` | `fca45c36c7b788497c27b802987c5373919622b40efe83225cd7c2406b5fb27c` |
| `crabc-sqlite.1.cpio` | `a8c11952b0bfcee9a82f3c8e9aa40c784a869177ce034f4e328d2cc752316bbc` |
| `crabc-startup.1.cpio` | `9f09eb4875276edcacd03fcb0c5f2c577cda90c9e84c7d3bc3b39b7031a1b763` |
| `crabc-step4.1.cpio` | `c164936875617eed6aabc240ebf1b82aeb2d6cb1f949a1486ed5122a508aabbe` |
| `musl-negative.1.cpio` | `fca45c36c7b788497c27b802987c5373919622b40efe83225cd7c2406b5fb27c` |
| `musl-sqlite.1.cpio` | `2c5ec196ad084c408db923adacad941851ebfa92d96c370883f161e36a420324` |
| `musl-startup.1.cpio` | `44797025fc8f0ec3a8f623cc7c6d2b00e5e8ccb1ec7b61e7af44dae8419e05bb` |
| `musl-step4.1.cpio` | `9c7bb90f1b2bc90beee11fa6e46c843c9dd74ffd54597a93f60c3ab4562594d9` |
| `crabc-ext2-noread.1.cpio` | `1f25e08fb0396db04df5b47607c60435d51f6b4b851fc2e22ec28e0c122b784f` |
| `crabc-ext2.1.cpio` | `10a6197174db1644bcfe56457786512f015142383273e6d3e3b38363a4d7ca76` |
| `musl-ext2-noread.1.cpio` | `5d1c1c52cdf4776f2382b43c75861b669a9eaca261233bb3e39caeab749e0587` |
| `musl-ext2.1.cpio` | `a58c2aa367d290ecadfda978f1256fbfd24ff71c25fa62d994ce74feff12e8f8` |
| `blank.1.ext2` | `179e506b7cd3063720ebeb2b70278ca48119711f6459cfe2cbe487563dde660a` |
