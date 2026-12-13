# Forge PVH qualification under KVM

This receipt reruns the opt-in Forge PVH gates on real KVM. Earlier
receipts used TCG or a Cloud executor: [PVH qualification](forge-pvh-qualification.md),
[XSH consumer](forge-pvh-xsh-consumer.md), [Step 4](forge-pvh-xsh-step4.md)
and [ext2 restart](forge-pvh-xsh-ext2.md). None of the historical kernel ELFs
were recovered, so every kernel below is a fresh build with its own digest.
No default, release, merge or host configuration changed.

Result: the fresh LLVM kernel passes every boot, XSH and Firecracker gate.
The fresh kernel from Forge PR #8 head `6eeee651c9bc07a5f6f43fedf25f902ce30fefda`
triple-faults before its first console byte, under both QEMU/KVM and
Firecracker. Adding only Forge commit
`be0fe2bc0c1ecd2589563326bbbde750eb69b36f` ("return architectural CPUID to
kernel code"), which PR #8 lacks, makes every gate pass. ext2 read-only
unmount still fails on every kernel: a rejected atime WRITE.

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

All fresh kernels were built by `build-kernel.sh` from Asterinas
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

| Label | ELF SHA-256 | Backend |
|---|---|---|
| LLVM fresh | `0616fb9ab797c8da25a5a4eab70563dbf80129e5dc7e708ba6ba359af7da5a2e` | rustc LLVM |
| Forge PR #8 fresh | `037f3d92b1ad50d64fa287bbcc27c213e949aba19cf6869cb981466b303a6ebb` | plugin A `d873de23ca2a393d5586090d378e6da558ee123b68d688e6014628b69a7c4043` |
| Forge PR #8 fresh, plugin B | `2e2466834e9670c6f4120a88c52d4f144641e3311f4c60671cf0cb4c274d3fcf` | plugin B `1f1fefcc42ccc3287a69f436f9c7a1efdf6af1b0cb76ab0b3da3143dbd8bdd1a` |
| Diagnostic: PR #8 + `be0fe2bc` | `5b4d4939d145c8277912c795cf06256a46019925920218a657ebd6bf985b36ed` | `55e78112ae130f05f550582599a39b4daaa3a0d9889e30af744375d7e6c03292` (patch `babe6b73…`) |

The diagnostic kernel is not PR #8 and not the native core/alloc candidate.
Plugins were built with the owner command:
`RUSTUP_TOOLCHAIN=nightly-2026-11-09-x86_64-unknown-linux-musl RUSTFLAGS="-C target-feature=-crt-static" cargo build --release --locked -p rustc_codegen_forge --target-dir FRESH`.

The plugin is not byte-reproducible. Plugin A used the default `kache`
wrapper. Its `.text` (`1be583d8…`) equals that of the owner's
`698cc1e056ece5a17504c124a66ffac5b3143dc1d0644fc586ba21ff53fbc851`, but the
whole file differs; that match may reflect `kache` reuse. Plugin B set
`CARGO_BUILD_RUSTC_WRAPPER=`, and its `.text` (`ec113538…`) differs. Kernels
from A and B fail identically.

Guest inputs equal the receipts' pins except where noted:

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

## Matrix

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

Forge PR #8 failure: the serial log is empty. QMP reports
`SHUTDOWN {"guest": true, "reason": "guest-reset"}` 0.2 to 0.3 s after
`cont` under `-no-reboot`, and QEMU exits 0. Firecracker creates the VM and
vCPU, then logs `Unexpected exit reason on vcpu run: Shutdown` and exits with
`exit_code=1`. On AMD SVM, KVM resets the VMCB at the triple fault, so a
paused HMP capture showed only reset-vector state. The diagnostic kernel
differs only by `be0fe2bc`, so that commit is sufficient for boot.

## ext2 discriminator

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
`i_atime` low byte; atime went from `0x6b1ed447` to `0x6b1ed44c`. The only
failed request in any run is that WRITE. The read-only refusal is atime
writeback from a read-only mount, not a FLUSH. This repeats the LLVM TCG
discriminator on KVM for both kernels and both runtimes. A clean unmount
followed by a fresh VM says nothing about crash durability.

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
sh $d/firecracker.sh FIRECRACKER tools/firecracker_args.sh KERNEL KERNEL_SHA256 init.cpio.gz no-init.cpio.gz OUT
sh $d/ext2-matrix.sh KERNEL KERNEL_SHA256 INITRD INITRD_SHA256 NOREAD_INITRD NOREAD_SHA256 BLANK_SEED /mnt/OUT
```

Pack XSH archives with `forge-pvh-xsh-initramfs.py`. Pack ext2 archives with
`forge-pvh-xsh-ext2/pack.py`, using a fixture copy whose `persist.xsh` is
replaced by `persist-noread.xsh` for the no-read variant. Disk images, logs and
binaries are kept out of Git.

## Next actions

1. Forge: add `be0fe2bc` to PR #8, rebuild the plugin, and rerun
   `boot-pair.sh`, `xsh.sh` and `firecracker.sh`. Do not merge from this
   receipt.
2. Asterinas ext2: do not write back atime on read-only mounts, and keep
   writable writeback errors visible. Rerun `ext2-matrix.sh`; the reader must
   reach `unmount=ok writes=0`.
3. Native core/alloc: supply the `33ea85a4` or `6b08c685` ELF or a native-pair
   capsule, or build the candidate fresh once PR #8 carries `be0fe2bc`.
4. Plugin reproducibility: build twice without `kache` in two fresh target
   directories to separate compiler nondeterminism from cache reuse.
