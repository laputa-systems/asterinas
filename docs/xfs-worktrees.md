# XFS worktree consumer contract

This is the source map and acceptance contract for the XFS-first direction in
[the roadmap](roadmap.md#sequence), not a second execution plan.
On 2026-12-03 the owner paused ext4 implementation and made writable XFS,
real reflink/CoW and git-build worktrees the primary storage target.
The roadmap owns sequencing, permissions, profile definitions and promotion.
This review changed documentation only; it ran no kernel or consumer tests.

## Audited inputs

| Repository | Source pin | Role |
| --- | --- | --- |
| [Asterinas](https://github.com/laputa-systems/asterinas/tree/fc079137d270656f0b13e31e151c059decb6a7a5) | `fc079137d270656f0b13e31e151c059decb6a7a5` | Current XFS implementation, device contract and accepted/parked qualification |
| [git-build](https://github.com/laputa-systems/git-build/tree/d67bfd2959086a52096295a5192e7f0c6ee284c7) | `d67bfd2959086a52096295a5192e7f0c6ee284c7` | Owned Git patch, packaged consumer and native parity corpus |
| [ctrs](https://github.com/joshuarli/ctrs/tree/22c6795271a915c86bd754e3211d822113085fb5) | `22c6795271a915c86bd754e3211d822113085fb5` | Future container-visible XFS mode and actual VZ storage boundary |

git-build's [roadmap](https://github.com/laputa-systems/git-build/blob/d67bfd2959086a52096295a5192e7f0c6ee284c7/docs/roadmap.md)
records published Git 2.56.0 archives and installed CoW worktree hooks on APFS Macs and Threadripper's XFS.
Those are consumer results on existing operating systems, not Asterinas results.
Do not combine one binary's results with another's identity.

### Frozen consumer (XF-00)

The x86-64 QEMU consumer is release
[`release-de7a318531a35ad7bca91afcb54b7963780eb931`](https://github.com/laputa-systems/git-build/releases/tag/release-de7a318531a35ad7bca91afcb54b7963780eb931),
built from source `de7a318531a35ad7bca91afcb54b7963780eb931`.
The audited pin `d67bfd2` differs from it only in `.gitignore`,
so the patch and test corpus at `de7a318` are the ones audited here.

| Artifact | SHA-256 |
| --- | --- |
| `git-2.56.0-x86_64-unknown-linux-musl.tar.xz` | `ff70781276799649fb691e195264197bb17b2255ac4b0977ce6b2a33ed8982e4` |
| `git-2.56.0-x86_64-unknown-linux-musl.manifest.json` | `af297712203b3c30eb4d17b74e0e63045a6d6040413c102b401bc941d50e2f48` |
| `SHA256SUMS` | `1078429787104626b1372670b0471fa6855495c4a6ac4f3d287c2ee6dc22e4e0` |

Tests come from `tests/cow-probe.c`, `tests/cow-blocks.c`, `tests/cow-fault.c` and `tests/cow-worktree.py` at `de7a318`.
XF-13 binds these hashes in `inputs.lock.json` when it creates the `xfs-worktrees` profile.
Moving to a later release is its own change with before/after evidence.

## The useful target

Run the unchanged packaged Linux-musl Git with donor checkout and destination worktrees
on the same directly visible guest XFS filesystem.
Require the native clone path to engage, then prove exact checkout behavior,
physical sharing and independent later mutations.
Run the same executable and fixture corpus on qualified Linux/XFS and Asterinas/XFS.

The patch's `supported_filesystem()` checks `statfs().f_type == XFS_SUPER_MAGIC`.
Donor selection additionally requires the same `st_dev` as the destination.
An overlayfs checkout does not satisfy the XFS check just because its upper directory is stored on XFS.
A Mac directory mounted through virtiofs also does not become XFS.
The initial fixture should therefore use a direct guest XFS mount.
The container integration should expose that filesystem through an XFS-backed named volume or explicit mount,
with donor and destinations inside it.
Host APFS cloning remains a separate platform path.

Source: [worktree-cow.patch](https://github.com/laputa-systems/git-build/blob/d67bfd2959086a52096295a5192e7f0c6ee284c7/patches/worktree-cow.patch).

## Current kernel boundary

The accepted `ae7a06366b244` baseline records 7/7 selected XFS reads,
4/4 recovery cases and eight offline repair checks.
It does not qualify writable XFS, arbitrary log recovery or reflink.

| Surface | Source evidence at the Asterinas pin | Required next proof |
| --- | --- | --- |
| Writable mount | `Xfs::open` rejects every read-write mount with EROFS | Separately locked experimental writer; ordinary mutation and durable recovery before promotion |
| Ordinary inode operations | Writes, metadata mutation, namespace and allocation operations are read-only | Journaled modes/owners/times, files/symlinks/special nodes, links/rename/unlink, allocation and remount behavior |
| Whole-file clone | Global FICLONE validates descriptors/access/filesystem identity, then returns EOPNOTSUPP | Real XFS mapping/refcount update, sharing witness and subsequent CoW isolation |
| Copy fallback | `copy_file_range` performs byte copying | Valid fallback behavior remains distinct from the native-sharing gate |
| Reflink feature bit | Fixtures enable reflink/rmapbt and the reader understands relevant format structures | Correct writable refcount/reverse-map and CoW behavior, including Linux-created shared extents |
| Recovery breadth | Current recovery refuses unlinked inodes and CoW staging; completed RUI handling is bounded | Recover every log form the writer emits, including interrupted CoW and final-reference cleanup |
| Block transport | XFS recovery requires atomic 512-byte home writes and a 1024-byte checkpoint; current capability comes from NVMe, not virtio block | XF-14's actual device-contract bridge before VZ promotion |

Sources: [XFS mount/recovery](https://github.com/laputa-systems/asterinas/blob/fc079137d270656f0b13e31e151c059decb6a7a5/kernel/core/src/fs/fs_impls/xfs/fs.rs),
[inode operations](https://github.com/laputa-systems/asterinas/blob/fc079137d270656f0b13e31e151c059decb6a7a5/kernel/core/src/fs/fs_impls/xfs/inode.rs),
[ioctl dispatch](https://github.com/laputa-systems/asterinas/blob/fc079137d270656f0b13e31e151c059decb6a7a5/kernel/core/src/syscall/ioctl.rs),
[recovery](https://github.com/laputa-systems/asterinas/blob/fc079137d270656f0b13e31e151c059decb6a7a5/kernel/libs/aster-xfs/src/recovery.rs)
and [device adapter](https://github.com/laputa-systems/asterinas/blob/fc079137d270656f0b13e31e151c059decb6a7a5/kernel/core/src/fs/fs_impls/xfs/device.rs).

## Consumer requirements

| Requirement | Consumer behavior | Proof and owning slice |
| --- | --- | --- |
| Filesystem identity and placement | XFS magic and same-device donor selection | Mount/identity probe plus a positive native-clone run on the direct XFS volume; XF-13 |
| Safe path lookup | `openat2` with RESOLVE_BENEATH and RESOLVE_NO_SYMLINKS; exclusive destination creation | Preserve symlink/escape/existing-destination refusals, including dangling links; XF-07/13 and shared VFS |
| Whole-file FICLONE | ioctl on destination FD with source FD; separate destination inode | Permissions, type, same-filesystem and failure semantics; shared extents and no hardlinks; XF-12 |
| FIEMAP | Native test compares physical extents and FIEMAP_EXTENT_SHARED | Truthful extents/flags tied to actual mappings and refcounts; XF-12 |
| CoW mutation | Clones initially share data while later writes remain independent | Write both directions, truncate, sparse/unwritten ranges, mmap/direct I/O, rename/unlink/final reference, ENOSPC rollback and interrupted CoW; XF-06/08/09/12 |
| Ordinary Git metadata | Executable bits, symlinks, timestamps through futimens, directory/lock/index operations | Raw inventory and first-status/index observations against ordinary checkout; XF-07/13 |
| Verified clone contents | Hash the private clone against the target blob; checkout conversions remain stock | Dirty/staged/deleted donor, source-change races, filters/encoding, ignored/untracked exclusion and SHA-1/SHA-256 cases; XF-13 |
| Explicit fallback | Unsupported/refused clones use ordinary checkout | Forced-failure and unsupported-placement cases preserve stock output; they cannot qualify native sharing; XF-13 |
| Concurrency and lifecycle | Bounded parallel clone/hash work, repeated worktree creation and removal | Threads/TLS/signals/FD lifecycle, bounded growth, interrupted creation and cleanup; XF-13 plus shared process/MM contracts |
| Durability and interoperability | Worktree and index state remain usable after the declared sync/restart contract | Independent Linux readback, selected application/crash cases and `xfs_repair -n` without repair; XF-11/13 |

Whole-file FICLONE is the initial consumer requirement.
FICLONERANGE, deduplication ioctls and unrelated filesystem breadth need their own demonstrated consumer;
they are not prerequisites invented for this workload.
Correctly writing Linux-created shared extents is required even before exposing a clone ioctl.

## Reuse the real consumer tests

The pinned [native clone probe](https://github.com/laputa-systems/git-build/blob/d67bfd2959086a52096295a5192e7f0c6ee284c7/tests/cow-probe.c),
[physical extent probe](https://github.com/laputa-systems/git-build/blob/d67bfd2959086a52096295a5192e7f0c6ee284c7/tests/cow-blocks.c)
and [parity suite](https://github.com/laputa-systems/git-build/blob/d67bfd2959086a52096295a5192e7f0c6ee284c7/tests/cow-worktree.py)
already distinguish real native sharing from a clean-looking ordinary checkout.
Use them through the existing qualification harness instead of constructing a second worktree test system.
Compile/package the helpers and interpreter in the controlled development environment;
guest acceptance does not require installing host packages, loop mounting or running mkfs inside Asterinas.
Attach an independently prepared, locked Linux-created XFS image as the test device.

Qualification requires all selected parity assertions, positive Trace2 verified-clone counts,
distinct inode identity, FIEMAP shared physical extents, byte/type/mode/symlink parity,
and mutations that stay private in both directions.
A byte-copy ioctl implementation, hardlink substitute, fabricated FIEMAP flag,
or silent stock-checkout fallback fails the native-sharing gate.

The [fault/race helper](https://github.com/laputa-systems/git-build/blob/d67bfd2959086a52096295a5192e7f0c6ee284c7/tests/cow-fault.c)
also uses seccomp tracing, ptrace syscall information/stepping and fork/clone/exec events,
`/proc/<pid>/fd`, `waitpid` with `__WALL`, and signals.
These are test-supervisor dependencies, distinct from Git's ordinary clone path.
If an assertion cannot execute, report its actual disposition and blocker.
An equivalent narrowly reviewed injection adapter may preserve the same race/assertion;
deleting the case or weakening its expected result is not acceptance.

Freeze the complete mkfs recipe, xfsprogs version, feature masks, geometry, UUID treatment and image hash.
`reflink=1` alone is not a full on-disk contract because other mkfs defaults vary.
Preserve the declared reflink/rmapbt features rather than formatting an easier image to hide writer gaps.
Run the selected native xfstests/pjdfstest corpus independently of the Git suite.
The old ext4 six-script/540-assertion results stay in their own historical record.

## Actual device and ctrs integration

XF-14 must define the actual target's ordering, atomicity, flush and error guarantees.
The current [block trait](https://github.com/laputa-systems/asterinas/blob/fc079137d270656f0b13e31e151c059decb6a7a5/kernel/core/comps/block/src/lib.rs)
defaults atomic-write support to false; the current XFS adapter cannot obtain it from virtio block.
Keep the existing atomic-NVMe recovery proof as a scoped result.
An unsupported capability must not be asserted merely to make a mount succeed.
Cached+Fsync, a guest restart and a host power-loss guarantee are different contracts.
This design work should proceed alongside the transaction writer, not wait until a VZ promotion attempt.

### Device contract diagnosis (XF-14, 2026-12-03)

This is a source reading of Linux v6.18 `fs/xfs/xfs_log_recover.c`, `xfs_log.c`, `xfs_log_cil.c` and `xfs_buf.c` and the Virtio 1.2 block section; no runtime test was involved.

| Guarantee | Linux 6.18 XFS relies on it | Asterinas at `ed218ee` |
| --- | --- | --- |
| Multi-sector atomicity | No. Log records are written non-atomically. | Yes. Recovery publishes a synthesized 2-sector unmount record with an atomic write. |
| Single-sector atomicity | Not for the log. Only implicitly for torn home metadata. | Yes. It refuses recovery unless every home sector is declared atomic. |
| FLUSH ordering | Yes. A checkpoint's first iclog carries PREFLUSH, so home writeback is durable before the tail moves. | Yes. |
| FUA | Requested, but emulated with a post-flush when the device lacks it. Virtio has no FUA. | Not modeled (P6). |

How Linux tolerates torn writes:

- **Log head.** Per-512-byte cycle stamps locate the head. `xlog_verify_head` then CRC-checks the last records, treats a failure as a torn write, and trims the head.
- **Recovery completion.** Nothing is published to mark recovery done. Replay is idempotent through LSN comparison, so a crash during recovery simply replays again.
- **Clean state.** A log is clean only when an intact unmount record sits at the head. A torn unmount record reads as dirty.

Virtio 1.2 makes a write stable only after a later completed FLUSH and promises no write atomicity. With FLUSH negotiated, it meets the contract Linux needs.

The VZ path therefore needs three changes, with no new device capability:

- CRC-verified head walk-back in `log::discover`. Done; see XF-14A in the [roadmap](roadmap.md#status).
- LSN-idempotent replay without the atomic recovery checkpoint.
- An unmount record written only at unmount, after a flush.

Torn single-sector home writes of objects the log does not fully cover remain a gap even in Linux. Resolve them by logging full images or by an explicit declared limit, never by asserting atomicity. Existing atomic-NVMe receipts stay valid within their declared model. A virtio claim needs new crash cuts that include torn-sector subsets of unflushed writes.

At the ctrs pin, the [guest mount/growth path](https://github.com/joshuarli/ctrs/blob/22c6795271a915c86bd754e3211d822113085fb5/crates/ctrs-init/src/linux/mod.rs)
mounts ext4 with `noinit_itable`, reads ext4 geometry and uses EXT4_IOC_RESIZE_FS.
The [host disk handling](https://github.com/joshuarli/ctrs/blob/22c6795271a915c86bd754e3211d822113085fb5/crates/ctrs/src/guest.rs)
also validates ext4 geometry.
Therefore the first Asterinas consumer proof is the direct XFS mount and packaged Git.
CC-06X then supplies an explicit opt-in ctrs XFS data-disk or dedicated-volume mode.

That consumer mode must name its template, format selection, mount options, capacity/geometry,
supported growth or clear refusal, shutdown/recovery, export/restore and rollback behavior.
Qualify the mode on the accepted Linux guest first.
Then compare Linux/XFS and Asterinas/XFS with identical ctrs host/agent and workload artifacts.
Retain the current ext4 assets and data; no implicit reinterpretation or in-place conversion is part of this campaign.
Any eventual user-data migration needs its own validated export/restore procedure.

CTRS-229/231/233 expose reclamation, host-capacity and journal/error-recovery problems in the existing runtime.
XFS reflinks reduce duplicated tracked-file allocation; they do not remove host ENOSPC or block-I/O failures.
Capacity reporting, discard/reclamation and checked recovery stay explicit runtime obligations.
The proposed XFS mode must not inherit an unchecked assumption that returning host ENOSPC becomes guest filesystem ENOSPC.
Source: [ctrs storage issues](https://github.com/joshuarli/ctrs/blob/22c6795271a915c86bd754e3211d822113085fb5/TODO.md).

## What existing performance evidence does and does not show

git-build's [quiet XFS qualification](https://github.com/laputa-systems/git-build/commit/fe4b072a0b13a4922e73e169c22c8b18cea8722c)
records three paired rounds per repository on an XFS loop image:

| Workload | Stock checkout | Owned CoW checkout |
| --- | --- | --- |
| Zig added space | 289,636 KiB | 14,256 KiB |
| Zig creation | 0.871 s | 1.209 s |
| Zig first status | 0.393 s | 0.021 s |
| Rust added space | 477,672 KiB | 46,784 KiB |
| Rust creation | 1.707 s | 1.567 s |
| Rust first status | 0.334 s | 0.071 s |

These support large allocation savings and cheaper first status in those runs;
creation was not faster for every repository.
They are Linux/XFS evidence for the consumer, not Asterinas predictions.
The later [parallel prehash experiment](https://github.com/laputa-systems/git-build/commit/08ff4764f19d156c89d04b56987dba38fae75ffd)
is explicitly exploratory busy-host data and is not a new gate.

The git-build roadmap also records an APFS ctrs-lane checkout using 17.63 MiB ordinarily
and 0.67 MiB with CoW, followed by 138.98 MiB of generated build/test output.
Tracked-file sharing does not solve that separate output/cache lifecycle.
For future Asterinas measurements, report creation time, first-status time,
actual allocated space, CoW growth after edits and cleanup separately.
Verify useful output before timing, and use paired hardware-virtualized runs for product claims;
QEMU TCG remains semantic diagnosis.
