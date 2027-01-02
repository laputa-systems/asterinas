# Roadmap

This is the single plan for this repository: all current and future work, and the handoff for resuming it. Campaigns are sections below, and their items interleave in **Sequence**. "Resume the roadmap" means continue from **Status**.

## Status

### Linux displacement for Laputa, 2026-12-28

The owner restarted kernel development. Qualify the interfaces required by
[Laputa's workload inventory](https://github.com/laputa-systems/laputa/blob/master/docs/ASTERINAS.md)
against Linux. Keep the upstream suites as independent oracles. Each product
needs its own receipts for the architecture, image, kernel, device model and
failure paths. A pass on one product never qualifies another.

| Product | First consumer and exit criteria |
| --- | --- |
| Server | Boot xinit and XSH, install and update packages, run OxiSH, ntpd-rs, networking and confined agents. Build with Forge and Buildlib, recover state on XFS and roll back a generation. |
| Virtual desktop | Run Tinyland and Ghostty with software rendering, focus and input. Prove browser isolation, shared buffers, audio capture under load and service restart. |
| Physical desktop | Start with one named machine and firmware revision. Qualify EFI, NVMe, DRM/KMS, xHCI, keyboard and pointer, Wi-Fi, Bluetooth, battery, thermal control, suspend, resume and recovery on that machine. |
| Virtualization host | Derive the minimal host ABI from xvmm. Compare guest memory mappings, interrupt delivery, vCPU exits, virtio I/O, shutdown and restart against the same guest under Linux KVM. |

One coordinator owns shared interfaces, workspace dependencies, integration
and the Laputa pin. Run disjoint kernel and witness changes concurrently.
Serialize conflicting edits and pin promotion. Keep the host limits below.
No hardware, host access or unrelated repository hold changes with this restart.

**XF-05A merged 2026-12-15 as `3204fdd2b` ([#13](https://github.com/laputa-systems/asterinas/pull/13)).** The XFS writer is still experimental. Resume with XF-06 below.
Last accepted qualification lock: `ae7a06366b244`. Its lock verifies only with the original kernels restored from `~/.local/share/asterinas/vacation-20261203-qualification-inputs.tar.zst` on the owner's Mac. Main is at 9a2c3ac11 plus docs commits. It adds XF-00R (`fix(qual)`: a fixed build hostname makes kernel builds bit-reproducible) but has not been re-locked. Doc commits drift `source_tree_sha256`, so run `run.py lock --update` on the first integrated slice. Since `ae7a06366`, main changed only docs and that build flag, so no kernel or host test reran there; XF-00R was verified by two identical kernel builds.
- XF-00 done 2026-12-03. Replay at `ae7a06366`: `xfs-read` 7/7, `xfs-recovery` 4/4, `xfs-policy` 3/4. The policy failure is `xfs.bad-agf`, which returns EROFS where Linux returns EIO: a regression since XF-02 `8a13ed801`. Its fix is unverified on the parked XF-05A branch. git-build consumer frozen in [xfs-worktrees.md](xfs-worktrees.md#frozen-consumer-xf-00).
- XF-14 diagnosis done; see [xfs-worktrees.md](xfs-worktrees.md#device-contract-diagnosis-xf-14-2026-12-03). Linux XFS needs only FLUSH ordering, and so does Asterinas since XF-14B.
- XF-05A done 2026-12-15: journaled chmod behind the `xfs_rw_experimental` kernel, the `xfs.bad-agf` EIO fix, chown refusal before set-ID clear, and atomic mode/ctime stat. Final qualification at source `9c2fef193` with lock `d7f9c7e33` on threadripper: `run.py selftest` 142/142, `xfs-journal` 10/10, `xfs-policy` 4/4, `lock --verify` 144 checks; the earlier full run also passed `xfs-read` 7/7, `xfs-recovery` 4/4 and the read-write refusal check. The independent review of `e723039cb` requested two fixes; both landed in `f4c40fad2` and `4f3eedf5f`. Evidence is in the PR.
- XF-14A: the log scan leaves out records at the end that a crash tore, as Linux does. That covers a missing sector and a failed checksum, also when only the record from mkfs is left. A read-only mount then writes nothing. A writable mount clears the torn sectors before it appends, so the next record cannot be mistaken for part of the old one. Replay flushes the home sectors before it writes the unmount record, and a crash in between replays again. The writer writes its unmount record only at unmount. Neither needs atomic writes. Known gap: there is no equivalent of Linux's `xlog_verify_tail`, so a log whose tail was overwritten by a torn write is refused and left unchanged.
- XF-14B: XFS recovery and the writer run on virtio block. They need FLUSH ordering only, like Linux. The crash model rebuilds each flush-delimited state and also keeps part of the sectors written before the next flush, including while Asterinas recovers. Declared limit: a crash keeps each 512-byte sector's old or new contents. An object with a sector torn inside fails its checksum and the mount is refused, unless it is an attribute block or reverse-map leaf that the log holds completely. Known gaps against Linux: replay refuses any other object that changes in more than one sector or that a crash left with sectors from before and after a write, and a dirty log on a read-only disk reports EIO instead of EROFS. Checked with `run.py run --profile xfs-recovery --candidate asterinas` and `xfs-journal`.
- XF-06A: with `xfs_rw_experimental`, `write` appends to regular files, fills holes and overwrites. Each call allocates one extent and is durable when it returns: the data is flushed before one transaction logs the inode, the AGF and the changed B-tree blocks. Files that it cannot change are refused before the first write. Volumes with quotas are refused too. A writable shared mapping reports ENODEV. Checked with `run.py run --profile xfs-alloc --candidate asterinas`. Refused by the code but without a case yet: a write to a file with `security.capability` whose attributes are outside its inode (EROFS, because the write must remove the capabilities).
- XF-06B: `truncate` and `O_TRUNC` change the size of a file and free the blocks after its end, on the same volumes and files as XF-06A. The first transaction changes the size, and each one frees one extent, so a crash can leave blocks after the end, which the next truncate that does not grow the file frees. Until then, a write or a truncate that would make them part of the file is refused. A truncate that cannot free every block after the new end is refused before it changes anything.
- XF-06C: allocation and truncate edit free-space and reverse-map B-trees of any height. Blocks split, join and share entries as in Linux, and the group's free list supplies and takes back tree blocks. A transaction larger than one 32 KiB log record spans several, which become durable in order, so only the last one commits it. Blocks that a tree starts to use lose their old first sector before the transaction, so replay cannot take old contents for a newer block.
- XF-06D: `fallocate` gives unwritten blocks to the holes of a range, with and without `FALLOC_FL_KEEP_SIZE`. It fills one hole per transaction, so an error or a crash can leave part of the range with blocks. A write to unwritten blocks flushes the data before the transaction that marks only those blocks as written, so a crash never exposes old contents. That can split an extent in three.
- XF-06E: writes, `truncate` and `fallocate` work on files whose extents need a B-tree, including those that Linux wrote. The extents move from the inode to a tree when they no longer fit, and back when they do. The transaction that changes the extents also changes the tree and its blocks' owners. Files with such a tree are refused if inodes are larger than 512 bytes.
- XF-06F: `fallocate` punches holes and zeroes ranges, with and without `FALLOC_FL_KEEP_SIZE`. Each transaction frees the blocks of one extent. The last one also makes the clearing of the partly covered blocks durable, so a crash can leave a part of the range as it was. A zeroed range gets unwritten blocks after its old ones are free. The page cache drops the range's pages, also from shared mappings; a private mapping keeps the pages that it already read. Collapsing, inserting and unsharing ranges report EOPNOTSUPP.
- XF-06G: writes, `truncate` and `fallocate` work on files whose blocks have other owners, such as the clones that Linux made. A write to such blocks goes to new ones, and the transaction that maps them also takes one owner from the old blocks in the reference-count B-tree. Blocks become free when their last owner goes. Clearing a part of a shared block copies it first. Files with a copy-on-write extent size and volumes with unfinished copies are refused, and so is a change to blocks with 2^32 - 1 owners.
- XF-07A: with `xfs_rw_experimental`, `chown` and `utimensat` change the owner, group and timestamps of any inode, as `chmod` does the mode. Each call is one transaction and durable when it returns. A new owner clears the set-ID bits in the same transaction. Times that the volume cannot store become the closest ones it can.
- XF-07B: with `xfs_rw_experimental`, `open` with `O_CREAT` creates regular files in directories. One transaction takes a free inode and adds the name, so a crash leaves both or neither. The new inode records its parent if the volume has parent pointers.
- XF-07C: a volume without free inodes gets 64 more in the transaction that creates the file, within the volume's inode limit. A directory moves from its inode to one block, and then to several blocks with an index, in the transaction that adds the name. Volumes whose directory blocks are larger than their blocks are refused. The kernel does not add sparse inode chunks.
- XF-07D: `mkdir`, `symlink`, `mknod` and `bind` create directories, symbolic links, FIFOs, sockets and device nodes in the same single transaction. A target that does not fit in the inode gets a block in it. As on Linux, targets have at most 1023 bytes, and device numbers above 511 for the major and 2^18 - 1 for the minor report EINVAL. 
- XF-07E: `unlink` and `rmdir` remove a name in one transaction. If it was the last one, the file goes on the list of deleted files in its allocation group and stays usable until its last close, which frees its blocks and its inode. A large file takes several transactions for this. After a crash, the next mount frees the files that are still on such a list, also if Linux put them there. Directories give back empty blocks and return to their inode once their entries fit there. Files with attribute blocks outside the inode, realtime files, and immutable or append-only files are refused before the first write.
- XF-07F: `link` adds a name of a file, and `rename` replaces one by another in the same or another directory. Each is one transaction, so a crash leaves the old names or the new ones. The file that loses the new name stays usable until its last close, as after `unlink`. A moved directory gets the inode number of its new parent. A file whose names no longer fit in its inode is refused with EOPNOTSUPP, and so are immutable and append-only files. `RENAME_EXCHANGE` and `RENAME_WHITEOUT` report EINVAL.
- XF-07G: a directory whose names need more than one index block gets a tree of index blocks, and returns to one block when its names fit there again. Linux's large directories can change too. The first change reads the whole index and its free-space blocks. The last four changed directories stay in memory, so later changes read nothing, but their cost still grows with the directory. In a volume with inodes of 1024 bytes, a change that spans both sectors of an inode is refused (EOPNOTSUPP): some names of new files in small directories are affected.
- XF-09A: `setxattr` and `removexattr` change `user`, `trusted` and `security` attributes and access lists that fit in the inode. Each call is one transaction and durable when it returns. An access list and the mode change together, new files of every kind inherit the default list of their directory, and a new owner clears `security.capability` in the same transaction. Attributes take room from the data in the inode, down to 40 bytes. A value above 255 bytes, one that does not fit in the inode, and a file that already has attributes outside its inode are refused with EOPNOTSUPP. A removal from such a file reports EROFS, so a write to it cannot leave its capabilities behind. Immutable and append-only files report the same errors, not Linux's EPERM. `security` attributes other than `security.capability` need `CAP_SYS_ADMIN`, on every file system. In inodes of 1024 bytes, attributes stay in the first 512 bytes.
- XF-12A: `FICLONE` makes a file share the blocks of another one, up to the end of the source. It is durable when it returns, and never copies data. Each transaction replaces up to 32 runs of blocks, so after a crash each block has its old or its new contents. Holes and unwritten blocks of the source become holes. The kernel holds the volume's journal lock for the whole call, so other changes wait for a clone of a file with many extents. Files with an extent size hint and immutable or append-only files are refused with EOPNOTSUPP, as source too.
- XF-12B: `FS_IOC_FIEMAP` reports the extents of regular XFS files with their device offsets, and marks unwritten blocks and those that several files share. Other files report EOPNOTSUPP, and `FIEMAP_FLAG_XATTR` EBADR.
- Retire ext4 after extracting shared CRC32C and applicable regression machinery. Keep ext2 only for bootstrap and qualification until XF-15.
- LC-31/35/48 partial lanes. `integration/xfs-pipe-neighbor` (a75a52097e03f): n1-config 6/7, IPv6 discovery missing. `feat/lc31-unix-buffer-pages` passed. `feat/lc35-neighbors` passed 15/15 neighbors but failed router discovery. `feat/lc35-ipv6-ndp` (36308ddb8af34) has an unbuilt RA edit; resume SLAAC there. `feat/lc35-ipv6-ra` holds earlier DAD work. `test/lc48-evdev-input` (090027ddf0783) has evdev queue probes; next is per-client filtering.
- LC-32, partial: unmapping no longer needs the heap, so a process that is killed because memory ran out can free its memory. Before, the kernel stopped with "Heap allocation error". Upstream `2a18de486` still collects unmapped frames in a growing vector and queues one heap callback for each flush. Two paths are left: `mremap` of a large populated range can use up the reserve in one step, and other RCU callbacks still need the heap.
- Upstream refresh: `main` contains upstream through `18c40bd24` (slice 3). Slices 4 to 6 follow as one pull request each, up to but not including `a3dca0d78`, where EXT2 starts to share its block mapping with EXT4. Left out because the cargo mirror lacks the crates: `uart_16550` 0.9.0 and 0.10.0, `uefi` 0.41.0 and `uefi-raw` 0.17.0.
- The guest regression suite (`make run_kernel AUTO_TEST=regression`) runs to its end again with 2 GiB: about 1,170 test summaries, none with a failure, on 2026-12-23. The [regression job](../.github/workflows/regression.yml) runs it for every kernel change; before that, three panics that an ordinary user could cause (`mremap`, `connect`, `/proc/net/unix`) had reached main unseen. The job does not cover programs that no `run_test.sh` lists; see **Regression programs that nothing runs** in **Later**. `ext2/short_rw` and `tmpfile` also pass on Linux 7.3 with ext2.
- XSH's native corpus runs in the Laputa guest as an unprivileged user with `infra/asterinas/run-test-vm.xsh`. On 2027-01-02, 106 of its tests did not pass at `d4224312a`, and two shards stopped with a kernel panic. The scheduler and `/proc` retention fixes ([#68](https://github.com/laputa-systems/asterinas/pull/68)) and `tee` ([#69](https://github.com/laputa-systems/asterinas/pull/69)) ended the panics and made 43 of them pass. `strace` then failed on programs with several threads, because the retention had hidden a wrong wait order; that is fixed too. Linux does not pass 38 of the 106 in the same guest either: it skips 28 of them. What is left, by cause, with the XSH tests that show it:
  - Unprivileged user namespaces: `unshare` reports EPERM, and `setns` reports EINVAL where Linux reports EPERM. Any user can read `/proc/<pid>/ns/user` of another user's process (`test-unshare`, `test-nsenter`, `test-lsns`, `linux_namespaces`).
  - `getrusage` and `wait4` report an `ru_maxrss` of 0 and too little CPU time for children that were waited for (`process_usage`).
  - `sendto` with ancillary data reports ENOPROTOOPT (`linux_net`, `syslog-service`).
  - On a processor with more than one core, a thread can read a `CLOCK_MONOTONIC` value from the vDSO that is up to 250 ns older than one that another thread has just read. The prebuilt vDSO reads the counter with a plain `rdtsc`. Linux patches in a fence when it starts; this kernel does not.
  - Sending no bytes on a TCP socket blocks for ever (`net_sockets`).
  - A blocking open of a FIFO without a peer cannot be interrupted (`process`, `fs_prims`).
  - `bind` gives a Unix socket mode 0755 where Linux gives 0600 (`unix_listen`).
  - `/proc/sysvipc` is missing. Opening a removed directory and `cp --parents` differ.
  - Each tmpfs mount that is unmounted keeps about one page and 4 KiB of slab.
- Earlier comparison branches, with evidence via `git show ae7a06366b244:docs/roadmap.md`: `feat/lc31-file-advice`, `fix/lc31-direct-enospc`, `fix/lc31-writeback-batching`, `integration/lc31-dirty`, `test/lc31-pressure-profile`, `feat/lc35-netcfg`, `integration/lc35-netcfg`, `test/lc35-neighbor-replace`, `integration/lc47-job`, `test/lc41-identity`, `integration/lc30-inotify`, `integration/compat-storage-tty`, `feat/xf03-unwritten-seek`, `feat/xf05-rui-restart-profile`, `test/xf05-rmap-fragments`.
- Separate owner work: `campaign/ctrs-vz-admission`, `feat/bctl-as1-seccomp`, `feat/bctl-as2-pidns`, `feat/bctl-as2-userns`, `feat/bctl-as3-ipc`, `fleet/scoped-clean`, `upstream-pidns`. Local edits are preserved on `build/consume-graviola-rustup`, `build/osdk-sasl-package` and `lane/ovmf-hash2`.
- Archives: `archive/asterinas-scratch` and `archive/asterinas-vacation-20261203`. The parked local edits are on `wip/lc35-ipv6-dad`, `wip/osdk-sasl-libressl`, `wip/ovmf-hash2-mbedtls` and `wip/ext2-write-fault-test`; none is tested. The owner's Mac keeps the reports, logs and scripts of the 2026-12-03 closeout in the private `~/.local/share/asterinas/vacation-20261203-reports.tar.zst` (extract with `zstd -dc --long=27`). The disk images, build outputs and stopped engines were deleted; rerun the qualification cases from the pinned branches.

### Parallel priorities

Use the existing harness and ownership sets. Start storage, core ABI,
confinement and memory pressure at P0. Networking, virtual desktop, audio,
USB, ARM64 and toolchain work proceed at P1. Physical machines and xvmm
host support are separate P2 targets. Keep macOS and Hydrogen holds.

| Lane | First checkpoint | Product exit |
| --- | --- | --- |
| Storage | Reproduce first-record tears in XF-14A, then exercise torn writes and FLUSH ordering in XF-14B. | G2X plus XF-15, including real reflink and CoW isolation in packaged git-build. |
| Process, IPC and memory | Promote LC-26–LC-32 alongside XFS. Use the locked baseline filesystem for narrow gates; reconcile existing lanes before assigning work. | Laputa boot, update, recovery and networking; pinned musl Laputa/XSH workloads survive process churn and pressure. |
| Isolation | Start LC-41/43 and focused LC-44/45 evidence as their own prerequisites allow. Refresh BCTL-84 before deciding which parked fixes are still needed. | bctl: unmodified, owned musl Hydrogen with real sandbox, CDP, renderer recovery and durable profiles. Reactor stays in production; LC-46/G4 remains separate. |
| ARM64 platform | LC-52A and CC-13A/B platform/ABI work are independent of writable XFS. Actual HVF/VZ work waits for an owner-connected Mac. | ctrs: native ARM64 VZ appliance with lifecycle, resource limits and qualified storage. Linux remains the reference and fallback. |
| Host transport and networking | Continue LC-33–LC-35. Verify IPv6, TUN, Xnet routing and crabtables policy against Linux. Stage virtiofs/vsock semantics on supported backends ahead of backend-specific CC-05/07 product integration. | Coherent host edits, correct file and connection lifetimes, and bounded cleanup on each named backend. |
| Virtual desktop and audio | Run LC-47–LC-51 alongside the server work. Start with the existing DRM/input path, then qualify shared-buffer stages for named Laputa or bctl consumers. | Software-rendered Wayland first; accelerated presentation and content-checked ALSA audio are separate gates. |
| Memory pressure | Exercise LC-32 reclaim and OOM, swap partitions, XFS swap files and compressed swap caching under constrained builds. | Verify page contents after eviction, bounded pressure, accounting, victim isolation and recovery with Kache and Buildlib. |

### Forge compiler dogfood

**Owner priority, 2026-12-16.** Forge promotion is on the critical path. Resume the native compiler-builtins archive closure from the [reviewed checkpoint](https://github.com/laputa-systems/forge/commit/0feb2d653ea9dd4a120f48ec6eecec519dd8ea10); qualify exact providers, native guest boot and a real Laputa/XSH workload without target fallback. LLVM remains the differential and rollback reference and current default until the existing promotion gates pass. Keep storage work tied to real workloads; do not widen compiler research beyond required consumer closure.

Forge remains an independent opt-in toolchain lane with its existing host requirements.

- Follow [XSH's rollout](https://github.com/laputa-systems/xsh/commit/edbaf8fda6ac680e0b7809b414bd34e3e908142e):
  qualify Forge for developer/test builds first. Keep LLVM as the reference,
  rollback, and shipped-artifact backend until separately promoted. This is a
  Rust codegen change, not removal of the linker or the OSDK ELF tools.
- The owner aligned both Asterinas toolchain pins to `nightly-2026-11-09`,
  matching the [canonical fleet musl builder](https://github.com/laputa-systems/stuff/blob/main/docker/musl/rust-toolchain.toml)
  and [owned musl Forge bundle](https://github.com/laputa-systems/forge/blob/aaf861b4359779e39baf840737882b4073bbb10c/sources.lock.json).
  This was a pin-only decision, not a kernel qualification or Forge cutover.
  Keep the fork on the fleet pin. FG-1 uses the shared November 9 pair with LLVM
  as the same-nightly control. The old November 16 LLVM result is historical.
  No glibc Forge binaries.
- The [focused PVH codegen witness](https://github.com/laputa-systems/asterinas/blob/6ce945cd4fb7dea395f4da9228f33deaa169d1d3/test/qualification/forge-pvh-probe.sh)
  passes its LLVM control on the previous November 16 musl toolchain. It checks
  the actual Xen note and linker script plus a native atomic/assembly result;
  the witness does not build or boot the kernel.
- **FG-1 checkpoint:** [Forge review branch `1d6f63bb`](https://github.com/laputa-systems/forge/commit/1d6f63bbd02641fc883fe67d653d5b6cb5512bf4)
  adds explicit, opt-in freestanding x86-64 LLVM-free Rust codegen for a scalar
  subset, with the pinned rustc integrated assembler for handwritten assembly.
  The November 9 musl pair passes the [expanded PVH witness](https://github.com/laputa-systems/asterinas/blob/c85a28120d1e677f083e83b10ed5fcd872de94c6/test/qualification/forge-pvh-probe.sh):
  linked Xen note, atomic/assembly results, odd-size and overlapping copies,
  guard bytes and no SIMD registers in the probe object. The real OSTD crate
  with `pvh_boot` also builds when its dependencies are built with LLVM.
  With the repository-pinned vDSO (`8af571775a3d3a1df3e` in its producer repository),
  a separate `cargo rustc -p asterinas --features pvh_boot` also built the top-level
  kernel crate with Forge and LLVM dependencies on the fleet nightly. Neither
  crate result is a kernel-link or boot receipt.
- **Soft-float checkpoint:** [Forge `91a01dea`](https://github.com/laputa-systems/forge/commit/91a01dea05d833faaff1b4dc226fe3bb4a72d089)
  now lowers sign operations, comparisons, min/max, copy-sign and basic
  arithmetic. Nov 9 musl: 16 target tests, 70 sign/ABI cases, 100,400 comparison
  pairs and 10,144 min/max/copy-sign pairs per width passed. Arithmetic passed
  34 cases with eight helper definitions traced to the pinned LLVM-built
  guest `compiler_builtins` archive; removing the archive failed the link.
  The strict OSTD crate-graph retry passed `funty` and reached
  `uefi-raw` time formatting, which needs signed integer-to-float conversion
  (`stof`). Next: qualify scalar casts, then retry the strict build. The OSDK
  link and a Forge-built `compiler_builtins` archive still need independent
  qualification, including the helper-cycle guard.
- **Cast checkpoint:** [Forge `e836cf2e`](https://github.com/laputa-systems/forge/commit/e836cf2e635c15a67c59943159f24f5d51bef846)
  passes 17 target tests and 6,400 matched integer-to-float and float-width
  wire cases on the pinned guest helper archive. Strict OSTD advances through
  integer-to-float conversion and now needs saturating float-to-integer
  (`ftos_sat` in `uefi-raw`, `ftou_sat` in `gimli`). Keep the separate
  Forge-built helper archive and actual OSDK guest gates.
- **Saturation checkpoint:** [Forge `b7efc558`](https://github.com/laputa-systems/forge/commit/b7efc55828de3dc7626ff3a26f875d9961c133ad)
  passes 8,760 matched saturating-cast wire cases without an archive
  dependency, plus the PVH object witness. The strict OSTD guest crate graph
  now compiles with direct Forge codegen; this run used the pinned prebuilt
  Rust sysroot and did not rebuild `core`, `alloc` or `compiler_builtins`.
  A subsequent strict build of the full `asterinas` kernel crate graph with
  `pvh_boot` also passed on the same prebuilt sysroot, in 1m 27s. It produced
  an rlib, not an OSDK-linked or booted kernel. A strict OSDK-style build-std
  probe reaches compiler-builtins 0.1.160's libm `acos` helper, whose call to
  `__muldf3` is stopped by the explicit recursion guard. Prove safe edges
  across codegen units before permitting helper calls inside the runtime;
  the prebuilt-archive witness cannot clear this gate. LLVM remains the default.
- **Boot witness:** The [exact Asterinas Forge PVH replay](https://github.com/laputa-systems/asterinas/blob/e190e571f4779ca584531fe5e21ae49c7aac87c5/docs/forge-pvh-boot-witness.md#verified-forge-pid-1-boot-with-the-prebuilt-sysroot)
  verified all 129 guest Cargo fingerprints selected Forge, and the
  linked Xen descriptor matched the physical boot entry. ELF `34e18c3d`
  reached PID 1 with QEMU TCG 11.0.5 (exit 33); the same ELF without
  init failed in the guest without the marker (exit 65). This uses the
  explicit Nov 9 LLVM-built guest sysroot and the reviewed opt-in
  launcher and [Forge CPUID fix](https://github.com/laputa-systems/forge/commit/be0fe2bc0c1ecd2589563326bbbde750eb69b36f).
  The earlier `45aa14c4` and `3bf4b7d9` boot images are LLVM controls.
  **Portable Firecracker preflight:** Independently verified the same
  ELF's Xen entry and both initramfs inputs. The launcher emitted diskless,
  network-free configurations differing only in the initramfs. The cloud
  supervisor refused launch before starting a VM without delegated cgroup
  v2. Native Firecracker/KVM is deferred, not passed: rerun the paired
  PID 1 and no-init cases under D7, and judge by the guest marker and
  diagnostic rather than VMM exit code alone. Continue the Forge-native
  sysroot work independently. LLVM remains the default.
- **Build-std audit:** The [direct pinned OSDK replay and archive staging](https://github.com/laputa-systems/forge/blob/232498d3b9bc224334a353dbb8d2a5c1027cb513/docs/asterinas-freestanding.md#compiler-builtins-scratch-publication-experiment)
  proved the software-float helper graph acyclic (15 roots, 287 reachable
  IR functions), then refused before emitting an archive. Independent
  native audit and no-clobber staging passed on the LLVM reference;
  the final-link fixture rejects a competing provider. Next emit and
  audit the Forge-built archive, then prove providers in the final guest
  link. The recursion guard and production defaults remain unchanged.
- **Float-width checkpoint:** [Forge review `8a647937`](https://github.com/laputa-systems/forge/commit/8a6479372c92c805ab2cf3749ee90083c9a9f128)
  independently matched pinned LLVM for the observed binary16 operations:
  transport and signs, comparison, direct binary32 casts, and ordinary
  add, subtract, multiply and divide. Binary32/64 ties-to-even also passed.
  The exact OSDK replay completed the all-CGU helper-graph audit and
  reached native emission, then rejected scalar binary128 carried as
  `v128` in CGU .03. No Forge archive was emitted; the pinned LLVM
  control emits it. [The binary128 ABI witness](https://github.com/laputa-systems/forge/blob/62d111032eb278b768105fd0b746516ae0c22ec9/docs/asterinas-freestanding.md#binary128-abi-checkpoint-not-enabled)
  proves two ordered 64-bit lanes can split between a register and the
  stack, unlike generic `i128`. The separate [binary128 transport spike](https://github.com/laputa-systems/forge/tree/783f970edd29db77c5b696d343c5c5577f181d87/tests/asterinas-binary128-wire)
  passed scalar C and panic-abort Rust calls, including fresh outbound
  spills and exact scalar `f128`/`u128` bit transport. The independent
  native oracle passed 196,608 checks each at O0 and O2. Both numeric-cast
  directions, unproved aggregates, and memory operations remain refused.
  Normal Forge separately passed the integer normalize return, including
  the actual pinned implementation. The [quad add reference](https://github.com/laputa-systems/forge/tree/a82164817ccf6a41a3eeb58b95fe6cbe7a359814/tests/asterinas-binary128-add-oracle)
  matched 108,143 operand pairs using the pinned LLVM provider. The next
  gate is to emit only the audited quad add helper chain in Forge.
  A [no-emission diagnostic](https://github.com/laputa-systems/forge/commit/5798244674cd6b138fa0bf5282bed050a40657a0)
  now records the resolved Rust identities and queries 33 concrete callee
  ABIs. The two receipts corroborate all 30 reference functions; nine
  integer MIR edges have no separate reference call relocation. Prove
  their lowering and every emitted call and data reference, then link
  without a competing LLVM provider. No Forge-built archive or guest
  provider proof yet.
  Native KVM remains deferred; LLVM stays default.
- **Sysroot closure and guest-link checkpoint:** The
  [integer leaf witness](https://github.com/laputa-systems/forge/tree/d3af81ec56ac5bf2f51a19b9d65fc85425948bd3/tests/asterinas-binary128-add-oracle)
  matches a limb oracle at O0 and O2 and rejects an otherwise locally resolved
  call. It does not prove that the same edges disappear in the pinned Rust
  closure. The [standalone ELF audit](https://github.com/laputa-systems/forge/commit/7409b4a097505d03d8bc68e76c367e3ec79d4ca5)
  and [OSDK final-link gate](https://github.com/laputa-systems/asterinas/blob/02a9e2f02da24f5f3b381e7ba6818e5db72caacb/docs/forge-pvh-provider-handoff.md)
  passed their controls, including real stock LLVM-provider rejection.
  The old PID-1 witness contains no `__addtf3`. Next emit the exact pinned
  Forge helper closure, pass both independent gates on its artifacts, then
  rerun paired QEMU TCG controls on the resulting kernel. No default change.
  The [Forge boot integration](https://github.com/laputa-systems/forge/commit/be1958d41643bf5c785a470e9947ed8a0b84e5eb)
  brings both boot fixes onto the current experimental runtime branch:
  pinned Alpine build, hardware CPUID, lazy archive controls and exact
  no-emission quad diagnostic pass. The mixed-codegen boot was replayed
  separately; these checks do not qualify a new Forge sysroot.
- **First native quad-add helper:** [Forge `3214d5fa`](https://github.com/laputa-systems/forge/tree/3214d5fa9c7815533073979cf2bbb06156d86fbb/tests/asterinas-binary128-add-oracle)
  emits the exact pinned Normalize instance in isolation. The 108-byte
  body preserves the hidden-return ABI, inlines its three integer calls,
  and has no text relocations or undefined symbols. Separate Forge-only
  and LLVM-only links each passed 65,648 valid subnormal inputs, trapped
  on intentional shift overflow, and failed without a provider. Next
  lower the remaining typed helper bodies and produce the actual
  `__addtf3` provider; no archive or guest proof yet.
  [Unified Forge review `c0039e37`](https://github.com/laputa-systems/forge/commit/c0039e375749bcaf9c319143910beee2bd358392)
  independently reran these checks with the boot fixes and both ELF
  audits on one branch. It reproduced the exact Normalize object bytes
  and rejected that object as an incomplete `__addtf3` provider. The
  post-link audit detects direct calls without relocations and rejected
  a wrapped reference that still passed all 108,143 arithmetic vectors.
  The [current unified tip `6e1136a0`](https://github.com/laputa-systems/forge/commit/6e1136a09aa58a5344d018d91bbd89f3fc9c527a)
  reproduces all seven covered object sets (Add, Sub, Mul, compare, Narrow,
  Div and wide shift) byte-for-byte and
  refuses conflicting experiment modes. The boot regressions and reusable
  ELF audits remain in the same review branch.
- **Native quad-add root verified:** [Forge `8a33de16`](https://github.com/laputa-systems/forge/tree/8a33de167d8e0a5b50e301c8b36cad8365d3661d/tests/asterinas-binary128-add-oracle)
  independently reproduced the isolated native object from the exact pinned
  rustc invocation and typed closure. The explicit Forge-only link passed
  108,143 independent arithmetic cases; both object and linked-code audits
  verified the actual provider and retained Normalize calls. Source-location
  data matched the pinned reference. A [reduced Asterinas final-link replay](https://github.com/laputa-systems/asterinas/blob/26686d0aca1d8fe876fa079e9ef07a66cba5b26f/docs/forge-pvh-provider-handoff.md#reduced-replay-with-the-actual-forge-quad-add-member)
  selected the real Forge member and rejected the competing stock archive
  even when lazy. This closes the isolated add-provider gate, not the full
  sysroot. Next emit and audit the remaining pinned `compiler_builtins`
  archive as a whole with no fallback, then run actual OSDK/paired TCG.
  The [Buildlib-backed setup was qualified](https://github.com/laputa-systems/asterinas/blob/ff04fdabde015bd2db2bf78d5a678423833dff46/docs/roadmap.md):
  hosted x86-64 and arm64 passed, and the Alpine replay rejected wrong
  nightly or missing backend before export. Native hosted OSDK still
  requires explicit components and an approved signed, immutable Nov 9
  bare-metal plugin with exact asset and installed digests (FRG-3).
  The existing release refuses this target. Package attestation alone
  is not final provider ownership or paired TCG qualification.
- **Whole-archive admission:** The [exact all-CGU preflight](https://github.com/laputa-systems/forge/commit/d8fcb31ab3d055d4e39b70d2efce4c8966b1d3d7)
  found all 37 reviewed Add instances, then refused 223 other typed quad
  functions before emitting IR or objects. Use the [archive cohort map and
  Complex reference](https://github.com/laputa-systems/forge/commit/888cd1b9c363d14e1ccee53797ab5ec56ef65501)
  and [FpResult reference](https://github.com/laputa-systems/forge/commit/13d8011fcd013d625f0e3340c92a796edb09a733)
  to qualify exact scalar and compound layouts separately. The [native
  subtraction extension](https://github.com/laputa-systems/forge/commit/c1a94b5dcdaf852d210a4a0e1716d8fc909ba0cf)
  adds just two typed functions and four calls, reusing Add; its isolated
  Forge-only link matched all 108,143 cases. The [native multiplication
  closure](https://github.com/laputa-systems/forge/commit/8731b9ece71f84613f37016213146ae4708a6c5b)
  matched 140,826 cases in a Forge-only link; the independent ELF audits
  checked its 34 functions, 75 transfers and 24 local data references.
  [Forge's seven native comparison roots](https://github.com/laputa-systems/forge/commit/568dbf1b4ef142e09a0a8d3e001ea7f2c86dc789)
  passed 3,222,128 signed-word checks in one Forge-only link. The
  [linked audit](https://github.com/laputa-systems/forge/commit/61122aab534f6ce2e1340607925bbb24c51d)
  treats the two exact four-byte tables as data and rejects transfers into
  them. Continue division and independent conversions, including the
  [native quad-to-double conversion](https://github.com/laputa-systems/forge/commit/5c1d0e4d5936b3448672712c8c91da85f75c0f45),
  which matched 299,632 cases and preserved the actual invalid-shift trap.
  The [three additional native float-width conversions](https://github.com/laputa-systems/forge/commit/6633cb25eda081c4eae2bc28b331e66b8a438c60)
  passed 426,198 exact cases total, with separate trap and data audits.
  The signed/unsigned quad-to-[64-bit](https://github.com/laputa-systems/forge/commit/c1ed211e2022b080e09d77432492d8e56791b001)
  and [128-bit](https://github.com/laputa-systems/forge/commit/596e5f9761fb9215d0d52af2dd155bf4aaf63811)
  conversions matched 1,049,068 and 1,049,044 results respectively in isolated
  Forge-only links. The [integrated Forge candidate](https://github.com/laputa-systems/forge/commit/e8eeee48df0af679c57f36adb8a72d4fd4ade3f8)
  reproduced every earlier proof object byte-for-byte and rejected mixed modes.
  The [native wide-shift Pair/indirect-return witness](https://github.com/laputa-systems/forge/commit/742165ad25d89ed092fd6e6eb69770c5977588e4)
  passed 12,288 cases through direct and Forge-generated callers. The
  [native division closure](https://github.com/laputa-systems/forge/commit/0a34af6f2d659d6f0cb66f5974dda29e38e00af5)
  now passes 84,716 Forge-only cases, with the actual wide-shift call,
  74 linked functions and 60 audited read-only data references. Basic quad
  arithmetic is covered. The [integer-power closure](https://github.com/laputa-systems/forge/commit/58b8d1480a06178d79e4e1ad302033c8f3346168)
  passed 44,560 cases using the actual verified native multiply and divide
  providers, with missing and competing LLVM providers rejected. Preserve the
  exact upstream panic boundaries, local data and native traps while
  qualifying the remaining families. The [integrated power and int64-to-quad
  paths](https://github.com/laputa-systems/forge/commit/d9cabdcfd8c4e49a67fa68524d391c37bcee9262)
  reproduced the earlier provider objects and passed 204,096 integer-to-quad
  cases. The [standalone signed/unsigned int128-to-quad pair](https://github.com/laputa-systems/forge/commit/30aa540524580c3dda45d67f4e062a7ded6d2b7c)
  passed 1,312,244 independent round-to-even checks and rejected a wrong tie
  result and an actual function-pointer substitution.
  The [native truncation proof](https://github.com/laputa-systems/forge/commit/83ca8c85fd93f4065a136db35e9ed7cf2e22dab5)
  separately verifies the scalar result and Rust's `FpResult<f128>` return
  layout, including the status byte, across 393,216 input encodings.
  The [combined proof backend](https://github.com/laputa-systems/forge/blob/d3fd647fd51661a3f245e423609a811590400751/docs/asterinas-wide-si-trunc-integration.md)
  reproduced 18 native object digests and passed 2,885,990 new conversion
  and truncation cases, including 32-bit conversions in both directions.
  The separate [native half↔quad proof](https://github.com/laputa-systems/forge/commit/fabc74fce334bce491dde24f9be724e69874cf43)
  reproduced both provider objects and passed 65,536 widening and 585,024
  narrowing cases. The separate [native ceil/floor status proof](https://github.com/laputa-systems/forge/commit/441446c30d3a90c230c003f0a1eae8b1ee753cb1)
  passed 393,216 encodings per operation through both public value and Rust
  status entry points. The [integrated rounding and half-width backend](https://github.com/laputa-systems/forge/commit/5c42a836dce508b20cb8728251a506058d7c36ff)
  independently reproduced all 22 provider object hashes and refused
  conflicting, unselected, and default archive emission. The separate
  [ordinary native min/max pair](https://github.com/laputa-systems/forge/commit/71a4c151867a732007b8612180e4d121745a5048)
  passed 1,000,400 input pairs per root, including NaN and signed-zero
  controls, with only the reviewed compare and multiply providers. Other
  min/max variants remain unqualified. A separate [native sign review](https://github.com/laputa-systems/forge/blob/baa50844f6355240cbed4195c489311a417256c4/docs/asterinas-quad-sign-tranche.md)
  passed 524,288 cases per root for absolute value and copy-sign. The
  [review integration replay](https://github.com/laputa-systems/forge/blob/0094124f37eaaf3fbd38141ab43485286fff587b/docs/asterinas-quad-sign-regression.md)
  verified all 23 previous provider objects byte-for-byte before advancing
  the review-only branch. This is not whole-archive qualification: default `cbrtf` recursion protection
  still refuses; the trusted staged check next stops at the internal Rust
  `cmp::<f128>` ABI. Use the
  [all-CGU closure plan](https://github.com/laputa-systems/forge/blob/594498da1df552e4c4051e62ab98312865718ade/tests/asterinas-binary128-add-oracle/full-archive-plan.md)
  to prioritize shared lowering and prove cross-CGU helper ownership
  without weakening the recursion guard.
  None of these isolated proofs grants whole-crate admission.
- **Opt-in runtime guest gate passed (QEMU 11.0.5 TCG):** The real pinned OSDK
  guest boot reached PID 1 after replacing the stock compiler-builtins archive
  with only the reviewed Forge-built [memory](https://github.com/laputa-systems/forge/commit/d888ee5ed131e041a6b7cbc0a0d1ab443f412bbf)
  and [i128 divide/remainder](https://github.com/laputa-systems/forge/commit/503049cc277576726d9b4ebb0515bae705af8dde)
  objects. All eight live public roots and 65 reachable runtime code sections
  traced to those two objects, with no stock compiler-builtins input and no
  unresolved or external runtime edge. OSDK ELF SHA-256:
  `6b08c6859d7d092f3e91431ef77cd94864c670163468c5ca23a495a7dec8ce90`.
  The [reproducible link replay and paired boot check](https://github.com/laputa-systems/asterinas/tree/a9ca5325ff0bc0c421b1f3d7e312c03b73c85041)
  returned 33 with the PID 1 marker and 65 without `/init` or a marker,
  on both the mixed baseline and the candidate. This qualifies this exact
  opt-in runtime link only: stock LLVM-built core and alloc remain. Full
  Forge-built sysroot, defaults, and native KVM are unchanged.
- **Paired native core/alloc witness passed:** The [exact OSDK capture and
  link replay](https://github.com/laputa-systems/asterinas/tree/202aa445caa5773c387fe959fb362275c5340dc9)
  rebuilt `core` and `alloc` with Forge, binding alloc to Forge's core
  metadata; only matching `compiler_builtins` metadata was used at compile
  time. Two cold pairs reproduced both archives and the executable. It
  exercised IPv4 parsing in native core and heap-backed UTF-8 repair in
  native alloc, with the reviewed Forge memory provider and no LLVM object
  inputs. The separate LLVM control agreed and wrong-core, missing-provider
  and competing-runtime controls were rejected. Next rebuild dependent
  OSDK guest crates against the paired metadata and qualify the real guest
  link. The [guest preflight](https://github.com/laputa-systems/asterinas/commit/b1caebcd964cee7271e49c7234357bf2cc91908a)
  verified normal Rustc linking with a code-free metadata carrier and proved
  a real dependency must rebuild against the changed core identity. Keep a
  clean target dependency tree and explicitly audit the native providers.
  The same-input x86-64 OSDK guest then rebuilt all 131 target Rustc
  invocations with Forge against native core and alloc. Its full link had
  136 audited inputs and no stock executable LLVM objects or LLVM
  bitcode; the code-free compiler-builtins carrier contributed no sections.
  The two reviewed Forge runtime objects supplied all five memory and four
  i128 entry points, including [`__umodti3`](https://github.com/laputa-systems/forge/commit/f01665126781d0a36dd8ac7bc6adf66273e55b06).
  The [review runner and boot receipt](https://github.com/laputa-systems/asterinas/blob/995bde3eddf13d2e16f2a2d9b0dbf41f44a67c0c/docs/forge-pvh-native-pair-opt0.md)
  uses an explicitly distinct host backend build while retaining the
  verified guest input pins. The [offline replay](https://github.com/laputa-systems/asterinas/tree/f4fa43da459f4c2cb4d7fbbff5cf786edbb049b7)
  independently reproduced both kernel ELFs byte-for-byte.
  A fresh Cloud workspace restored that proof and passed all four TCG
  controls again. The [source-only OSDK bootstrap](https://github.com/laputa-systems/asterinas/tree/238ae82beb8edca4a51998e1892aa83ecbd8cf6a)
  also rebuilt the historical host tool, both initramfs files, three
  generated configuration hashes and three captured Rustc argv hashes
  byte-for-byte. This does not itself source-rebuild the historical mixed
  kernel or establish a hosted CI lane. The [opt-in qualification review](https://github.com/laputa-systems/asterinas/blob/250b2cae43977836faf2e4cf83702f22e74787ca/docs/forge-pvh-qualification.md)
  collects the verified bootstrap, narrow native-pair replay and released XSH
  test, with their different input requirements. The normalized ELF SHA-256 is
  `33ea85a42856e90bc50b47458aa933222a4944aceff1e33fbd462ac97086db9b`.
  In pinned QEMU 11.0.5 TCG, both candidate and control reached PID 1
  (exit 33) and rejected the same initramfs without `/init` (exit 65,
  no marker). This qualifies the exact opt-in guest, not general kernel
  support, native KVM, release, or a default change.
  The complete native compiler-builtins archive remains separate.

Run three lanes independently: restricted software-float lowering in Forge,
paired ABI and fail-closed fixtures, and the OSDK/PVH link-and-boot setup. The
integrator lands only matched evidence and owns the no-fallback whole-guest
rerun. A mixed build and a QEMU TCG boot do not replace Firecracker qualification.

| ID | Slice | Acceptance |
| --- | --- | --- |
| FG-1 | Match the compiler ABI and prove the real freestanding targets | Pin Forge source, host artifact/digest and exact `rustc -vV`. With LLVM fallback prohibited, compare minimal x86-64 `no_std` codegen against the same rustc with LLVM; include Asterinas's target flags, atomics, inline/global assembly, linker script and PVH note. Check the kernel target's no-red-zone and no-vector-register requirements. Report arm64 soft-float separately; no Mac requirement for x86 preflight. |
| FG-2 | Build and boot the actual x86-64 PVH kernel with an opt-in Forge backend | Scope the backend to OSDK's kernel/boot builds; track host helpers, build scripts and proc macros separately. Keep the existing linker, ELF conversion, initramfs and profile unchanged. Use isolated target/cache directories, prove there was no silent guest-code fallback, inspect PVH ELF and boot markers, and replay focused kernel and musl userspace checks against LLVM on the same inputs. Reduce divergences into reusable Forge tests. |
| FG-3 | Promote development/test builds after qualification | Match the default production-shaped kernel build and report clean/warm build time, binary size and a bounded runtime comparison. Keep explicit LLVM rollback, LLVM coverage and shipped artifacts; any default/CI change has a separate review and must respect O3. Distinguish unsupported targets from tested targets. |

Do not infer kernel or boot support from a hosted musl program. Keep Forge's
store distinct from LLVM/Kache, and carry separate receipts for the two
backends. Source review or a green host test is not an accepted kernel boot.

### Crabc-linked XSH guest qualification

The [exact Crabc-linked XSH replay](https://github.com/laputa-systems/asterinas/blob/c798aeed70a56b3a32ad049fcc2b383c0f0cbf9a/docs/forge-pvh-xsh-consumer.md#exact-crabc-linked-xsh)
passed all nine Cloud QEMU TCG cases. Byte-identical static XSH
`cea5da89…` ran as PID 1 and passed startup and SQLite on the LLVM
reference `3bf4b7d9…`, recovered mixed control `34e18c3d…`, and newer
native Forge core/alloc candidate `33ea85a4…`. Each kernel also rejected
the same missing-init fixture. The newer audited candidate qualifies an
explicit alternate pair, not the original runtime-only kernel `6b08c685…`.

Continue the [joint guest sequence](https://github.com/joshuarli/crabc/blob/main/docs/roadmap.md#joint-guest-qualification)
in parallel with full Forge sysroot qualification. The same-codegen musl
comparison remains the fixed-kernel runtime control. Expand only to named
XSH needs through the relevant LC gates, beginning with process lifecycle
and filesystem behavior. The [first XSH process and filesystem witness](https://github.com/laputa-systems/asterinas/blob/33e4b115ed8d559781b3253581250d080bca27aa/docs/forge-pvh-xsh-step4.md#matching-musl-control)
matched the exact Crabc and same-codegen musl builds on all three kernels:
spawn/reap, binary stdin through EOF, and temporary file
create/read/rename/unlink, with deliberate wrong-status negatives (12 cases).
[Disk-backed restart witness](https://github.com/laputa-systems/asterinas/blob/d0c80727436ae1c443d93b4b0178bd9c643ef7db/docs/forge-pvh-xsh-ext2.md):
both LLVM and native Forge guests wrote, unmounted, and powered off cleanly;
fresh VMs recovered the exact bytes. Both returned EIO unmounting the
read-only virtio disk. The [traced LLVM replay](https://github.com/laputa-systems/asterinas/blob/be2645f1acc5bd844e18285a2ac0750e395c8e6b/docs/forge-pvh-xsh-ext2.md#independent-llvm-control-readonly-atime-writeback)
identified a rejected inode-table WRITE due to atime. The
[scoped ext2 fix](https://github.com/laputa-systems/asterinas/blob/93d8ae00f454af95a293dcd8c46ef91365d363d3/docs/ext2-readonly-atime-verification.md)
passes buffered read, read-only unmount, blank-disk rejection, and writable
readback/fsck in paired LLVM TCG. It remains in review; native Forge/KVM
and crash durability are separate.
Crabc stays in guest userspace. No default,
allocator, KVM, or release gate changes.

For the [P0 Crabc runtime slice](https://github.com/joshuarli/crabc/blob/main/docs/roadmap.md#consumer-owned-static-runtime-p0), use the existing guest runner and exact same userspace bytes when varying the kernel. Add named clock/timer and inherited/recycled descriptor checks beside the existing PID 1, process and filesystem rows; attribute Linux/Asterinas divergences to the relevant ABI before changing either side. No new devices, KVM prerequisite, Forge archive gate, kernel libc or default change.

### Laputa agent workload and fast kernel handoff

Use the [Laputa preview-to-promotion loop](https://github.com/laputa-systems/laputa/blob/master/docs/roadmap.md#agent-first-preview-and-promotion) as a named
consumer of the existing lifecycle and confinement lanes, not a new kernel
subsystem. Run a disposable XSH service under churn, cancel it and check that
children are reaped (LC-26); then show enforced resource limits and isolation
as the relevant LC-39–LC-46 capabilities land. Keep the outer VM boundary
during prototyping and record only kernel gaps demonstrated by this workload.
Laputa owns activation and the host owns boot recovery.

Once the host-driven direct-kernel reboot and rollback are repeatable, the
fork can prototype Linux-compatible `kexec_file_load` and `KEXEC` reboot on
one VM profile. Start with authorized, signed inputs and ordinary handoff,
not legacy unrestricted image loading, crash kernels, or process preservation.
Require matching next-generation identity and health, rejection of unauthorized
or invalid inputs, and host recovery when the replacement kernel fails to
boot. Compare request-to-healthy and request-to-SSH-reconnect with the
host-driven baseline before adopting it. Keep cold boot and independent host
rollback available; this does not change current kernel gates or priorities.

## Charter

- Decide and keep going. Record a decision only when a later slice depends on it, by editing **Decisions** in place.
- Within the execution grant in [Execution boundary](#execution-boundary-and-non-goals), proceed without waiting for approval. This roadmap does not provide missing permission. Park an item that needs authority outside the grant.
- Park an item when it requires an irreversible action, an external action outside its execution grant, or a verification loop that cannot check the result.
- Fix egregious problems met on the way, in their own commit, to these thresholds: a panic, hang, or memory-safety fault reachable from an unprivileged guest program; a syscall in code you touch that reports success for an effect it does not perform (security, resource, lifecycle, or durability); a single existing test whose run exceeds 10x its Linux-reference time and 60 s under the same backend; a host harness command that takes over 2 s before its first guest boot. Record anything else as a one-line **Later** entry and leave it.
- Parity before optimization. Product-performance numbers are measured and logged, never gating, until the PF items.
- Parallel lanes for the disjoint sets named in **Sequence**, serial otherwise, each in a worktree at `.work/wt/<lane>`, never `/tmp`, following the `orchestrate` skill's worktree lifecycle. Run the `orchestrate` parent steering checkpoint after each accepted slice, on resume, and when a slice fails twice.
- Every commit is a Conventional Commit with the workstream as its scope (`qual`, `storage`, `process`, `vfs`, `mm`, `cgroup`, `net`, `security`, `device`, `arch`, `perf`). The item ID belongs in the body. Code comments never cite the roadmap.
- A failing item gets its cause established (`root-cause`) before any retry. Three attempts per slice, then park it on its branch with the cause and a retry condition in **Status**. A shared environment blocker has one owner: the parent.
- Slices that change storage transaction logic, permission boundaries, shared lifetime or locking, or harness expectations (selectors, normalizers, validators, deadlines, dispositions) get an independent `review` lane before integration.
- Never improve a result by deleting tests, accepting empty runs, weakening assertions, broadening allowed outcomes, raising deadlines after a failure, disabling application security, changing oracle settings, or moving a case out of a selection. Setup failures are fixed as setup; kernel failures in the kernel.

## Sequence

An item is accepted when its acceptance command exits 0 on the integrated tree, the narrowest affected suite is green, and (for kernel changes) `make test` and the PVH build stay green. Milestone runs (G0–G6 and G2X) also rerun every previously qualified profile.

`run.py` is `python3 test/qualification/run.py`, created in LC-02. `D` is the dev-container prefix `docker run --rm --privileged -v "$PWD":/root/asterinas -w /root/asterinas "asterinas/dev:$(cat DOCKER_IMAGE_VERSION)"`. An ordinary `run.py run` requires an explicit `--candidate asterinas` or `--baseline`; `--controls` and self-comparison name their candidate explicitly. No command in this roadmap may leave the candidate implicit.

**Ownership sets.** Items in different sets run in parallel by default; items in the same set run serially in the order listed. Shared files have one writer, the integrating parent, who applies other items' edits to them at integration: `Cargo.toml`, `Cargo.lock`, every `Cargo.toml` `[dependencies]` block, `kernel/core/src/syscall/arch/*.rs`, `kernel/core/src/syscall/mod.rs`, `kernel/core/src/fs/fs_impls/mod.rs`, `test/initramfs/nix/default.nix`, `test/initramfs/src/regression/Makefile`, `test/qualification/profiles/**`, `test/qualification/inputs.lock.json`, `test/qualification/probe/probe.c`, `test/qualification/qualcore/lock.py`, and the dispatcher in `test/qualification/run.py`. LC-10 block sysfs work in `kernel/core/src/device/registry/block.rs` is coordinated with the `DEV` owner; LC-09 file-description error state in `kernel/core/src/fs/file/` is coordinated with the `VF` owner. `kernel/core/src/fs/fs_impls/ext2/test_utils.rs` has exactly one writer, LC-11 in the `Q` set; the `PC` lane routes changes to it through the integrating parent rather than editing it.

| Set | Owns |
| --- | --- |
| `Q` harness | `test/qualification/` except `contracts/<area>/`, `fixtures/<area>/`, `linux/`, `inventory/`; `test/initramfs/nix/qualification.nix`; `tools/firecracker_args.sh` |
| `L` reference | `test/qualification/linux/` |
| `I` inventory | `test/qualification/inventory/` |
| `BLK` block | `kernel/core/comps/block/`, `kernel/core/comps/virtio/src/device/block/` |
| `PC` page cache | `kernel/core/src/vm/page_cache/`, `kernel/core/src/fs/vfs/`, `kernel/core/src/syscall/{fsync,sync*,msync}.rs`, `kernel/core/src/fs/fs_impls/ext2/` |
| `PR` process | `kernel/core/src/process/` (except `namespace/`, `credentials/`), `kernel/core/src/syscall/` process, futex, signal, epoll, poll, eventfd, timerfd, signalfd, pipe files, `kernel/core/src/fs/pipe/` |
| `MM` memory | `kernel/core/src/vm/` except `page_cache/`, `kernel/core/src/syscall/{mmap,munmap,mprotect,mremap,madvise,memfd_create}.rs` and new mapping syscalls |
| `VF` vfs ABI | `kernel/core/src/fs/{file,utils}/`, `kernel/core/src/fs/fs_impls/{tmpfs,ramfs,overlayfs}/`, `kernel/core/src/syscall/` path, mount, lock, inotify, stat files |
| `CG` cgroup/sched | `kernel/core/src/fs/fs_impls/cgroupfs/`, `kernel/core/src/sched/` |
| `NET` network | `kernel/core/src/net/`, `kernel/core/comps/network/`, `kernel/libs/aster-bigtcp/`, `kernel/core/src/syscall/` socket files |
| `TM` time and devices | `kernel/core/src/time/`, `kernel/core/comps/time/`, `kernel/core/src/vdso.rs`, `kernel/core/src/device/{mem,misc}/` |
| `SEC` security | `kernel/core/src/security/`, `kernel/core/src/process/{credentials,namespace}/`, new `landlock_*` and `seccomp` syscall files |
| `DEV` devices | `kernel/core/src/device/{evdev,pty,tty,model.rs,registry}/`, `kernel/core/comps/{input,framebuffer,device}/`, `kernel/comps/`, `kernel/core/src/fs/fs_impls/{sysfs,devtmpfs,procfs}/` |
| `ARCH` aarch64 | `ostd/src/arch/arm/`, `kernel/core/src/arch/arm*`, aarch64 boot glue |
| `XF` XFS | `kernel/libs/aster-xfs/`, `kernel/core/src/fs/fs_impls/xfs/`, `test/qualification/{contracts,fixtures}/xfs/`, `test/qualification/adapter/xfsprogs.nix` |

Each kernel item also owns `test/qualification/contracts/<area>/` and `test/initramfs/src/regression/<area>/` for its area.

**Phase 0, ground**

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-01 | Green the loop: fix every regression-initramfs build error, then time `make ktest`, `make lint`, and one full regression run and record them and the red regression cases in **Baseline** | `Q` + `test/initramfs/src/regression/` sources that fail to build | — | `D make initramfs ENABLE_REGRESSION_TEST=true` exits 0; then `D make run_kernel AUTO_TEST=regression ENABLE_KVM=0` runs to completion (pass or a recorded red list). Existing make targets boot QEMU TCG inside the container; only `run.py` boots on the host. |

**Phase 1, harness (G0, G1)**

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-02 | Runner core: case manifest, run-bound result protocol, dispositions, accounting, supervisor, evidence bundle | `Q` | LC-01 | `run.py selftest` exits 0 with every H1 control in [Qualification rules](#qualification-rules) detected |
| LC-03 | Reference Linux v6.18.y built from source with a checked-in config | `L` | LC-01 | `D make -C test/qualification/linux` produces `bzImage` whose hash matches the committed expected hash on a second clean build |
| LC-04 | Inventory: dispatch entries, SCML, stubs, unsupported-success paths, blocklists, `__asterinas__` branches | `I` | LC-01 | `run.py inventory --check` regenerates the inventory and every dispatch entry and blocklisted case has a status and source |
| LC-05 | Input lock, host QEMU adapter, probe payload, Linux-to-Linux self-comparison | `Q` | LC-02, LC-03, LC-04 | `run.py lock --verify && run.py run --profile selfcheck --candidate linux && run.py run --profile selfcheck --controls` → **G0** |
| LC-06 | Disk and network adapter: generated scratch disks with serial identity, `cache=writeback`, `blkdebug`, `blklogwrites`, isolated network, verified teardown | `Q` | LC-05 | `run.py run --profile adapter --controls` (wrong disk, failed mount, missing device, guest hang, orphaned VM all detected) |
| LC-07 | Ext2 pilot corpus; capture the paired failing baseline | `Q`, `contracts/ext2/` | LC-06 | `run.py run --profile pilot-ext2 --baseline` completes with every case holding a terminal disposition and zero `HARNESS_ERROR` |
| LC-08 | FD/readiness pilot: eventfd, epoll, pipe and FD lifetime | `contracts/fd/` | LC-05 | `run.py run --profile pilot-fd --candidate asterinas` all required PASS, and `run.py run --profile pilot-fd --controls` detects a deliberate readiness defect |
| LC-09 | Retain asynchronous writeback errors; per-open-file error observation in fsync/fdatasync/msync/syncfs | `PC` | LC-07 | `run.py run --profile s0-errors --candidate asterinas` (blkdebug EIO on writeback, two descriptors, repeated errors) |
| LC-10 | Block requests: split oversize BIOs, backpressure, partial I/O, failed flush, `queue/write_cache` sysfs on both kernels | `BLK` | LC-07 | `run.py run --profile s0-block --candidate asterinas` |
| LC-11 | Persistence model and corrective cut controls. Admit verified backend outcomes and validate recovered bytes and namespace for acknowledged fsync, with an omitted-sync negative control. | `Q`, `fixtures/storage/`, `kernel/core/src/fs/fs_impls/ext2/test_utils.rs` | LC-06 | `run.py selftest` and `run.py run --profile s0-persistence --controls` |
| LC-11A | Reject policy, backend, selection and copied-input substitutions. Validate read-only storage logs and require trusted backend results before inspecting crash images. | `Q` | LC-06 | `run.py selftest` |
| LC-11B | Cut both persistence runs after the dedicated acknowledgment and reconstruct from the flush-delimited log. Check the recovered file's bytes and namespace with the pinned verifier. | `Q` | LC-11A | `run.py run --profile s0-persistence --controls` |
| LC-12 | Fix the ext2 pilot failures from LC-07 | `PC` | LC-09, LC-10, LC-11 | `run.py run --profile pilot-ext2 --candidate asterinas` all required PASS on both kernels with `e2fsck -fn` clean → **G1** with LC-08–LC-11 |
| LC-13 | Corpus integration: native-report parsers for gtest, TAP/KTAP, Kirk JSON, xfstests; wrapper audit; regression registry and compatibility report generation | `Q` | LC-07, LC-08 | `run.py run --profile corpus-smoke --controls` (empty gtest filter, zero-execution run, all-skip, missing subtest detected for each suite) |

**Phase 2, parity: XFS (G2X), primary storage priority.**
The `XF` track owns shared storage harness/reference priority.
Use the existing runner, device manifests, crash reconstruction, native-suite parsers and independent readback.
Reuse the native suite runner and per-case assertions. Derive ordering guarantees from the actual device.
The [consumer contract](xfs-worktrees.md) binds the released git-build workload to real XFS semantics.
New writer, reflink, suite, aggregate and worktree profiles below are deliverables, not existing runnable commands.
Current XFS profiles cover policy, reads, recovery and refusal only.
Split each large row into bounded reviewed sub-slices under D3; keep the full exit contract.

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| XF-00 | Reconstruct the accepted XFS baseline and freeze the consumer, format and device requirements | `Q`, `XF`, `L` | Accepted `ae7a06366b244`, LC-05/06 | Rebuild/verify the original locked inputs and replay `xfs-policy`, `xfs-read`, `xfs-recovery`; record fresh outputs. Freeze git-build source/archive hashes, Linux reference, XFS recipe and declared backend; preserve old receipts. Begin XF-14 device-contract diagnosis alongside XF-05. |
| XF-01 | `xfs-v5-v1` fixtures: pinned xfsprogs, explicit mkfs recipe and inspected features, clean/multi-AG/fragmented/sparse/nearly-full/malformed and Linux-produced dirty images; retain required reflink and the declared rmapbt fixture feature | `XF` fixtures, `L` | LC-05, LC-06 | `run.py fixtures --build xfs --check` reproduces hashes/features and pinned `xfs_repair -n` verifies clean inputs. Reference config changes have their own before/after evidence. Metadata directories remain disabled by the declared recipe. |
| XF-02 | Format policy: superblock, AG headers, CRC32C, v3 inodes and enabled feature semantics; refuse unsupported writes and corruption explicitly | `XF` | XF-01 | `D cargo test -p aster-xfs` and `run.py run --profile xfs-policy --candidate asterinas`; no cleared feature bits or successful no-op admission |
| XF-03 | Read-only interoperability across local/extent/btree forks, holes/unwritten/shared extents, all declared directory/xattr forms, symlinks and ACLs; bounded corruption handling | `XF` | XF-02 | `run.py run --profile xfs-read --candidate asterinas`, malformed-input tests and retained write-refusal checks. Preserve the accepted cached-data/unwritten-extent SEEK_DATA behavior. Read/recovery evidence is not a writable-filesystem claim. |
| XF-04 | Recovery: checksummed records, head/tail/wrap, inode/buffer and deferred intent/done items enabled by the recipe; idempotent replay and interruption | `XF` | XF-03, LC-09, LC-10, LC-11 | `run.py run --profile xfs-recovery --candidate asterinas`; independent Linux recovery and `xfs_repair -n` on separate clones; refuse log forms not yet implemented instead of discarding them |
| XF-05A | Experimental XFS writer for journaled chmod, with synchronous checkpointing | `XF`, `BLK` coordination | XF-04 | `run.py run --profile xfs-journal --candidate asterinas` narrows XF-05 transaction and recovery acceptance to durable chmod, sticky flush failure, clean cross-kernel reopen, and replay of one emitted inode record at completed-flush cuts. Use a separately locked kernel with `xfs_rw_experimental`; default XFS remains read-only. |
| XF-05 | Full transaction writer: reservations, ordered publication, checksummed log, commit/checkpoint/tail push, wrap/backpressure, cancellation and sticky I/O shutdown; recovery for every emitted log form | `XF`, `BLK` coordination | XF-05A | Extend and pass `run.py run --profile xfs-journal --candidate asterinas` for the full transaction writer, including write and flush failures and interrupted publication and recovery for every emitted log form. |
| XF-06 | Allocation: free-space/inode btrees, sparse chunks, finobt/rmapbt/refcountbt, extent changes, truncate/zeroing/fallocate/unwritten conversion and writes to Linux-created shared extents | `XF`, `PC` coordination | XF-05 | `run.py run --profile xfs-alloc --candidate asterinas`; correct reference counts/reverse maps, CoW data preservation, bounded work and allocation rollback with Linux readback |
| XF-06A | Synchronous appends, hole fills and overwrites with allocation from single-leaf free-space and reverse-map B-trees | `XF`, `PC` coordination | XF-14B | `run.py run --profile xfs-alloc --candidate asterinas`: paired writes with Linux readback, ENOSPC, and every flush-delimited state of an append, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each result |
| XF-06B | Synchronous truncate that frees blocks into single-leaf free-space and reverse-map B-trees | `XF`, `PC` coordination | XF-06A | `run.py run --profile xfs-alloc --candidate asterinas`: paired truncates with Linux readback, a mapped file that shrinks, and every flush-delimited state of a truncate with two transactions, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each result |
| XF-06C | Free-space and reverse-map B-trees of several levels, and transactions of several log records | `XF`, `PC` coordination | XF-06B | `run.py run --profile xfs-alloc --candidate asterinas`: paired writes and truncates of 256 files that split and join tree blocks, with Linux readback, and every flush-delimited state of a two-record transaction on a Linux-made two-level volume, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each result |
| XF-06D | Synchronous `fallocate` with unwritten extents, and writes that convert them | `XF`, `PC` coordination | XF-06C | `run.py run --profile xfs-alloc --candidate asterinas`: paired preallocations and writes into them with Linux readback, and every flush-delimited state of a write that splits an unwritten extent, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each result |
| XF-06E | Files whose extents need a B-tree, for synchronous writes, `truncate` and `fallocate` | `XF`, `PC` coordination | XF-06D | `run.py run --profile xfs-alloc --candidate asterinas`: a file whose extents move to a two-leaf tree, back into the inode and to a tree again, paired with Linux and read back by it, and every flush-delimited state of a write that moves the extents to a tree, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each result |
| XF-06F | Synchronous `fallocate` that punches holes and zeroes ranges | `XF`, `PC` coordination | XF-06E | `run.py run --profile xfs-alloc --candidate asterinas`: paired holes and zeroed ranges in a mapped file with Linux readback, and every flush-delimited state of a punch that splits an extent, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-06G | Synchronous writes, `truncate` and `fallocate` on blocks that several files share | `XF`, `PC` coordination | XF-06F | `run.py run --profile xfs-alloc --candidate asterinas`: paired changes of files with two and three owners of a block, and the release of 800 shared extents, with Linux readback, and every flush-delimited state of a write to shared blocks, with a sample of its torn states, recovered by both kernels; the other owners keep their contents and `xfs_repair -n` accepts each volume |
| XF-07 | Ordinary filesystem behavior: create, symlinks, required special nodes, hard links, rename flags and directory transitions; journaled mode/owner/group/timestamp mutation | `XF`, `VF` coordination | XF-06 | `run.py run --profile xfs-dir --candidate asterinas`; paired ordinary metadata/permission cases, remount and Linux readback; no unconditional EROFS or success-only setters on supported writable operations |
| XF-07A | Synchronous changes of owner, group and timestamps | `XF`, `VF` coordination | XF-06G | `run.py run --profile xfs-journal --candidate asterinas`: a set-user-ID file that gets a new owner, group and times before 1970 and after 2038, paired with Linux and read back by it; `xfs_repair -n` accepts each volume |
| XF-07B | Synchronous creation of regular files in directories that their inode holds, from existing free inodes | `XF`, `VF` coordination | XF-07A | `run.py run --profile xfs-dir --candidate asterinas`: files created in two directories, paired with Linux and read back by it, and every flush-delimited state of a creation, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-07C | New inode chunks, and directories that grow from their inode to blocks with one index block | `XF`, `VF` coordination | XF-07B | `run.py run --profile xfs-dir --candidate asterinas`: 300 more files in one directory, paired with Linux and read back by it, and every flush-delimited state of a creation that moves a directory to a block, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-07D | Synchronous creation of directories, symbolic links, FIFOs, sockets and device nodes | `XF`, `VF` coordination | XF-07C | `run.py run --profile xfs-dir --candidate asterinas`: each kind in a new directory, paired with Linux and read back by it, and every flush-delimited state of the creation of a symbolic link with its own block, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-07E | Synchronous `unlink` and `rmdir`, files that stay open after their removal, and their recovery | `XF`, `VF` coordination | XF-07D | `run.py run --profile xfs-dir --candidate asterinas`: each kind of file, open files and two large directories removed, paired with Linux and read back by it, and every flush-delimited state of a removal, with a sample of its torn states, recovered by both kernels; `run.py run --profile xfs-recovery --candidate asterinas`: a Linux volume with a deleted open file; `xfs_repair -n` accepts each volume |
| XF-07F | Synchronous `link` and `rename`, with replaced files that stay open | `XF`, `VF` coordination | XF-07E | `run.py run --profile xfs-dir --candidate asterinas`: hard links, renames within and between directories, over an open file and an empty directory, and of directories with blocks, paired with Linux and read back by it, and every flush-delimited state of a replacing rename, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-07G | Directories with a tree of index blocks | `XF`, `VF` coordination | XF-07F | `run.py run --profile xfs-dir --candidate asterinas`: 600 files created in one directory, and 100 of 1,600 removed from one that Linux made, paired with Linux and read back by it; `cargo test -p aster-xfs`: sampled crash states of a directory that grows to 1,300 names and of Linux's 1,600 names that shrink back into the inode; `xfs_repair -n` accepts each volume |
| XF-08 | Lifetime: AGI unlinked buckets, open-unlink/final-close, last shared-reference freeing, interrupted truncate and recovery of unlinked inodes/CoW staging | `XF` | XF-07 | `run.py run --profile xfs-orphan --candidate asterinas`; repeated recovery and cleanup leave correct contents, allocation and namespace on both kernels |
| XF-09 | Xattrs, ACLs, file capabilities, metadata/data ENOSPC, short writes, copy faults, buffered/mmap/direct-I/O coherence and error propagation | `XF`, `PC`, `VF` coordination | XF-08; applicable LC-09/10/28/29 contracts | `run.py run --profile xfs-ops --candidate asterinas`, independent Linux readback and `xfs_repair -n` without repair |
| XF-09A | Synchronous changes of extended attributes and access lists in the inode | `XF` | XF-07G | `run.py run --profile xfs-ops --candidate asterinas`: attributes of a file, the root directory, a symbolic link and a FIFO, inherited access lists, and capabilities that a write or a new owner clears, paired with Linux and read back by it, and every flush-delimited state of the first attribute of a directory, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-12 | Real whole-file FICLONE and FIEMAP: safe generic dispatch to XFS, shared mapping/refcount installation and truthful physical-sharing evidence | `XF`, `VF`, `PC` coordination | XF-06, XF-07, XF-08; applicable XF-09 coherence proof at exit | `run.py run --profile xfs-reflink --candidate asterinas`; equal bytes, distinct inode identity, shared extents, subsequent write/truncate/unlink isolation, mmap/direct-I/O coherence, failure rollback and CoW recovery. Byte copies and hardlinks cannot pass the sharing gate. |
| XF-12A | Synchronous whole-file `FICLONE` | `XF`, `VF` coordination | XF-06G, XF-09A | `run.py run --profile xfs-reflink --candidate asterinas`: refusals, times, capabilities, holes, mapped pages, isolation after later changes, and a clone of 1,600 extents that takes few new blocks and outlives its source, paired with Linux and read back by it, and every flush-delimited state of a clone that replaces two runs of blocks, with a sample of its torn states, recovered by both kernels; `xfs_repair -n` accepts each volume |
| XF-12B | FIEMAP for XFS | `XF`, `VF` coordination | XF-12A | `run.py run --profile xfs-reflink --candidate asterinas`: the extents of a cloned file and its source before and after a write, holes, unwritten blocks, partial maps and refusals, paired with Linux |
| XF-10 | Native xfstests and pjdfstest on XFS with frozen per-case applicability; import reusable LC-24 runner/parser/selection machinery from `fix/lc24-native-outcomes` | `XF`, `Q`, conformance wrappers | XF-09, XF-12, LC-13 | `run.py run --profile xfs-suites --candidate asterinas`; all selected cases/assertions execute and pass, including selected XFS reflink/CoW cases. Preserve the separate historical ext4 denominator and failures. |
| XF-13 | Released git-build CoW worktrees on one guest-local XFS mount, with stock checkout as semantic control | `Q`, `XF` consumer fixtures | XF-09, XF-10, XF-12 | `run.py run --profile xfs-worktrees --candidate asterinas` runs the pinned packaged Git and its native parity corpus; verified clone telemetry, FIEMAP, exact files/metadata, donor races, fallback, edit isolation and repeated create/remove all pass. Report allocation and wall time after correctness; no TCG performance claim. |
| XF-11 | Durable XFS application storage and cross-mount/recovery with Linux; SQLite rollback/WAL, atomic publish, rename/open-unlink, concurrent writers, mmap/truncate/full volume, and the worktree corpus under declared crash cuts | `XF`, `Q` | XF-10, XF-12, XF-13, LC-11 | Implement `storage-xfs`; normal paired run and `--controls` both pass → **G2X**. Independent readback/`xfs_repair -n`, omitted-sync sensitivity and no lost acknowledged durability are required before removing the XFS experimental write gate. |
| XF-14 | Bridge XFS publication/recovery to the actual virtio/VZ block contract | `BLK`, `XF`, `ARCH` coordination | XF-04; actual VZ execution also needs CC-13 platform work | Publish the atomicity/ordering/flush/failure model, then qualify recovery and writer cases on that backend. Current atomic-NVMe receipts stay scoped. Never assert unsupported atomic writes or infer power-loss safety from Cached+Fsync. Required before an XFS ctrs/VZ promotion, not before independent NVMe development. |
| XF-14A | Match Linux for either single-sector tear of the first transaction on a fresh mkfs log, then implement CRC-verified log head walk-back, LSN-idempotent replay without an atomic recovery checkpoint, and an unmount record written at unmount after a flush | `XF` | XF-05A | First pass `run.py run --profile xfs-torn-first-record --candidate asterinas`. Also pass `D cargo test -p aster-xfs` torn-head and re-replay cases, `xfs-recovery`, and `xfs-journal`; recovery no longer needs a declared multi-sector atomic write. |
| XF-14B | Virtio crash model: cut enumeration that includes torn-sector subsets of unflushed writes, then the recovery and writer cases on virtio | `Q`, `XF`, `BLK` | XF-14A | `run.py run --profile xfs-recovery --candidate asterinas` and `xfs-journal` on the virtio adapter with torn-sector cuts, independent Linux recovery and `xfs_repair -n` |
| XF-15 | Replace ext2 bootstrap and fixtures, then remove ext2 support | `XF`, `Q`, Laputa integration | G2X, XF-14A/B | Boot the XFS root, run the full native XSH corpus and all ten paired recovery rounds, install, update, roll back and recover. Verify no required image, harness or runtime depends on ext2. |

XF-12 can start as soon as its dependencies exist; reflink is a required consumer milestone, not optional later optimization.
XF-14A/B design, fixtures and device-model review proceed alongside the transaction writer without a second writer on XF files. Keep the existing XF-14A/B acceptance order.
XF-11 closes the declared filesystem/device matrix only; CC-06X and the VZ gates separately close ctrs integration.

**Phase 2, parity: services (G3).** Prioritize LC-26–LC-32 after G1 in parallel with `XF`; integrated LC-38 storage qualification still uses G2X.

Reuse paired Linux, Asterinas and Reactor behavioral fixtures where applicable.
Add pinned Laputa/XSH process churn to the services exit, including fork/exec and
reaping, readiness/FD lifetime, shared mappings and pressure. Measure futex
wakeups, context switches, page faults/COW, address-space switches and Unix IPC
early as diagnostics only. Do not gate or claim improvements before PF-1/PF-2.

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-26 | Process lifecycle: clone/clone3/fork/vfork/exec/wait, thread-group exit, PID 1 and reparenting, process groups and sessions, pidfds, CLOEXEC, struct-size and flag validation | `PR` | LC-13 | `run.py run --profile c0-lifecycle --candidate asterinas` |
| LC-27 | Futexes (shared, private, robust, requeue), signals and restart, poll/select/epoll modes, eventfd/signalfd/timerfd, pipes, SCM_RIGHTS; glibc and musl lanes | `PR` | LC-26 | `run.py run --profile c0-sync --candidate asterinas` plus the pinned multithreaded workloads in `c0-apps` |
| LC-28 | Mappings: anonymous/file/shared/private, COW, mprotect, MAP_FIXED_NOREPLACE, EOF SIGBUS, memfd seals, copy-user faults; `mincore`, bounded `mlock`, `membarrier` | `MM` | LC-27, LC-09 | `run.py run --profile c1-mm --candidate asterinas` |
| LC-29 | Paths and mounts: openat2, O_PATH, O_TMPFILE, symlinks, bind mounts, statx, getdents, mount namespaces, the existing modern mount API | `VF` | LC-26 | `run.py run --profile c2-vfs --candidate asterinas` on ext2 (XFS rerun after XF-09) |
| LC-30 | POSIX, OFD and flock locks under fork/dup/close/exec/interrupt; inotify lifetime, rename pairs, overflow, unlink/unmount | `VF` | LC-29 | `run.py run --profile c2-locks-notify --candidate asterinas` |
| LC-31 | Clean-page reclaim, bounded dirty writeback and throttling, allocation-failure propagation, non-contiguous pipe and buffer growth | `MM`, `PC` | LC-28, LC-12 | `run.py run --profile m0-reclaim --candidate asterinas` |
| LC-32 | Explicit OOM policy; leak audit of caches, epoll, sockets, dentries, tasks, pages; responsive supervisor under exhaustion | `MM` | LC-31 | `run.py run --profile m0-oom --candidate asterinas` |
| LC-33 | TCP and UDP semantics: connect, shutdown, reset, half-close, retransmission, backpressure, buffer limits, truncation, error queues, `recvmmsg` | `NET` | LC-27 | `run.py run --profile n0-inet --candidate asterinas` |
| LC-34 | Unix stream, datagram, seqpacket; ancillary data, credentials, SCM_RIGHTS lifetime and FD limits | `NET` | LC-33 | `run.py run --profile n0-unix --candidate asterinas` |
| LC-35 | Endpoint configuration: IPv4/IPv6 addresses, routes, neighbors, dual-stack, IPv6 discovery and lifetimes, MTU, netlink requests, dumps, notifications, acks | `NET` | LC-34 | `run.py run --profile n1-config --candidate asterinas` |
| LC-36 | Clocks and timers: real/monotonic/boottime, clock adjustment, absolute timers on clock steps, vDSO consistency; console and entropy device lifecycle; QMP pause/resume | `TM` | LC-27 | `run.py run --profile n1-time --candidate asterinas` |
| LC-37 | Diagnostics: devtmpfs/sysfs/uevent ordering and coldplug, `/proc`, `/sys`, `/dev/kmsg`, supported sysctls; unsupported distinguishable from zero | `DEV` | LC-27 | `run.py run --profile d0-diag --candidate asterinas` |
| LC-38 | Services scenario: nginx, curl over TLS, dnsmasq, sqlite3, gcc/make build, chrony, tmux supervisor under SMP, bounded memory, churn and disruption | `Q`, `contracts/services/` | XF-11, LC-30, LC-32, LC-35, LC-36, LC-37 | `run.py run --profile services --candidate asterinas` → **G3** |

**Phase 2, parity: confined services (G4)**

LC-41–LC-46 are a parallel priority. Keep LC-42's filesystem prerequisite,
LC-44's full dependencies and the LC-46 integration gate. Replay the BCTL-84
behavioral fixtures against current Asterinas, Linux and Reactor with the
existing harness. The historical 29/55 and 55/55 are not current results.
Use [the four parked bctl branches](handoff-bctl-branches.md) as source
references and integrate only still-needed fixes. Run the pinned owner-built
Hydrogen with its normal sandbox only once the artifact and host hold clears.
Do not infer isolation from implementation presence or a successful launch.

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-39 | CPU weight and quota enforcement and statistics | `CG` | LC-32 | `run.py run --profile m1-cpu --candidate asterinas` |
| LC-40 | Memory charging (current/high/max/events) with reclaim and OOM, PID limits, single-node cpuset, freezer, kill; migration, rollback, delegation | `CG` | LC-39 | `run.py run --profile m1-mem --candidate asterinas` |
| LC-41 | Credentials: IDs, groups, capabilities, setuid/setgid, file capabilities, `no_new_privs`, exec transitions, ptrace checks, mount permissions, procfs visibility | `SEC` | LC-27 | `run.py run --profile q0-creds --candidate asterinas` |
| LC-42 | Landlock ABI 6 | `SEC` | LC-41, LC-34, XF-09 | `run.py run --profile q0-landlock --candidate asterinas` (kselftest 6.18 Landlock plus adversarial rename/link/mount/FD cases) |
| LC-43 | Seccomp classic BPF: validation, stacking, precedence, TSYNC, inheritance, actions, `SECCOMP_GET_ACTION_AVAIL` | `SEC` | LC-41 | `run.py run --profile q0-seccomp --candidate asterinas` (kselftest 6.18 `seccomp_bpf`) |
| LC-44 | PID and user namespaces: UID/GID maps, scoped capabilities, nested visibility, namespace-init reaping, signals, pidfds | `SEC` | LC-43, LC-40 | `run.py run --profile q1-ns --candidate asterinas` |
| LC-45 | Network namespaces: separated network state, address/route/socket visibility, teardown isolation | `SEC`, `NET` | LC-44, LC-35 | `run.py run --profile q1-netns --candidate asterinas` |
| LC-46 | Confined-services scenario: bubblewrap (user, PID, mount, network namespaces and seccomp) plus Landlock sandboxer over the services workloads | `Q`, `contracts/confined/` | LC-38, LC-42, LC-45 | `run.py run --profile confined-services --candidate asterinas` → **G4** |

**Phase 2, parity: virtual desktop and audio (G5)**

LC-49/50 remain the first graphics gate. Afterwards, admit GEM/PRIME buffer
sharing, dma-buf lifetime, fences/synchronization and then virtio-GPU on a
qualified Linux renderer, one stage at a time. Venus or a macOS shared-buffer
path is a later experiment, not a zero-copy claim. Keep LC-51 audio separate.

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-47 | PTY/TTY: sessions, job control, window changes, hangup, canonical/raw, permissions | `DEV` | LC-37, LC-41 | `run.py run --profile d0-tty --candidate asterinas` |
| LC-48 | Evdev: key/button state, packet boundaries, SYN_DROPPED, nonblocking readiness, grab/revoke, disconnect | `DEV` | LC-47 | `run.py run --profile d0-evdev --candidate asterinas` (QMP-injected input, pinned libevdev cases) |
| LC-49 | DRM: dumb buffers, mapping, DRM master, FD passing, event read/poll, pageflip completion, teardown, denial; atomic modesetting if weston requires it | `DEV` | LC-48, LC-28 | `run.py run --profile d1-drm --candidate asterinas` |
| LC-50 | Desktop scenario: weston (pixman, DRM backend) and weston-terminal with QMP input and screendump pixel checks, compositor death and recovery | `Q`, `contracts/desktop/` | LC-49, LC-32 | `run.py run --profile virtual-desktop --candidate asterinas` → **G5** |
| LC-51 | Virtual audio: virtio-snd, ALSA PCM and control, stream negotiation, buffers, poll/mmap/read/write, timestamps, xruns, device loss | `DEV` | LC-50 | `run.py run --profile virtual-audio --candidate asterinas` (playback validated from the QEMU `wav` audiodev file) |

**Phase 2, parity: arm64 (G6, portability half)**

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-52A | AArch64 core: boot, console, block, entropy, networking and musl process/SMP ABI | `ARCH`, `L` | LC-05, LC-13; no XFS prerequisite | Implement the architecture adapter and qualify the `vm-core` subset against source-built Linux arm64, including pthread/TLS, clone child-TID and futex behavior on at least two vCPUs. Use CC-13A/B for native VZ boot, PCI and device admission including vsock; Linux/QEMU receipts do not qualify VZ. |
| LC-52 | AArch64 storage: `storage-xfs` under `qemu-system-aarch64 -accel hvf` against matched Linux arm64 | `ARCH`, `L` | LC-52A, XF-11; owned Apple Silicon with HVF | `run.py run --arch aarch64 --profile storage-xfs --candidate asterinas`; VZ storage separately needs XF-14 and CC-06Xb |

**Phase 3, hardening**

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-53 | Inherited-contract rerun: every qualified profile together; fix regressions; contract changes written up in the book's compatibility pages and SCML | all, serial | LC-51, LC-52 | `run.py run --profile all --candidate asterinas` |

**Phase 4, optimization**

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| PF-1 | Benchmark profiles: boot, syscall/FD, faults/COW, reclaim, wakeups, block throughput and sync latency, metadata, TCP/UDP, idle; validated output; frozen budgets | `Q`, `test/initramfs/src/benchmark/` | LC-53 | `run.py bench --profile perf-core --trials 5` produces a validated report |
| PF-2 | Optimizations from PF-1's top measured bottlenecks, one item per bottleneck | per bottleneck | PF-1 | `run.py bench` before/after per [Decisions](#decisions) P14 and `run.py run --profile all --candidate asterinas` |

**Phase 5, close**

| ID | Item | Set | Needs | Acceptance |
| --- | --- | --- | --- | --- |
| LC-54 | Close: delete dead paths (superseded wrappers, experimental flags, unused fixtures) with liveness proven by `rg` and a green `run.py run --profile all --candidate asterinas`; run `ultrareview`; fix P1/P2; final report in the closing commit | all | PF-2 | `run.py run --profile all --candidate asterinas && D make lint` |

## Linux compatibility and reliability

### Goal

**State:** active.

Displace Linux for each Laputa product above. Preserve per-subsystem qualification against a pinned Linux reference and the independent upstream suites.

"Port a subsystem" means reproduce the selected observable Linux contract, including failure, concurrency, permission, resource, and persistence behavior. It does not mean adopting Linux's internal architecture or source. A profile is qualified when every required case and assertion executes and passes, its negative controls detect failures, and previously qualified exact case IDs still pass.

Target profiles are manifests in `test/qualification/profiles/` with explicit inheritance. Several aggregate profiles below are planned interfaces, not files that already exist; create and qualify them in their owning slice before advertising their commands as runnable:

| Profile | Contract | Gate |
| --- | --- | --- |
| `vm-core` | Boot, process/FD/IPC/timer basics, temporary ext2 bootstrap, virtio block/network/console/entropy, truthful diagnostics | G1 |
| `services` | Long-lived services and build/database workloads under SMP, bounded memory, churn, time and network disruption | G3 |
| `confined-services` | Credentials, Landlock, seccomp, selected namespaces, enforced cgroup v2 limits | G4 |
| `virtual-desktop` | Software-rendered Wayland session, PTY, evdev, DRM/KMS events and mediation on named QEMU devices | G5 |
| `virtual-audio` | Small ALSA PCM/control surface on virtio-snd | G5 (separate) |
| `arm64-vm` | `vm-core` first (LC-52A), then `storage-xfs` (LC-52); VZ is separate | G6 |
| `storage-xfs` | Primary `xfs-v5-v1`: format, transactions/recovery, operations, reflink/CoW, git-build worktrees and Linux interoperability | G2X |

`services` inherits `vm-core` and `storage-xfs`; `confined-services` inherits `services`;
`virtual-desktop` and `virtual-audio` inherit `vm-core`, `storage-xfs`, and the LC-41 credential contract.
Implement this inheritance with the aggregate profiles; passing isolated tests never waives an inherited failure.
Retire the ext4 product profile. Preserve applicable error and recovery controls
for shared infrastructure. Retired cases count as neither passes nor XFS coverage.

### Decisions

**Owner (2026-11-25)**

- **O1 Backend (revised 2026-12-12).** Guests run under QEMU TCG on threadripper, the owner's x86-64 Alpine Linux host (`/usr/bin/qemu-system-x86_64`), and builds run there in the dev container. The owner confirmed this on 2026-12-12. It replaces the macOS guest host (Homebrew `qemu-system-x86_64`) recorded on 2026-11-25. Supervised runs there need the delegated cgroup described in D7. QEMU 11.1.2 initialized a paused, diskless VM with explicit KVM on threadripper and shut it down cleanly. That qualifies host access, not a guest boot. Asterinas QEMU/KVM qualification is ready to run. The opt-in [Buildlib Firecracker setup](https://github.com/laputa-systems/asterinas/blob/2baa6d628245ef44bb35be24f5c5eccbb0780291/docs/forge-pvh-boot-witness.md#opt-in-firecracker-setup-on-the-qualification-host) verified Firecracker 1.18.0 and its private API on threadripper; Firecracker KVM guest execution is still unqualified.
- **O2 Scope.** Every profile from the draft is sequenced in this campaign.
- **O3 CI.** No `.github/` edits. The campaign delivers local commands only; CI stages are in **Later**.
- **O5 XFS (2026-11-29, priority superseded by O6).** XFS joined the campaign with a read-write, crash-safe, Linux-interoperable contract gated by `storage-xfs`.
- **O6 Storage (2026-12-28).** XFS v5 is the sole general-purpose persistent filesystem. Retire ext2/3/4 as product targets. Keep FAT32 for EFI and removable media, exFAT for removable media, memory and pseudo filesystems, virtiofs for host exchange and overlayfs while ctrs requires it. FAT32 remains a requirement until proved. No other general-purpose filesystem is planned.
- **O4 Dependencies.** Third-party crates are allowed if they are `no_std`, `#![forbid(unsafe_code)]` or otherwise compliant with the rule that `unsafe` lives only in OSTD, MIT/Apache-2.0/BSD/MPL-2.0 licensed, maintained (a release or commit within 12 months), and pass the same tests as in-tree code. Kernel image size growth over 1% per crate parks the item. Each crate is named with its license and size delta in the commit body.
- **O7 Wi-Fi (2026-12-12).** <a id="o7-wi-fi"></a> The kernel will omit 802.11, cfg80211, and
  mac80211. A userspace driver process will handle Wi-Fi and expose an
  Ethernet-style interface to the system. Kernel-mediated device access
  confines the driver, and the IOMMU restricts device DMA to authorized
  buffers. Enable physical Wi-Fi only after the
  hardware-facing userspace driver is published under a compatible license
  and the [userspace driver interface](#userspace-device-drivers) is qualified.
  Wi-Fi is its first intended product consumer. The
  [OSTD DMA documentation](../book/src/ostd/soundness/safe-kernel-peripheral-interactions.md#dma-safety)
  describes existing remapping. Per-device DMA isolation for userspace
  drivers and userspace device access have no [Sequence](#sequence) entries.
  The owned [laputa-systems/oxwifid fork](https://github.com/laputa-systems/oxwifid/tree/3d31255b3c098488b678a9d991d8d963bd673b4c)
  uses Linux Wi-Fi interfaces and contains no hardware-facing userspace driver.
  Upstream calls it experimental and reports no independent review for
  production use. The main crate's MIT declaration grants a license for that
  package. The fork needs a matching license file, and the separate fuzz crate
  has no explicit license declaration.

**Prescribed** (reason; what reverses it)

- **P1 Reference Linux.** v6.18.y LTS, latest stable tag when LC-03 starts, built from source through Nix `pkgsCross.gnu64` with `test/qualification/linux/config` checked in. Matches the kselftest 6.18 pin. The prebuilt 6.16.0 `vmlinuz` in the dev image is test equipment for LC-02, not a reference. If the source build fails three attempts, use the 6.16.0 binary with its `/proc/config.gz` (or the extracted IKCONFIG) as the reference and record the switch here. Changing the reference later is its own commit with before/after evidence.
- **P2 Harness.** Python 3.11+ standard library only, single entry point `test/qualification/run.py`, run on the host. Case truth and input pins live only in `contracts/` and `inputs.lock.json`; runlists and reports are generated from them. SCML stays the syscall flag format; contracts link to it.
- **P3 Build and boot split.** `run.py` builds through the dev container (`D` prefix), copies artifacts out with `cp -L` (the initramfs is a Nix-store symlink that does not exist outside the container) into `target/qualification/<run-id>/inputs/`, and boots QEMU on the host. Both kernels get the same machine: `-accel tcg -machine q35 -cpu max -smp 2 -m 1024` unless a profile states otherwise, `-no-reboot`, Linux with `panic=-1`.
- **P4 Result channel.** A dedicated second serial port carries `QUAL <run-id> <nonce> <json>` records and a final record with the manifest hash; the console is diagnostics only. The only copy of a log is never on a disk under test.
- **P5 Local storage contract.** virtio-blk, raw images, `cache=writeback` (FLUSH negotiated), a per-disk `serial=` checked in the guest against the manifest; `blkdebug` for I/O errors; `blklogwrites` for write logs, with crash cuts enumerated by the harness and replayed by the pinned `log-writes` `replay-log` built in the container. Storage profiles refuse to run unless both kernels report `write back` in `/sys/block/<dev>/queue/write_cache`. Asterinas exposes the negotiated cache mode as a flat `/sys/block/<dev>/write_cache` attribute instead of under `queue/`; the probe reads `queue/write_cache` first and falls back to the flat attribute, while still requiring the exact `write back` value. The serial is read from `VIRTIO_BLK_T_GET_ID` and exposed as a flat `serial` attribute. Supersedes the draft's Firecracker `cache_type: "Writeback"` requirement for local runs; that proof is NE-1.
- **P6 FLUSH not negotiated.** Keep the driver's success completion (the virtio spec allows a write-through device without FLUSH). The profile check in P5 keeps such a device from certifying durability. FUA is not modeled or claimed.
- **P8 Writable gates.** XF-05A uses a separately locked experimental writer. Default XFS stays read-only until XF-11/G2X passes. `MS_RDONLY` stays read-only in every variant. Recovery writes are separately declared and do not qualify writable mounts.
- **P9 Evidence.** No external artifact storage. Bundles stay under `target/qualification/<run-id>/` (disposable). Each accepted slice's commit body records the run ID, lock hash, disposition counts per profile, and the replay command; minimized reproducers and fixture recipes are committed. Supersedes the draft's checked-in receipt index (it would be a second hand-maintained ledger).
- **P10 Deadlines.** Each profile fixes per-backend deadlines before its first candidate run: 10x the measured Linux-reference duration, minimum 60 s per case. They change only in a separate commit with before/after evidence on both kernels.
- **P11 Workloads.** All are pinned through `distro/nixpkgs.nix`. C0: a pthread stress probe in glibc and musl lanes, plus tmux. Services: nginx, curl (OpenSSL), dnsmasq, sqlite3, gcc and make building the SQLite amalgamation, chrony. Confinement: bubblewrap, and the Landlock `sandboxer` sample built from the reference source. Desktop: weston with the pixman renderer on the DRM backend, plus weston-terminal.
- **P12 Desktop device path.** First try the existing simpledrm with a boot framebuffer (`grub-rescue-iso`/multiboot2, `-vga std`), because PVH direct boot provides none. Implement virtio-gpu 2D only if that cannot satisfy weston's contract. Input comes from QMP `input-send-event` on virtio-keyboard/virtio-tablet; pixels come from QMP `screendump`.
- **P13 Audio.** `virtio-sound-pci` with `-audiodev wav`: playback is validated from the recorded file (frames and samples). Capture is qualified locally for frame counts and timing with the `none` backend; content-checked capture is NE-4.
- **P14 Performance.** TCG numbers are relative only. An optimization lands when the named PF-1 workload improves by at least 10% median over 5 trials with non-overlapping min/max ranges, and `run.py run --profile all --candidate asterinas` is green. Claims against Linux need KVM (NE-2). Budgets are frozen in PF-1 before any optimization. Never select seeds, discard timeouts, change fsync or security settings, or shrink the workload.
- **P15 Landlock.** ABI 6 exactly, per the draft. It restricts the installing thread and its future descendants, not existing siblings. Newer requested rights are rejected at admission, not downgraded. Never implemented as path-string prefix checks.
- **P16 AArch64 host.** LC-52A starts with core/ABI work independent of XFS. Actual HVF (LC-52) and native VZ (CC-13A/B) require an available, owner-connected Apple Silicon host. Preserve the macOS hold; no hosted Mac runners or inference from Linux/QEMU evidence.
- **P17 Libc.** Paired cases run the same executable on both kernels. Keep the existing glibc lane (`pkgsCross.gnu64`) for paired differential and inherited regression coverage. Use musl (`pkgsCross.musl64`) for Laputa/XSH and Hydrogen product qualification. Never compare binaries built against different libcs or treat a glibc-only pass as product proof.
- **P19 XFS layout and consumer.** The `no_std` `kernel/libs/aster-xfs` crate owns format/log logic; I/O and VFS glue live in `kernel/core/src/fs/fs_impls/xfs/`. Keep XF-01's pinned xfsprogs v5 recipe and recorded feature set, including reflink/rmapbt. Sparse raw fixtures are at least 300 MiB. The Git workload needs donor and destination on one directly visible XFS filesystem; overlayfs and Mac virtiofs do not satisfy git-build's XFS detection. Retain the CRC32C implementation and independent vectors when removing the ext4 dependency.
- **P20 Device scope.** XFS recovery and the writer need FLUSH ordering and 512-byte sectors that a crash leaves old or new. The crash cases run on virtio block under QEMU's crash model. NVMe has two of them: `xfs.recover-rui-first-home-sector` and `xfs.journal-chmod-after-tear`. Do not extend that to VZ or to host power loss.
- **P18 Image.** Use the cached `asterinas/dev:0.19.0-20261012`, which AGENTS.md documents. `DOCKER_IMAGE_VERSION` says `0.19.0-20261119`; do not change either pin. Pull the `DOCKER_IMAGE_VERSION` tag only if the cached image is gone.

**Delegated** (bound; tie-break)

- **D1 Harness internals:** module layout, adapter and parser design, fixture recipes. Bound: P2, and the [Qualification rules](#qualification-rules). Tie-break: the smaller design that passes the controls.
- **D2 Case selection:** which upstream and native cases each contract includes. Bound: every case has an applicability record, and a selection never shrinks to hide a failure. Tie-break: include the case and record its disposition.
- **D3 Slice splitting:** an item whose acceptance takes over 15 min wall time, or whose diff exceeds about 1,500 lines, may be split into `LC-nnA/B`, with each part keeping one acceptance command. Rewrite **Sequence** in place.
- **D4 Crate adoption:** within O4, timebox evaluation to one hour per candidate. Tie-break: in-tree.
- **D5 Intentional divergence from Linux:** allowed only with a narrow test, retained transcripts, and a contract entry. Security-sensitive divergence needs an independent `review` lane.
- **D6 Missing ABI additions** (`recvmmsg`, `mincore`, `mlock`, `membarrier`, atomic KMS, virtio-gpu 2D): implement only when a named case or workload in the item needs them, with exact semantics, never as a successful no-op.
- **D7 Host process teardown:** the supervisor reports `verified-empty` only with a platform proof; whatever it cannot prove ends `HARNESS_ERROR`.
  - Linux (`linux-cgroup2`): each supervised run gets its own cgroup v2 child of the harness's cgroup. The exec gate releases the target only after the gate process is a verified member, so every descendant starts inside it. When the root exits, `cgroup.kill` removes what is left, and teardown is `verified-empty` only after `cgroup.events` reports `populated 0`, `cgroup.procs` is empty across the subtree, and the cgroup is removed. Forked and orphaned descendants, QEMU included, are killed and proven gone rather than escalated. Once the cgroup is empty, the supervisor scans `/proc` for live members of the root's process group, sends SIGKILL to the whole group, and rescans until none is live. Detection is that best-effort first scan: a live member it finds makes teardown `failed`, but a member that forks and exits while the scan runs can be missed. Removal does not depend on the scan, because the SIGKILL goes to the whole group. A member is live while any of its threads is neither a zombie nor dead. Zombie members do not count: an exited task leaves its cgroup when it exits but keeps its process group until its parent reaps it, and an orphan's parent is init, which on threadripper (busybox `init`) reaps about once a second. If the scan finds nothing live but `killpg` is refused, for example because `hidepid` hides another user's member, teardown is `failed`. Run evidence records `teardown_backend` and `killed_descendant_pids`. The supervisor reads `killed_descendant_pids` before it writes `cgroup.kill`, so the list can include a process that exited on its own in between. Containment does not stop a target that writes its own PID into another cgroup its user owns; teardown detects that process only while it stays in the root's process group.
  - `run.py` must start inside a cgroup v2 subtree its user owns: the cgroup directory and its `cgroup.procs` must be writable. Otherwise every supervised run raises `CgroupUnavailable`, which names the cgroup and the file, and nothing is spawned. On systemd hosts, `systemd-run --user --scope -p Delegate=yes` should provide the subtree; no systemd host has tested it. On threadripper, `run.py` starts in its own leaf of the host's experimental cgroup tree, through the Niceforge resource-admission launcher. The launcher delegates the leaf to the caller and admits it only while its `--memory-max` fits beside the other experimental work, so the leaf must cover `run.py` and every guest it starts. Start it with usr's `agent-admit --class qualification --name LEAF --memory-max SIZE -- python3 test/qualification/run.py ARGS`, which also keeps the caller's environment; `doas smolrunners-launcher --cgroup /sys/fs/cgroup/experimental/qualification/LEAF --memory-max SIZE -- ...` alone runs the command with doas's reset environment. Exit 75 means the budget is full: wait and retry, never run outside it. On 2026-12-21 `run.py selftest` passed 142/142 controls, including the `linux-cgroup2` containment and teardown controls, in `experimental/qualification/qual-admission-proof` with a 1G limit. The same day retired the boot-time `/etc/local.d/qualification-cgroup.start` and its unbudgeted `/sys/fs/cgroup/qualification`. Guests started outside `run.py` and outside a launcher leaf, such as a hand-run `qemu-system-x86_64` or Firecracker, are not budgeted.
  - macOS and FreeBSD (kqueue): the standard-library supervisor is fail-closed and leaf-only. Qualification adapters must run controlled VM processes that do not fork; teardown is `verified-empty` only for those leaf targets. Any observed fork, watcher failure, or scan failure makes the run `HARNESS_ERROR` rather than claiming recursive removal. This path did not change with the Linux backend. Its macOS regression run completed on 2026-12-15 on macOS arm64 (Apple M-series, host m1-max) at `4a1fd30a2`: `run.py selftest` exited 0 with 136/136 controls detected (leaf target `verified-empty` through `macos-kqueue-proc-fork`; fork, orphaned grandchild, kqueue watcher registration/read failure and process scan failure all `HARNESS_ERROR`), and the qualification unittest suite passed 80 tests with one platform skip.
- **D8 Lock representation:** `inputs.lock.json` is the committed policy lock for external inputs, selections, and harness source content. It cannot honestly name the commit that introduces it, so every run writes an effective input lock into that run's evidence inputs binding the policy lock hash, Asterinas commit, dirty-diff content hash, selection, and copied input hashes. The effective lock is the repository pin used by evidence and replay.

### Baseline

Measured 2026-11-25 at `69015c7d3` on an Apple M5 Max (18 cores, 48 GiB) running macOS. No `/dev/kvm` in Docker or OrbStack. Container runs are arm64 Linux.

| Command | Result | Wall |
| --- | --- | --- |
| `D make test` | green | 19 s |
| `D make kernel BOOT_METHOD=vmm-direct BOOT_PROTOCOL=pvh` | green | 54 s |
| `D make initramfs` | green (Nix cache warm) | 4 s |
| `D make initramfs ENABLE_REGRESSION_TEST=true` | green after the glibc 2.42 wrapper renames and network include repairs in `4cfa3fa61` | not timed separately |
| Host QEMU TCG, Asterinas PVH ELF, `rdinit=/bin/echo` | reaches userspace; a panic when init exits is expected | 16 s |
| Host QEMU TCG, Linux 6.16.0 `vmlinuz` from the image, same initramfs | runs `/bin/echo`, exits with `panic=-1` | 3 s |
| `D make test` at `798fb7b12` | green | 13.6 s |
| `D make kernel BOOT_METHOD=vmm-direct BOOT_PROTOCOL=pvh` after `798fb7b12` | green | 28.7 s |
| `D make ktest ENABLE_KVM=0` at `798fb7b12` | **red**: one kernel-mode test, `realtime_clocks_store_fractional_seconds`, lacked wall-clock initialization; fixed in `914a9c245`, whose focused ktest is green | 1501.1 s; focused retest 92.5 s |
| `D make lint` at `798fb7b12` | green | 123.4 s |
| `D make run_kernel AUTO_TEST=regression ENABLE_KVM=0` at `914a9c245` | **red**, but boots and runs the regression suite for 354.7 s. The virtio sysfs topology case passes after `798fb7b12` and `62409f2c5`; the remaining red case is `setup_mount_nvme_ext2`: mounting `/dev/nvme0n1` returns `EINVAL` because the pre-existing generated `test/initramfs/build/nvme0n1.img` has a bad ext2 superblock (`dumpe2fs` exits 19). Treat as corrupted test input until disproved; do not delete or rewrite it without preserving evidence | 354.7 s |
| conformance suites | not yet timed | — |

Host tools present: QEMU 11.1.2 with `blkdebug`, `blklogwrites`, virtio-gpu/keyboard/tablet/sound; `qemu-system-aarch64`; Python 3.15.1. The container has e2fsprogs 1.47.0 (Ubuntu); fixtures use the Nix-pinned e2fsprogs instead. `vhost-vsock` is unavailable on macOS.

### Acceptance

Each item's command is in **Sequence**. Gates:

| Gate | Passes when |
| --- | --- |
| G0 credible harness | LC-02–LC-05: locked inputs verify; Linux self-comparison is all PASS; every H1 control is detected. Live-device and persistence controls are listed as pending, not passed. |
| G1 existing baseline | LC-06–LC-12: the ext2 and FD pilots pass on both kernels with `e2fsck -fn` clean; live controls and the omitted-sync control are detected; current passing regression cases are still passing. |
| G2X durable XFS | XF-01–XF-13 as specified by XF-11: exact feature/mount/device matrix, ordinary operations and all selected native assertions, independent Linux readback and `xfs_repair -n` without repair, bidirectional cross-mount/recovery, no lost acknowledged durability under declared cuts, and real reflink plus packaged git-build worktree parity. XF-14 additionally qualifies the VZ device contract before a Mac claim. |
| G3 reliable services | LC-26–LC-38: the services scenario survives declared resource, process, clock, network, and storage disruptions. |
| G4 confined services | LC-39–LC-46: policy, namespace, and resource restrictions are enforced against unmodified consumers, and unsupported policy fails closed. |
| G5 virtual desktop | LC-47–LC-50: weston scenario with input, presentation, pixel, permission, and recovery evidence. Audio (LC-51) is gated separately. |
| G6 portability and performance | Separate LC-52A core and LC-52 storage runtime receipts on AArch64; PF-2 before/after evidence for each claimed improvement. |

Every gate requires: no unexplained panic, hang, lost acknowledgment, resource leak, or validator repair; a Linux reference failure blocks that comparison and never waives the candidate; the promoted artifact is the one tested, never a dirty or stale build; and the report states the tested bounds instead of claiming complete parity.

Item exits that must not be lost when a slice is narrowed:

- **LC-12:** the pilot covers create/read/write, sparse/truncate/extend zeroing, links/rename, permissions, file and directory sync, ENOSPC/EIO, clean remount, Linux readback, and offline validation; deliberate content and readiness defects are detected.
- **LC-09/LC-10:** write and flush failures reach the right callers on every descriptor; repeated errors, failed flushes, device loss, queue limits, partial I/O, and allocation failure never yield silent success or a panic; ext2, exfat, tmpfs, overlayfs, and virtiofs regressions stay green.
- **LC-16:** clean read-only interoperability with Linux-created fixtures; feature-policy tests; no accidental writable fallback; recursion, memory, and work bounded on corrupt input; unknown fields and flags are preserved, never cleared to gain acceptance.
- **LC-18:** replay obeys the JBD2 contract, is idempotent, survives interrupted recovery, and passes `e2fsck -fn` without repair. "Errors corrected" is a failure.
- **XF-11:** require durability of acknowledged operations and enumerate valid recovered states for unacknowledged work.
- **XF-05/XF-11:** every emitted log form is recoverable; replay is idempotent and interruption-safe within the declared device model. No validator repair, discarded log item, weakened sync or unjournaled fallback may turn a failure into a pass.
- **XF-07/XF-09:** mode, ownership, groups, timestamps, symlinks, relevant special nodes, xattrs and permission effects work through ordinary applications and survive remount; focused data-path success cannot excuse stubs.
- **XF-12/XF-13:** the same packaged Git runs on both kernels. Trace2 must show verified clones, FIEMAP must witness shared extents, inode identities must differ, and later mutations must be isolated. Forced-fallback cases remain separate correctness tests; neither fallback nor hardlinks qualify native sharing. Worktree allocation savings and first-status/creation times are reported separately from generated build-output costs.
  - On 2027-01-02 Git's own copy-on-write suite passed for SHA-1 and SHA-256 on a fresh XFS volume under KVM. Its fault cases trace a worktree creation through seccomp, which needs `PTRACE_O_TRACESECCOMP`. This was a manual run, not the `xfs-worktrees` profile.
  - The same suite can't finish under TCG, the only accelerator of the harness. Each 4 KiB write that extends a file is a synchronous transaction with about four flushes, which takes about 180 ms there. `git add` of 176 files takes 359 s, and the suite stops it after 60 s. Linux runs the whole suite in 179 s under TCG. Group the extending writes of one file, or add the KVM backend, before this profile can pass.
- **LC-27:** the pinned multithreaded glibc and musl workloads and the tmux supervisor survive cancellation, signals, fork/exec, and repeated churn without hangs, lost wakeups, or FD leaks.
- **LC-32:** bounded workloads converge to stable resource use, exhaustion follows the documented OOM policy, the supervisor stays responsive, and no acknowledged durability is lost.
- **LC-40:** an unprivileged workload cannot escape its limits; enforcement is measured with competing workloads against tolerances fixed before measuring, not by attribute readback. PSI, if exposed, is real.
- **LC-42/LC-43:** both denial and permitted operation are tested; unsupported actions and flags follow their documented failure, never allow-all.
- **LC-44/LC-45:** a confined tree cannot observe or modify resources outside its boundary; limits hold across namespace operations; teardown leaks no tasks, network state, mounts, or references. A namespace handle without isolation does not count.
- **LC-50:** unsupported graphics capabilities are reported accurately. Passing software-rendered Wayland does not qualify shared buffers or acceleration.

### Needs environment

These do not hold the campaign open. When the owner records a Linux x86-64 KVM host here, run them there with the same manifests.

| ID | Proof | Command on the Linux host |
| --- | --- | --- |
| NE-1 | Firecracker adapter: `vm-core` and `storage-xfs` with declared device atomicity, `cache_type: "Writeback"`, FLUSH and captured configuration; requires the actual block-contract bridge | Implement adapter/profile, then `run.py run --backend firecracker --profile storage-xfs --candidate asterinas` |
| NE-2 | KVM timing: services soak, M1 CPU-share tolerances under real time, timer latency, PF claims against Linux | `run.py run --backend qemu-kvm --profile services --soak 4h`; `run.py bench --backend qemu-kvm --profile perf-core --trials 10` |
| NE-3 | vsock device lifecycle (needs `vhost-vsock`) | `run.py run --backend qemu-kvm --profile n1-vsock` |
| NE-4 | Content-checked audio capture through a host loopback | `run.py run --backend qemu-kvm --profile virtual-audio --capture loopback` |

### Execution boundary and non-goals

**Authorized:** edits anywhere in this repository; commits on `main` and lane branches and pushes to the `laputa-systems/asterinas` fork; Docker runs of the dev image; host QEMU guests; fetching pinned public sources, Nix substitutes, and the pinned dev image; creating disposable images under `target/qualification/` and `.work/`.

**Forbidden:** issues, PRs, or messages anywhere; `.github/` edits (O3); installing or changing host packages; changing `rust-toolchain.toml`, `DOCKER_IMAGE_VERSION`, or `distro/nixpkgs.nix` pins; running formatters (`make format`); destructive operations on any path outside `target/qualification/<run-id>/` and `.work/`; inferring a test disk from device order instead of its serial; implementing anything below as a feature.

**Contract changes for the owner** include retirement of ext filesystems and the primary `xfs` filesystem type (read-only until XF-11), whole-file `FICLONE` and truthful FIEMAP for XF-12; new syscalls `landlock_create_ruleset`, `landlock_add_rule`, `landlock_restrict_self`, `seccomp`, `mincore`, `mlock`/`munlock`/`mlock2`, `membarrier`, `recvmmsg` (D6); `prctl(PR_SET_SECCOMP)`; `/sys/block/<dev>/queue/write_cache`; enforced cgroup v2 CPU and memory controllers that previously only stored values; fsync family now reports writeback errors it used to drop; new `test/qualification/` entry point and profile manifests.

**Non-goals** (no new implementation; inherited code stays and must not regress; unsupported operations return deliberate errors with truthful capability reporting):

- Btrfs, ZFS, network filesystem clients or servers; LUKS, dm-crypt, device-mapper, LVM, RAID, multipath (host-side test tools are allowed).
- Linux module or internal-API compatibility; mechanical translation of GPL code into MPL files.
- eBPF and its JIT, verifier, and observability (classic-BPF seccomp is in scope).
- nftables/iptables/NAT/bridging/overlays, VPN/IPsec, MPTCP, RDMA, DPDK, offloads, congestion-control breadth.
- GPU compute, cameras and hardware beyond the selected reference matrix.
- 32-bit ABIs, new architectures beyond AArch64, new TEEs, a new VMM; runtime claims for RISC-V, LoongArch, confidential VMs, or untested hardware. Keep glibc only in isolated historical or differential checks, not as product qualification; no NixOS integration expansion.
- Init systems, service managers, package managers, shells, compositors, sound servers, libc, TLS, Mesa, codecs, distribution images.
- Remote execution services, distributed schedulers, new build systems, custom hypervisors, a universal test DSL.
- Parity with all syscalls, every upstream test, every ioctl, bit-identical disk allocation, identical scheduler decisions, or identical packet traces.

**Deferred until admitted** (admission needs a named workload, a bounded contract, an upstream oracle, a resource cost, and its own item in **Sequence** through `campaign-plan` and preflight): io_uring, rseq, futex_waitv, PI futexes, userfaultfd, direct-I/O optimization, zram, huge pages, NUMA; seccomp user notification, time namespaces, cgroup v1, SELinux/AppArmor/audit; `process_vm_readv/writev`, SysV shared memory, fanotify; PRIME/dma-buf/fences/render nodes (staged after LC-49/50 as above), MIDI. Their absence is represented in the feature policy, never silently ignored. Never remove a required feature because its tests fail.

### Qualification rules

These bind every item; the controls are acceptance for LC-02, LC-05, LC-06, LC-11, and LC-13.

**Run lifecycle.** Resolve the profile and enumerate expected cases before boot. Preflight host tools, disk, memory, and CPU budget; a missing reference image or tool is `HARNESS_ERROR`, never a pass. Each run gets a new run ID, a private directory, cloned writable images, unique sockets and ports, and isolated network fixtures. Verify build identity, payload and manifest hashes, privilege identity, and the mounted filesystem, device, features, and options. The host enforces deadlines and can kill a hung guest. Validate completeness, then compare, then run validators, then publish the report atomically. Teardown removes every descendant process, VM, socket, mount, loop device, and image on success, failure, signal, and timeout. Default to one VM at a time; parallel guests are opt-in with isolated resources, and contention is recorded. Replays run offline from cached locked inputs.

**Lock.** The committed `inputs.lock.json` policy lock pins the Cargo lockfile, toolchain, build configuration, dev-image digest and kernel artifact hash; the Linux tag, config, command line, toolchain and boot artifact hash; initramfs, probe binaries, libc and tool versions; suite source revisions, archive checksums and applied patch hashes; e2fsprogs/xfsprogs and mkfs recipes; QEMU version; host validators and injection tools; selected case IDs, contract revisions, expected subtests, exclusions, and normalization rules. Each run's effective input lock pins the Asterinas commit, dirty-diff hash, policy lock hash, and copied input hashes under D8. Every `__asterinas__` branch in a test is inventoried; an environment adapter may change paths or setup, never the asserted observation.

**Case record.** ID, contract revision, area, item ID, upstream test or bug IDs; source, revision, license and patch hash; profile membership (required, discovery, deferred, excluded); prerequisites (arch, backend, privileges, config, flags, feature masks); procedure and expected subtests; comparison mode (exact, normalized, allowed-outcome, invariant) with every ignored field justified; deadline, budget, seed, iterations; required artifacts, validators, replay entry point.

**Comparison.** Compare return values, errno on failure, output bytes, permission decisions, namespace visibility, meaningful metadata, and committed application state. Never compare errno after success or unspecified bytes. Use raw-syscall probes for kernel contracts and libc probes separately. Normalize incidental IDs through relationship maps (parent/child, FD aliases, shared open-file descriptions, hard links, mounts, socket endpoints) and never drop whole fields. Enumeration order, timestamps, randomness, TCP sequence numbers, and scheduling get explicit invariants or allowed sets. Never normalize away missing entries, short I/O, permission failures, stale data, lost wakeups, lost durable state, or leaks. Concurrent cases check valid histories and progress, not interleavings. Crash cases compare logical durability obligations, not images or write indices. Linux is the oracle for its declared version and config, not a license to copy a known defect; disagreements are minimized, classified, and recorded under D5.

**Accounting.** Each selected case gets one terminal disposition: `PASS`, `FAIL`, `XFAIL`, `XPASS`, `SKIP_PREREQUISITE`, `UNSUPPORTED`, `TIMEOUT`, `PANIC`, `HARNESS_ERROR`, `REFERENCE_FAILURE`, or `NOT_RUN`, with candidate, reference, comparator, and validator results kept separately. The selected count equals the sum of dispositions; duplicates, unknown IDs, missing subtests, and contradictions invalidate the run. Case and subtest denominators are separate. Unselected, deferred, and excluded cases are reported with reasons. A missing Asterinas capability is `FAIL`, never `SKIP_PREREQUISITE`. `XFAIL` is visible debt; `XPASS` forces expectation review. Reruns keep the original result. Native reports are parsed (gtest XML/JSON, TAP/KTAP plans, Kirk JSON, xfstests outcomes), never a success sentence or a wrapper's exit code.

**Native suite reports.** Set `CONFORMANCE_REPORT_DIR` to a fresh absolute path outside the wrapper's work directory. The gVisor wrapper writes GoogleTest JSON per binary, LTP writes Kirk `result.json`, and xfstests writes `result.xml` under its global or section directory. kselftest maps numbered TAP streams to commands in `index.tsv`. pjdfstest writes a TAP stream for each selected test script.

Run `run.py corpus-report --format FORMAT --report FILE --selection SELECTION.json --wrapper-exit STATUS` for each invocation. The selection is a JSON array of native case names, or an array of one-based number paths for TAP and KTAP. The JSON output lists observed outcomes and missing selected cases. A required skip, a failed wrapper, or an incomplete report fails qualification. Run `run.py run --profile corpus-smoke --controls` to check the parser and selection rules across all five formats.

Use `run.py regression-registry --platform x86_64-linux` to list packaged programs, selection sources, and declared regression subtests. The registry identifies dynamic references it cannot resolve. Runtime results come from the guest.

**Negative controls.** Each must fail its intended gate:

- H1, synthetic and Linux self-comparison (LC-02, LC-05): empty selection; zero matching gtests; all skipped; unknown or duplicate case; missing subtest or assertion; missing final record; truncated or malformed output; stale log; wrong run ID, payload, or manifest hash; deliberately wrong errno, byte, permission decision, or comparator result; guest panic and hang; host timeout; orphaned child; interrupted cleanup; full output disk; logging failure; missing artifact; checksum mismatch.
- Live (LC-06): wrong filesystem, wrong disk, failed mount, missing privileges, missing reference configuration.
- Persistence (LC-11): an omitted required sync is caught by at least one admissible crash cut.
- Suites (LC-13): each parser detects an empty or zero-execution run.

Changes to selectors, normalizers, validators, or expectations rerun the relevant controls. Controls are harness tests, not faults left in the release kernel.

**Persistence model.** Model accepted writes, completed writes, volatile cache, stable storage, and completed flushes; no FUA. Declare sector atomicity, torn-write granularity, and ordering. Guest process death, VM termination, backend I/O failure, and loss of volatile writes are separate fault classes; VM termination alone proves nothing about power loss. Record each kernel's own write log, enumerate cuts under the model, and compare logical obligations. Start with systematic cuts around sync and commit boundaries on short workloads; seeded stress comes after the omitted-sync control passes. Record explored schedules and bounds; a sampled campaign is never called exhaustive. Crash images stay immutable: candidate recovery, Linux recovery, and the appropriate pinned offline verifier (`xfs_repair -n` or `e2fsck -fn`) each get their own clone.

**Provenance.** Record source, license, notices, and modifications for anything adapted. Upstream suites are fetched through Nix, not vendored. Never translate GPL implementation code under an MPL header; KUnit invariants are re-expressed through Asterinas APIs and native tests, with the original and derived IDs linked in the regression registry. Regression records cite the upstream fix and test revision, applicability (now, future feature, Linux-internal, excluded), the minimal witness, and the native ID; establish sensitivity on pre-fix and post-fix Linux where practical. For the active XFS track, start from verified upstream XFS fixes/tests, the pinned git-build corpus and existing blocked cases. Preserve the ext4/JBD2 corpus for its paused track. Claim no corpus until its source and applicability are recorded.

**Per-item method.** Inventory what exists; define the finite contract; prove the test on the oracle; capture an Asterinas failure with a minimized reproducer; design ownership, lock order, rollback, bounds, and feature discovery; implement the smallest complete vertical behavior including negative cases; validate host, kernel, paired, fault, and application layers; update SCML, the book's compatibility pages, the regression registry, and the profile manifest. Kernel code stays safe Rust in its crate layer; a new `unsafe` primitive needs an OSTD design and an independent `review` lane. Recheck old blocklist entries rather than assuming they still fail.

### Reference

Verified at `69015c7d3`:

| Area | Location | Fact |
| --- | --- | --- |
| Filesystems | `kernel/core/src/fs/fs_impls/` | cgroupfs, configfs, devpts, devtmpfs, exfat, ext2, overlayfs, procfs, pseudofs, ramfs, sysfs, tmpfs, virtiofs; no ext4/JBD2 |
| Writeback errors | `kernel/core/src/vm/page_cache/mod.rs:768` | TODO: writeback EIO is not recorded for later sync |
| Flush | `kernel/core/comps/virtio/src/device/block/device.rs:449` | flush completes successfully when FLUSH is not negotiated |
| Ext2 test disk | `kernel/core/src/fs/fs_impls/ext2/test_utils.rs` | memory disk with flush and error handling; not a crash model |
| Modern ABI | `kernel/core/src/syscall/arch/x86.rs:385-445` | openat2, clock_adjtime, pidfd_*, fsopen, clone3, epoll_pwait2 are dispatched; no landlock, seccomp, mincore, membarrier, mlock |
| cgroups | `kernel/core/src/fs/fs_impls/cgroupfs/controller/cpu.rs:232,290`; `memory.rs:36,41` | CPU weight/quota stored with a warning, not enforced; memory attributes unimplemented |
| Namespaces | `kernel/core/src/process/namespace/`; `kernel/core/src/net/net_ns.rs` | mount/UTS/IPC/cgroup present; PID/user uneven; network namespace is an init singleton only |
| LSM | `kernel/core/src/security/lsm/modules/` | capability and Yama only |
| DRM | `kernel/comps/drm/src/ioctl/kms.rs:69` | atomic modesetting capability rejected |
| Firecracker | `tools/firecracker_args.sh` | echo marker, no drives, config defaults to `/tmp/fc-vm.json` |
| Conformance | `test/initramfs/src/conformance/run_conformance_test.sh` | LTP, gVisor, kselftest (Nix pin v6.18), pjdfstest, xfstests (`XFSTESTS_FS_TYPE ?= ext2`) |
| Benchmarks | `test/initramfs/src/benchmark/common/prepare_host.sh:16` | Linux 6.16.0 binary cache; ext2 features disabled for fairness |
| Regression build | `test/initramfs/src/regression/Makefile`, `test/initramfs/nix/default.nix` | Nix cross `x86_64-unknown-linux-gnu`, glibc 2.42 |
| Syscall flags | `book/src/kernel/linux-compatibility/syscall-flag-coverage/` | SCML files |

The book's [Linux compatibility pages](../book/src/kernel/linux-compatibility/README.md) and [historical roadmap](../book/src/kernel/roadmap.md) are discovery inputs, not a ledger: some calls they list as unsupported are dispatched today.

External specifications: [dm-log-writes](https://docs.kernel.org/admin-guide/device-mapper/log-writes.html), [log-writes replay](https://github.com/josefbacik/log-writes), [Virtio 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html), [Firecracker block caching](https://github.com/firecracker-microvm/firecracker/blob/main/docs/api_requests/block-caching.md), [Landlock](https://docs.kernel.org/userspace-api/landlock.html), [seccomp](https://docs.kernel.org/userspace-api/seccomp_filter.html), [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html), [DRM uAPI](https://docs.kernel.org/gpu/drm-uapi.html), [input event codes](https://docs.kernel.org/input/event-codes.html), [kselftest](https://docs.kernel.org/dev-tools/kselftest.html), [xfstests](https://git.kernel.org/pub/scm/fs/xfs/xfstests-dev.git/), [e2fsprogs](https://git.kernel.org/pub/scm/fs/ext2/e2fsprogs.git/), [syzkaller OS support](https://github.com/google/syzkaller/blob/master/docs/adding_new_os_support.md), [Linux license rules](https://docs.kernel.org/process/license-rules.html). Repository license policy: [`.licenserc.yaml`](../.licenserc.yaml).

## ctrs compatibility

### Goal

**State:** the global pause in Status applies.
On resumption, CC-01/CC-13A discovery remains bounded and XFS is the primary storage direction under O6.
Retire CC-06 as a kernel target. Preserve the existing Linux consumer until its XFS replacement qualifies.
CC-06X defines the explicit XFS consumer adaptation; later non-storage implementation and promotion retain their own scope.

Qualify Asterinas as an optional guest kernel for ctrs on Apple Silicon macOS,
using the existing Virtualization.framework backend, stable ctrs-proto/record behavior and ordinary OCI images.
The target XFS storage mode must first qualify on Linux in ctrs, then use identical host/agent artifacts on Asterinas.
Current ctrs-init hard-codes ext4 mount/growth, so an XFS image is not compatible with that unchanged agent.
An XFS data-disk or dedicated-volume mode is a named consumer change under CC-06X,
with an exact format and lifecycle contract, isolated assets and retained ext4 rollback state.
Native ARM64 workflows are the first product milestone.
Translated amd64 and the extended kernel-feature suite remain explicit later gates;
neither may be implied by a native ARM64 result.

The [inventory](ctrs-compatibility.md) is the source map.
Keep two independent comparisons:

- Same ctrs host and guest agent on its accepted, patched Linux kernel versus Asterinas:
  kernel/platform substitution.
- ctrs user workflows versus a pinned Docker Engine 29 with its default containerd image store on qualified Linux:
  Docker compatibility, with macOS boundary behavior also checked on the Mac.

The [ctrs Docker replacement campaign](https://github.com/joshuarli/ctrs/blob/8354088d8b19655f2b5f1b82b1075e568df0719a/docs/roadmap.md#campaign-docker-replacement-compatibility)
owns API/options, buildx/image-store and Compose/client fixes (D1–D3).
Asterinas cannot close those items by reproducing a shared ctrs defect.
Reference dockerd inside ctrs's devbox must use the qualified Linux baseline;
running it only on Asterinas would give the oracle the same kernel dependencies.

### Decisions

- **CC-D1 Discovery scope.**
  Execute CC-01 and CC-13A against isolated inputs. Later implementation requires its own scope.
  Documentation changes do not provide the outstanding implementation grant.
- **CC-D2 Reconcile scope before implementation.**
  The LC non-goals exclude eBPF and nftables/iptables/NAT/bridging.
  Propose the precise ctrs-required device-BPF, namespace, link and nf_tables scope before changing those boundaries.
  Writable XFS follows the LC XFS campaign and cannot bypass G2X.
  VZ is ctrs's existing backend, not a proposal to create another VMM.
  Its Asterinas platform work and qualification adapter need their own named scope.
- **CC-D3 Preserve contracts and independent references.**
  First qualify the opt-in XFS consumer mode on Linux, including its difference from the accepted ext4 mode.
  Then freeze the same ctrs host/agent, XFS template and wire/record behavior for Linux/XFS versus Asterinas/XFS.
  Adapt launch, capture and platform-specific test plumbing with the same assertions.
  The XFS mode's ctrs implementation is owned and qualified in ctrs; other product defects stay in its campaign.
  Re-pin both configurations after consumer fixes; do not attribute a filesystem/agent change to the kernel swap.
  Clear refusal remains a missing feature, not full Docker parity.
- **CC-D4 One qualification system.**
  Extend test/qualification/run.py, its profiles, policy/input locks and evidence ledger.
  Import useful BCTL-84 fixtures, not its historical result-gathering shell runner.
  No ctrs-* profiles exist at the audited pin; all commands below are proposed acceptance interfaces.
  Architecture/machine adapters must be implemented and validated before those commands are advertised as runnable.
- **CC-D5 Admit dependencies, then integrate.**
  Early VZ/ARM feasibility and independent kernel discriminators come first.
  Real agent/container gates depend on root switching, data disk, cgroup and required network behavior.
  A filesystem pass does not waive network/policy failure.
  Diagnose primitives without pretending a complete agent can run before its prerequisites.
- **CC-D6 Shared fork.**
  Use owned feature branches/worktrees and the global ownership rules.
  Never force-push, rebase or reset main, or touch another campaign's processes or worktrees.
- **CC-D7 Architecture and platform are separate evidence.**
  x86 QEMU can establish x86 semantics; native ARM64 fixtures must qualify ARM ABI.
  Neither closes VZ boot/device/SMP behavior.
  Run the bounded VZ admission attempt early, in parallel with the first semantic probes.
  If no Mac is available, record Needs environment and cap further work to independently valuable LC prerequisites.
  QEMU TCG results are never macOS performance evidence.
- **CC-D8 Reversible state and artifacts.**
  Use separate CTRS_GUEST_DIR, CTRS_DATA_DIR, CTRS_STATE_DIR and CTRS_SOCKET.
  Keep the accepted Linux assets/records/disk; candidate writes use disposable images.
  Preserve exact image feature bits, agent/host hashes, VZ devices and synchronization policy.
  Never attach live user data to the experimental writer or replace running assets.
- **CC-D9 Behavior over Linux implementation choices.**
  Preserve host-edit notifications, device isolation, correct bytes/flushes and bounded resources.
  Do not require literal Linux patches, buffer constants or inode-cache algorithms.
  The unchanged agent's /proc/ctrs/fsnotify endpoint is a direct dependency.
  Dropping CAP_MKNOD does not establish denial of existing device nodes.

### Baseline

**2026-12-03 direction and source check:** Asterinas fc079137d270656f0b13e31e151c059decb6a7a5,
ctrs 22c6795271a915c86bd754e3211d822113085fb5 and git-build d67bfd2959086a52096295a5192e7f0c6ee284c7.
The [XFS worktree contract](xfs-worktrees.md) records read-only XFS, the missing FICLONE backend,
real consumer placement and the shared NVMe/virtio recovery gap.
ctrs now has a native client and later compatibility work, Linux guest 7.3.7 and protocol 12;
refresh deployed artifact identities before a new comparison.
The following table is the **historical 2026-11-28 inventory**, not a current coverage report.

Audited pins: Asterinas c16f485fe60f77ce908630b7ee2e0060507bb495,
ctrs 8354088d8b19655f2b5f1b82b1075e568df0719a,
and bctl 4877758aee1b87d5c67be91960635e6a67c516d7.
No ctrs binary has been run on Asterinas for this review.
The older BCTL-84 report at fork 388bb192 had 29 passing and 14 failing checks,
plus 12 blocked zygote checks; native Linux and Reactor passed 55/55.
That is historical browser-oriented debug x86 evidence.

| Area | Source evidence at the audited pin | Consequence |
| --- | --- | --- |
| Process and credentials | clone3 ignores the cgroup fd and truncates high flags; ctrs default containers do not create user namespaces | Prove atomic placement; do not mistake docker run -u for namespace mapping |
| Resource control | Memory controller attributes are placeholders; CPU quota/weight are not enforced; freezer reports zero; CLONE_THREAD misses PID charging | Implement and prove effects, not file/interface presence; missing stats must not count as zero use |
| Namespaces/network | User/PID/mount/UTS and partial IPC/cgroup support exist; netns remains initial-only; bridge/veth creation returns EOPNOTSUPP | Per-container networking is substantive implementation work |
| Filtering/devices | Seccomp runs before dispatch; device bpf and nf_tables are absent | Denied unknown syscalls may already return policy errno; allowed operations and device isolation need separate proofs |
| Storage | Default ext4 read-only; experimental writes have open journal/interoperability defects; system xattrs and online resize absent | Exact ctrs data template waits for LC-14–LC-25, independent fsck and Linux readback |
| Bind mounts | Virtiofs client exists; ctrs notification endpoint is absent | Host edits, watches, permissions and bounded Mac helper resources need end-to-end qualification |
| ARM/VZ | Fixed ARM image placement/EL1 assumptions; no ARM PCI; ARM startup is single-CPU and AP/IPI work is incomplete | Early platform gate; one-CPU boot cannot qualify configured SMP |
| ARM ABI | Raw clone argument order appears x86-ordered through ARM generic dispatch | Static defect candidate: pair pthread/TLS/child-TID/futex probes before claiming a runtime failure |
| Rosetta | No binfmt_misc; ctrs mounts its share and registers an interpreter with CF flags | Native ARM64 and translated amd64 are separate gates |
| ctrs baseline | Its roadmap records 509 e2e passes at b5ec34b, with no later full integration receipt; D1–D3 remain open | Historical counts do not prove current Docker parity or Asterinas support |

bctl's Asterinas phases BCTL-85–88/96 remain paused in its own roadmap.
This proposed ctrs campaign does not resume them or change Reactor's Rust-first priority.

### Acceptance

A gate requires valid current reference evidence, the tested artifact identity,
the selected workload denominator and truthful per-case results.
Expected negative outcomes are checked explicitly.
Setup failures, unsupported features, timeouts and missing environments remain visible.
An unexpected candidate pass is reviewed and recorded, not converted into the failure a plan predicted.

| Gate | Passes when |
| --- | --- |
| CC-G0 inventory/baseline | Locked paired discriminators execute with valid Linux controls; candidate outcomes and reproducers are recorded; profiles/adapters reject stale, empty or mismatched evidence |
| CC-GP early VZ admission | Recorded Apple Silicon VZ boot of a probe PID1 establishes Image/initramfs/command line, actual DTB/device transport, console, entropy/timer, block read, vsock and stop; diagnostic substitutions and one-CPU limits stay explicit |
| CC-GA native ARM ABI | Paired native ARM64 musl/glibc loader, pthread/TLS/legacy-clone, child-TID/futex, signal and seccomp fixtures pass; x86 receipts cannot close it |
| CC-G1 agent boot | Exact ctrs-init boots as PID1, switches root, mounts its required filesystems/data, completes Hello/Ping and streamed LayerBegin install, and shuts down cleanly; failed LayerFetch falls back explicitly, while successful virtiofs fetch belongs to CC-G3 |
| CC-G2 lifecycle/resources | Create/start/exec/attach/cp/top/stats/pause/update/remove have matching observable effects; cgroup placement, memory/OOM, CPU and PID/thread limits, freezer and cleanup are real |
| CC-G3 storage/shares | Qualified XFS mode/template on the actual VZ device contract; overlay copy-up/whiteouts, xattrs/capabilities/ACLs, geometry/growth or explicit refusal, retained data and recovery pass. A directly visible XFS volume separately proves the git-build CoW workload; virtiofs LayerFetch and Mac bind contents/notifications/permissions/resources also pass. |
| CC-G4 network | Isolated netns, veth/bridges/routes, transactional ctrs nftables tables including refused-batch rollback, DNS/host relays and TCP/UDP publishing pass; isolation and IPv6 rows remain explicit |
| CC-G5 policy | ctrs seccomp matrix and real device-access tests pass, including privileged/unconfined boundary filters and preexisting nodes; allowed-effect checks cover features claimed to work |
| CC-G6 native product workflows | Current applicable ctrs conformance plus Docker CLI, Compose and both buildx driver paths run on VZ; contents, tags/platforms/metadata, health, exits, volumes and interruption/restart match the independent reference; shared D1–D3 defects block the affected required cases |
| CC-G7 Apple integration | The qualified frozen XFS-mode agent and containers use the intended devices and at least two verified vCPUs; memory-target/reclamation, host edits, sleep/wake, teardown and restart pass on the actual Mac |
| CC-G8 extended ABI/amd64 | The pinned kernel-features selection and applicable full e2e suite pass; Rosetta/binfmt CF execution, threads and sandbox behavior qualify separately on actual VZ |
| CC-G9 replacement trial/reliability | CC-G12's normal-use trial and bounded reliability/growth run pass on actual VZ, including concurrent services/builds, logs/events, declared interruption/restart cases, volume export/restore and cleanup; duration, workloads, failure criteria and resource-growth bounds are frozen before execution |

Every required case must execute and pass.
A ctrs defect shared by both kernels blocks the affected product row;
only predeclared deferred or out-of-scope cases may remain open for a scoped milestone.
A narrow native ARM64 candidate may be reported before CC-G8,
with its unsupported breadth and translated-image status explicit.
It is not a full Docker replacement claim.
Kernel substitution parity does not close a Docker mismatch shared by both ctrs configurations.
Keep the promoted artifact identical to the one tested.

Storage proof distinguishes guest crash, daemon/VM termination and host power loss.
The current ctrs baseline is Cached+Fsync; restart tests do not prove drive-cache power-loss durability.
Use independent fsck/Linux readback on output clones and the LC-defined persistence controls.
Preserve the synchronization policy when comparing performance.

### Sequence

Commands name profiles to create under CC-01, not existing runnable profiles.
Use the existing harness and its reviewed architecture/machine adapters.
Each source gap is a bounded sub-slice with its own effect test and integration receipt.

| ID | Slice | Dependencies and acceptance |
| --- | --- | --- |
| CC-01 | Refresh pins/inventory; implement manifests/adapters and paired netns, clone3-cgroup, memory/freezer and nf_tables discriminators | Linux reference valid; actual candidate outcomes, exact hashes and failure witnesses; establish CC-G0, no requirement that every candidate test fail |
| CC-13A | Early native Apple Silicon VZ platform admission with isolated assets and a diagnostic probe initramfs | Start with CC-01; use existing ctrs VZ/asset selection; CC-GP; no ctrs source edits or new VMM |
| CC-13B | ARM ABI/SMP and required device paths, then real Apple integration | After platform diagnosis; CC-GA before multithreaded workloads; AP/IPI/PCI as the observed platform requires, balloon separately; CC-G7 waits for agent/core gates |
| CC-02a | Atomic clone3 cgroup placement, invalid targets and creation rollback | Process/cgroup lane; focused paired probes before child execution |
| CC-02b | Memory charge/limit/OOM, CPU quota/weight, PID/thread hierarchy, freezer and accounting in separate sub-slices | After placement where applicable; one controller owner per slice; run.py run --profile ctrs-resources --candidate asterinas, then CC-G2 |
| CC-03 | PID/mount/UTS/IPC/cgroup lifetimes and setns; user namespaces where an explicit workload needs them | Coordinate with CC-02a; run.py run --profile ctrs-lifecycle --candidate asterinas with exact namespace assertions |
| CC-04 | Root switch, overlay layers/copy-up/whiteouts, pivot_root, default mounts and secure lookup | VFS lane; required XFS mutation primitives and Linux-qualified CC-06Xa artifacts; full CC-06Xb closure is not a bootstrap prerequisite; proposed run.py run --profile ctrs-storage --candidate asterinas |
| CC-06Xa | Consumer half of CC-06X: opt-in ctrs XFS data-disk or dedicated-volume mode, template/format selection, mount/options, geometry/growth, capacity/error handling, shutdown/recovery and export/restore | Owned and qualified in ctrs on the accepted Linux guest first; preserve ext4 rollback assets/data. Does not wait for Asterinas or full Apple integration. Freeze the resulting host/agent, XFS image and behavior for the kernel comparison. |
| CC-06Xb | Asterinas half of CC-06X: qualify the same XFS storage mode and a directly visible XFS worktree volume | CC-06Xa, CC-04, XF-11/13/14, CC-GP and required ARM/device functionality from CC-13B; not the full CC-G7 gate. Close the storage portion of CC-G3 with retained outputs/Linux readback; overlay backing alone does not prove Git's XFS fast path. |
| CC-05 | Exact agent vsock handshake, streamed layer install and fetch fallback, console and shutdown | After root/mount/data/cgroup, loopback and required TCP/UDP/vsock listener setup; run.py run --profile ctrs-agent --candidate asterinas closes CC-G1; bulk docker cp waits for lifecycle; full DHCP/DNS/publishing integration remains CC-11 |
| CC-07 | VZ virtiofs semantics, host-store LayerFetch, /proc/ctrs/fsnotify and bounded host/guest object lifetime | After relevant CC-04/06Xb and CC-13A devices; serialize shared VFS work; fetch/bind/watch/resource assertions preserve Linux reference behavior |
| CC-08 | Seccomp policy and cgroup device-BPF load/attach/enforcement | Separate filtered-denial and allowed-effect cases; run.py run --profile ctrs-policy --candidate asterinas; preexisting-node tests required |
| CC-09 | Network namespaces, bridges/veth, movement, addresses/routes and IPv6 forwarding | Namespace/process coordination with CC-03; independent low-level probes before full agent; run.py run --profile ctrs-network --candidate asterinas |
| CC-10 | nf_tables transaction validation and exactly the tables ctrs emits, with real packet-path effects | Core network primitives from CC-09; atomic replacement/refused-batch rollback and isolation; same network profile |
| CC-11 | DHCP, DNS, host relay guards, vsock publishing and port-clash/cleanup semantics | After CC-09/10 and working agent/transport; same network profile; VZ NAT behavior needs actual Mac |
| CC-12a | Native ARM64 musl/glibc services, Docker CLI, Compose and default/docker-container BuildKit | After CC-GA and CC-G1–G5; run.py run --profile ctrs-workload --candidate asterinas and the independent Docker comparison; CC-G6 |
| CC-12b | Extended kernel-feature workload and translated amd64/Rosetta | After native gates; tracked sub-slices for CC-G01–08 and CC-F13; explicit full-suite applicability; CC-G8 |
| CC-14 | Scoped normal-use replacement trial, volume export/restore and bounded reliability/growth run | After CC-G6/7; reuse ctrs's existing replacement trial and reliability workloads with frozen acceptance; CC-G12 inventory and CC-G9 gate; an unqualified replacement claim also requires CC-G8 |

**Ownership and integration.**
CC-01's harness writer owns profiles/adapters/locks and merges fixture contributions.
CC-02a/03 share clone and namespace files and run serially there.
Controller sub-slices in CC-02b may use disjoint files, with process/scheduler hooks integrated by one owner.
Before CC-05/07 product integration, qualify the narrow transport contracts
without waiting for XFS wherever the backend supports them. For virtiofs, cover
mmap coherence, host-side edits and notifications, inode lifetimes, errors and
teardown. For vsock, cover connection lifecycle, cancellation and reconnect.
This evidence does not replace the VZ or full ctrs product proofs.
CC-04/06X/07 share VFS/storage and serialize conflicting edits; XF owns active filesystem transactions.
CC-09/10/11 share networking and follow their dependencies.
CC-13A/13B own architecture/platform work and coordinate device hooks.
Syscall tables, common crate manifests and other globally shared files retain one integrating writer.
Do not describe CC-01–08 as automatically disjoint.

### Needs environment

| ID | Proof | Requirement |
| --- | --- | --- |
| CC-NE1 | VZ admission and complete Mac integration | Owned Apple Silicon Mac, unchanged ctrs VZ launcher, signed host artifact, isolated assets/roots and captured console/devices |
| CC-NE2 | Paired kernel semantics | Declared x86 or ARM QEMU machine with the required devices and qualified Linux image; ARM's current script returns before shared VSOCK/VIRTIOFS additions and needs an adapter |
| CC-NE3 | Docker/Compose/buildx effects | Owned ctrs/Linux and ctrs/Asterinas endpoints plus independent pinned Docker Engine 29 reference with its default containerd image store; exact CLI/Compose/buildx/BuildKit versions and OCI digests |
| CC-NE4 | Translated amd64 | Actual VZ Rosetta share on supported Mac, binfmt/interpreter behavior and translated workload/security fixtures |

For kernel performance attribution, use the same Mac, VZ device configuration,
signed ctrs host, per-architecture agent/initramfs, CPU/memory and cloned workload state.
Compare against ctrs's accepted patched Linux guest with Cached+Fsync.
Reuse ctrs's paired benchmark accounting after correctness;
Docker/OrbStack product comparisons remain a separate lane.
Do not score QEMU TCG or cross-VMM differences as a macOS kernel win.

### Execution boundary and non-goals

**After CC-D1 and CC-D2 are resolved:** repository-local feature branches and commits,
the pinned development environment, disposable guest images and declared qualification adapters.
Use the existing VZ/asset-selection path on an owned Mac.
Preserve stable protocol/record behavior, Linux rollback assets and user state.
CC-06X is an explicit cross-repository dependency for an opt-in XFS storage mode;
this repository's grant does not implement ctrs changes or migrate live data.
The current agent stays the reference until the separately qualified consumer change is available.

**Forbidden:** execution without CC-D1; pushing; issues, PRs or messages;
`.github/` edits; installing host packages; changing pinned toolchains or
images; running formatters; edits to the ctrs repository; force-push, rebase or
reset of `main`; touching another campaign's worktrees or processes; making a
fixture pass by patching ctrs.

**Non-goals:** changing ctrs's default kernel, rebuilding its host Docker API in Asterinas,
a new VMM, Kubernetes management, multi-tenant claims, Asterinas-only container images,
Docker Desktop/OrbStack changes, a second qualification system,
or literal replication of Linux's optimization internals.
These non-goals do not erase the extended workload inventory or ctrs's existing Docker replacement requirements.

### Reference

- [ctrs compatibility inventory](ctrs-compatibility.md): source dispositions, direct requirements, workload breadth and proposed proofs.
- [XFS worktree contract](xfs-worktrees.md): current source pins, git-build ABI/placement, honest sharing proofs and the XFS/ctrs device and format boundaries.
- [Pinned ctrs roadmap](https://github.com/joshuarli/ctrs/blob/8354088d8b19655f2b5f1b82b1075e568df0719a/docs/roadmap.md):
  D1–D3 ownership, historical integration receipt and replacement trial.
- [Pinned ctrs source](https://github.com/joshuarli/ctrs/tree/8354088d8b19655f2b5f1b82b1075e568df0719a):
  architecture/security/firewall docs, VZ construction, initramfs builder, agent and conformance tests.
- [Historical BCTL-84 report](https://github.com/joshuarli/bctl/blob/4877758aee1b87d5c67be91960635e6a67c516d7/docs/research/asterinas-compatibility.md)
  and [bctl roadmap](https://github.com/joshuarli/bctl/blob/4877758aee1b87d5c67be91960635e6a67c516d7/docs/roadmap.md):
  browser-specific evidence and the separate paused Asterinas phases.

## Later

- **OverlayFS timestamp copy-up errors:** propagate failures from `writable_real_object` in the timestamp setters. Add a regression that forces copy-up to fail and checks that the timestamp syscall returns the error.
- **VirtioFS timestamp setter errors:** return the host `setattr` error to the caller. Add a regression for a refused timestamp change so the syscall reports the failure.
- **Qualification input-copy hardening:** compare copied input hashes with the policy lock before boot, closing the narrow post-verify substitution window.
- **Probe toolchain reuse:** treat the dev-container digest as a probe build input when deciding whether a cached probe can be reused.
- **Regression programs that nothing runs:** `run.py regression-registry --platform x86_64-linux` marks 165 packaged programs with 297 test functions as `packaged_only`: no `run_test.sh` lists them. Of these, 218 functions are network tests. The qualification runner lists them only in that registry; a text search on 2026-12-23 found no profile that names one of the network programs. Decide for each program: add it to its `run_test.sh`, give it the network setup it needs, or delete it.
- **CI progression** (O3): kernel-mode unit tests ([ktest.yml](../.github/workflows/ktest.yml)) and the guest regression suite ([regression.yml](../.github/workflows/regression.yml)) run per change on hosted KVM. Next, add per-change manifest/parser controls; after G1, a bounded paired ext2/core suite on KVM; after G2, the ext4 short list and durability controls; scheduled longer runs. The regression guest has 1 CPU. A second one would let race tests prove something: overlay `mkdir`/`rmdir` against `openat2` with `RESOLVE_BENEATH` caught a missing check in every 2-second round with 4 CPUs, and never with 1 ([#41](https://github.com/laputa-systems/asterinas/pull/41)). Started by the owner with "fix ci".
- **Focused upstream adapters:** packetdrill, selected blktests, libdrm/IGT, libinput, minimized syzkaller reproducers, and full coverage-guided syzkaller integration, each admitted by a named failure class.
- **Newer-Linux discovery lane:** run profiles against the latest mainline, independent of the qualification reference.
- **Upstream fix review:** a process for reviewing new XFS and subsystem fixes for applicability, with no recurring task installed.

### Userspace device drivers

Start after the current XFS, VM compatibility, and lifecycle campaigns.
Framekernel drivers already use safe Rust. Driver processes allow the same
binary to qualify on Linux first, contain driver failures, and restart
independently. Keep device-specific code for Wi-Fi, USB classes, and the
Bluetooth host out of the kernel while preserving application-facing ABIs.
IOMMU-backed DMA isolation is required for either driver placement.

#### Device ownership and DMA domains

OSTD's x86 [DMA remapping](../ostd/src/arch/x86/iommu/dma_remapping/mod.rs)
maps untyped frames. Its `map` and `unmap` at lines 84 and 106 accept no device
identity. Initialization at lines 139–147 gives every PCI device the same
page table. A VFIO interface over that table would give drivers access to
one another's DMA mappings.

The first Asterinas change is exclusive device or IOMMU-group ownership
with a dedicated DMA domain. The kernel controls mapping, memory lifetime,
and revocation. Tie [interrupt remapping](../ostd/src/arch/x86/iommu/interrupt_remapping/mod.rs)
to the same ownership and teardown. Keep pages pinned until DMA is quiescent,
the mappings are removed, and IOTLB invalidation has completed. Quarantine a
device after a failed reset, prevent reassignment, and keep any memory it can
still reach pinned.

#### VFIO interface

Expose the subset of Linux [VFIO cdev](https://docs.kernel.org/driver-api/vfio.html)
and [iommufd](https://docs.kernel.org/userspace-api/iommufd.html) the reference
driver exercises. Require exclusive DMA ownership of the group, permit device
FD acquisition and binding to an I/O address space (IOAS), and track DMA
map/unmap and memory lifetime. Include access to permitted BARs and bounded
configuration space, eventfd interrupts, device reset, teardown, and
revocation. Exclude legacy containers, SR-IOV, migration, nested translation,
peer-to-peer DMA, and no-IOMMU mode.

Use [rust-vmm/vfio](https://github.com/rust-vmm/vfio/tree/45c7cc49878a0c4214fc4768dfbf5bd6bbf68acf)
(the cdev crate offers Apache-2.0 or BSD-3-Clause) and
[OpenVMM's `vfio_sys` cdev](https://github.com/microsoft/openvmm/blob/0ab7d711ff4eebbfadabf1849b94a7f12edbf79d/vm/devices/user_driver/vfio_sys/src/cdev.rs)
for the interface. Study [ixy.rs](https://github.com/ixy-languages/ixy.rs/tree/fd6e2fed9f3f824b26a033f080c89597695319c7)
and [`virtio-drivers`](https://github.com/rcore-os/virtio-drivers/tree/bb6b113829b0f6822127aa3bbd8cd80318ed565c)
(MIT) for driver structure. Keep
[uPCIe](https://github.com/safl/upcie/tree/94d75b2f6384ce0e90e4777d5fe9fc936b125f44)
and [`pci-driver` 0.1.4](https://crates.io/crates/pci-driver/0.1.4) as
secondary references. These are design references.

#### Qualification order

1. Drive one [QEMU EDU device](https://www.qemu.org/docs/master/specs/edu.html)
   with a Rust userspace driver on Linux under a pinned virtual IOMMU
   configuration. Record the device operations the driver needs.
2. Qualify OSTD ownership, device or group DMA domains, and interrupt
   remapping and revocation.
3. Run the same driver binary on Asterinas through the VFIO subset.
4. Use two devices to show that cross-domain DMA is denied, driver death
   revokes access, and a replacement driver starts without reboot after a
   successful reset. Exercise in-flight DMA at teardown and the failed-reset
   quarantine path against the memory lifetime and ownership rules above.
5. Qualify a real xHCI controller with a named Laputa consumer. Start USB
   qualification with virtual xHCI and a keyboard. Run xHCI in userspace
   over the ownership interface and evaluate
   [CrabUSB](https://crates.io/crates/crab-usb/0.12.1) or
   [Redox's userspace xHCI](https://gitlab.redox-os.org/redox-os/drivers/-/tree/20ffe4d7f4a85b7cc1f59495d7e6e355fed4cb06/usb/xhcid)
   for the Rust host path. Class services expose the ordinary interfaces used
   by Tinyland input and by block and audio consumers. Do not add usbfs.

[O7 Wi-Fi](#o7-wi-fi) remains the first intended product consumer when its
hardware-facing driver is available. xHCI is the first physical qualification
target. Later, ask whether one virtio driver implementation can run in
Linux userspace, Asterinas userspace, and in the kernel. The ownership work
does not require restructuring existing virtio drivers.

| Direction | Decision |
| --- | --- |
| [composefs-rs](https://github.com/composefs/composefs-rs/tree/40d68776839223194b4c9a91075eb8700a89c947) | Park. The kernel mount path adds EROFS and overlayfs and uses fs-verity for verified content. Revisit only for a measured Laputa generation cost. |
| [udevrs](https://crates.io/crates/udevrs/0.5.0) | Park while Laputa checks whether it can remove libudev. |
| [nusb](https://github.com/kevinmehall/nusb/tree/main/src/platform/linux_usbfs) | Optional application library on platforms that already provide its backend. Linux uses usbfs. |
| [TrouBLE](https://github.com/embassy-rs/trouble/tree/7bc1aea52117a454bf70919fd6281227357fc1f5) and [Sunstone](https://fuchsia.googlesource.com/fuchsia/+/refs/heads/compat/33/src/connectivity/bluetooth/sunstone/design_docs/0000_sunstone_high_level_design.md) | Watch. TrouBLE is an embedded LE-only host. Sunstone is the Rust rewrite of Sapphire's host stack. Revisit for a named Laputa workload once the device interface qualifies. |
| [detour](https://github.com/0x00-Community/detour/tree/94afb34ba6f88e05122559c7984e8df0e08e9ee0) | Watch. It is a Rust userspace GPU driver that uses kernel GPU ioctls. |
| General-purpose sound server | Reject. Qualify direct PCM for the current consumer. |
| Userspace boot-critical NVMe | Defer. Boot-critical storage stays in the kernel. |
| Full VFIO | Reject. Qualify only the cdev and iommufd subset above. |

## Later research: hardware-backed memory tagging (MTT / MTE)

Owner requested 2026-12-19; parked pending manual activation. Coordinate with
[Forge's memory-tagging feasibility track](https://github.com/laputa-systems/forge/blob/main/docs/research/meta-isa-memory-tagging.md) and Crabc.
After verifying the common x86 and vendor specifications, identify OS feature
negotiation, mapping and tag-storage lifecycle, fault delivery, thread context,
shared memory and virtualization obligations. Compare upstream Linux support;
use a conforming executable target and an isolated userspace fixture before
considering kernel tagging. Arm MTE is a separate comparator, not proof of x86
MTT. No new kernel feature, production policy or storage/qualification change
is authorized here; retain the current roadmap sequence and safety gates.
See the [Forge MTT archive and technical index](https://github.com/laputa-systems/forge/blob/main/docs/research/references/mtt/README.md) for the original specifications and page references.
