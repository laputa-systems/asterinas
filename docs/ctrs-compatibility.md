# ctrs guest-kernel compatibility inventory

This is the source inventory for the [ctrs compatibility campaign](roadmap.md#ctrs-compatibility).
The inventory records source evidence and proposed proofs.
The roadmap's current Status governs execution; the dated source rows below retain their original scope.
The 2026-12-03 XFS-first direction supersedes the active ext4 integration plan.

## Audited inputs and evidence

Source review on 2026-11-28 used:

- [ctrs `8354088d8b19655f2b5f1b82b1075e568df0719a`](https://github.com/joshuarli/ctrs/tree/8354088d8b19655f2b5f1b82b1075e568df0719a).
- [Asterinas `c16f485fe60f77ce908630b7ee2e0060507bb495`](https://github.com/laputa-systems/asterinas/tree/c16f485fe60f77ce908630b7ee2e0060507bb495).
- [bctl `4877758aee1b87d5c67be91960635e6a67c516d7`](https://github.com/joshuarli/bctl/tree/4877758aee1b87d5c67be91960635e6a67c516d7), for the earlier BCTL-84 fixtures and report.

In ctrs citations, `linux/` means `crates/ctrs-init/src/linux/`.
In Asterinas citations, `syscall/`, `process/`, `security/`, `net/` and `fs_impls/`
mean paths under `kernel/core/src/` (with `fs_impls/` under `fs/`), unless a full path is given.
Function names and paths are the source locators.
Additional shorthand follows the same tree: namespace/ is under process/,
vfs/ under fs/, and overlayfs/, cgroupfs/ and procfs/ under fs/fs_impls/.

The initial source review did not run ctrs on Asterinas.
BCTL-84's report used a debug x86 build of fork `388bb192`; its browser-oriented 29-pass/14-fail table
and 12 blocked zygote checks are historical, not current ctrs or ARM64 evidence.
User/PID namespaces and seccomp now have implementations; do not carry their old absence forward.

## XFS-first direction, 2026-12-03

The owner paused Asterinas ext4 implementation and made writable XFS plus git-build CoW worktrees the primary storage target.
The [XFS worktree contract](xfs-worktrees.md) records the current audit at
Asterinas `fc079137d270656f0b13e31e151c059decb6a7a5`,
ctrs `22c6795271a915c86bd754e3211d822113085fb5` and
git-build `d67bfd2959086a52096295a5192e7f0c6ee284c7`.
No runtime was executed for this priority change.

- Current XFS is read-only with scoped log recovery; FICLONE has no working backend.
  Reflink-enabled fixture bits and successful recovery are not writable or CoW qualification.
- Git's Linux fast path requires XFS visible through statfs and donor/destination on the same device.
  Use a direct guest XFS mount or XFS-backed named volume; an overlayfs root or Mac virtiofs bind does not meet that check.
- Current XFS recovery also requires atomic 512-byte home writes and a 1024-byte checkpoint.
  The current NVMe adapter supplies that capability; virtio block does not.
  XF-14 must bridge the actual device contract before VZ promotion.
- Current ctrs mounts ext4, reads ext4 geometry and uses the ext4 growth ioctl.
  CC-06's unchanged-agent ext4 path is paused.
  CC-06X separately defines an opt-in XFS data-disk or dedicated-volume mode and its lifecycle.
  Qualify that consumer change first on Linux, then compare identical new host/agent artifacts on Linux/XFS and Asterinas/XFS.
- Preserve all ext4 source, recorded failures and Linux rollback state.
  Existing ext4 inventory rows remain historical requirements, not automatic XFS passes or active implementation instructions.
  The current ctrs Linux guest is 7.3.7 and protocol is 12; the November 28 assets and D1–D3 summary are historical.
  Re-pin deployed artifacts and the independent Docker reference before new runs.

## Discovery findings

The ctrs source checkout advanced to [`12c7a7c43bc14c0642d059b32d62508e0cd9f491`](https://github.com/joshuarli/ctrs/tree/12c7a7c43bc14c0642d059b32d62508e0cd9f491). D1–D3 remain open there. The signed host binary used for diagnostic VZ admission has a recorded SHA-256 and its source revision remains unverified. The [VZ readiness matrix](../test/qualification/ctrs-vz/README.md) records the observed device and boot boundaries, exact guest hashes, and replay commands.

The paired `effects` run `20261128T204820Z-b5d9b35811d7` used a pinned Linux 6.18.65 x86-64 reference and Asterinas under QEMU TCG. Linux passed all five cases. Asterinas failed all five with zero run or teardown errors. The companion control suite detected 145 of 145 mutations and controls. Run `python3 test/qualification/run.py run --profile effects --candidate asterinas` to repeat the comparison.

| Area | First blocker | Smallest implementation or diagnostic slice |
| --- | --- | --- |
| VZ entry | A bare probe with the candidate's header offset observed entry at `0x70200000`, EL1 and valid FDT magic. Asterinas checks `0x40200000`, within VZ's PCI ECAM window. | Derive early physical placement from the loaded image and map it before enabling the MMU. Qualify the same ARM64 Image on QEMU and VZ. |
| VZ devices | Linux observed modern PCI virtio console, block, entropy, network, two filesystem functions, vsock and balloon. ARM PCI is absent in Asterinas. | Enumerate the observed ECAM host and enable modern virtio PCI for console and block first. Extend the same device path to the other required devices after those two are observed. |
| ARM64 clone ABI | The native legacy-clone probe passed TLS, child-TID set and clear, and futex wake on Linux VZ. All four failed on Asterinas QEMU while the child still ran and exited. | Decode TLS and child-TID arguments in the ARM64 legacy clone entry. Keep the shared clone3 ABI and rerun the same fixture before qualifying the complete ARM64 matrix. |
| Atomic cgroup placement | `syscall/clone.rs` ignores the cgroup target. The candidate created a child for an invalid FD and the valid child failed the initial membership check. | Parse `CLONE_INTO_CGROUP` at its full width, validate the FD before creating a child, and establish membership before the child becomes runnable. |
| Memory | `fs_impls/cgroupfs/controller/memory.rs` exposes a read-only `memory.max` placeholder. Writing the limit returned `EIO` and the workload never ran under it. | Add anonymous memory charging and a hard-limit rejection or cgroup OOM path, then require a paired OOM outcome with accounting. |
| Freezer | The cgroup event printer reports a constant zero. Opening `cgroup.freeze` failed with `ENOENT`. | Stop and resume tasks in one leaf cgroup and report completion only after its tasks are frozen. Require the paired heartbeat to stop and resume. |
| Network namespace | `unshare(CLONE_NEWNET)` returned `EINVAL`. The candidate never exercised the child namespace's loopback and bind paths. | Give a new namespace its own loopback and socket bind state. Prove listener isolation before adding bridges and veth. |
| nf_tables | The `NETLINK_NETFILTER` socket returned `EAFNOSUPPORT`. Linux committed an IPv4 table and chain and rejected a later batch without changing either. | Add the netfilter socket and an atomic table-and-chain transaction with refusal and rollback. Rule expressions and packet effects remain part of CC-10. |

The QEMU reference establishes Linux behavior for these probes. Kernel substitution still requires the same ctrs host and agent on both guests. Docker product compatibility still requires the independent Docker reference and the applicable D1–D3 rows.

| Status | Meaning |
| --- | --- |
| `present` | A source implementation exists. The complete behavior is not qualified. |
| `partial` | Some implementation exists; the named semantic gap remains. |
| `absent` | The required behavior has no implementation at the audited pin, even if names or placeholder files exist. |
| `unverified` | Source inspection did not settle the behavior, or it is an end-to-end property requiring measurement. |
| `blocked` | The proposed proof cannot complete until the named dependency is available. This is not a pass. |

Rows distinguish direct agent requirements, workload requirements and reference optimizations.
A named Linux patch or internal constant is not automatically an ABI requirement.
Every qualified row needs identified binaries, architecture, machine configuration, inputs,
a valid Linux reference and the actual observed effect.
The [qualification rules](roadmap.md#qualification-rules) apply.
Missing fields that ctrs converts to zero, ignored xattr errors and successful API responses
must not be mistaken for correct resource accounting, retained metadata or enforced policy.

## Contract layers

ctrs implements its own Docker Engine API and container runtime.
Its production path does not delegate to dockerd, containerd or runc.
On macOS, the host daemon normally runs as the login user and
Virtualization.framework (VZ) runs one guest kernel with a root `ctrs-init` and many containers.
On Linux, ctrs runs its root agent on the host kernel without a VM;
that native backend is not an Asterinas VM runner.

| Layer | What ctrs supplies | What the kernel must do |
| --- | --- | --- |
| Host engine | Docker API, registry/image records, Compose/buildx integration and VZ configuration | Preserve the guest ABI and protocol; host API defects remain ctrs work |
| Agent | Statically linked musl `ctrs-init` as PID 1 | Process, cgroup, mount, signal, security and socket semantics |
| Initramfs | Custom uncompressed newc CPIO with `/init`, directories and `/dev/console` | Unpack it, honor `rdinit=/init`, retain console FDs through the agent's tmpfs root switch |
| Container | `clone3` into mount/PID/UTS/IPC/cgroup and usually network namespaces, plus a cgroup fd; `pivot_root` and `execve` | Atomic placement, isolation, lifetime, reaping and credentials; no default `CLONE_NEWUSER` at this ctrs pin |
| Image store | OCI blobs over vsock, unpacked by the agent | overlayfs, xattrs/capabilities, hard links, symlinks and whiteouts |
| Network | Hand-built rtnetlink and nf_tables messages | Per-container network namespaces, bridges/veth, routing, filtering/NAT/conntrack and vsock |
| Data disk | Historical/current ctrs ext4 mode; proposed CC-06X XFS mode with explicit format and geometry | Qualify the selected exact format, mount/growth and recovery contract; current ext4-specific agent does not accept an XFS image unchanged |
| Mac shares | VZ virtiofs plus host notifications forwarded by ctrs | Correct contents, ownership, permissions, inotify and bounded resource lifetime |
| Workloads | Native ARM64 musl/glibc OCI images, BuildKit and developer services | Their exercised Linux ABI, including multithreading; translated amd64 is a separate gate |

Sources: ctrs `AGENTS.md`, `crates/ctrs-vmm/src/apple.rs`,
`xtask/src/main.rs::guest` and `linux/container.rs`.

## Two independent compatibility claims

1. **Kernel substitution:** identical ctrs host and per-architecture `ctrs-init` artifacts
   on the accepted, patched ctrs Linux guest versus Asterinas.
   For the planned XFS mode, qualify the ctrs consumer change on Linux first,
   then use the same XFS format and host/agent artifacts on both kernels.
   This identifies kernel and platform differences without conflating them with a filesystem-mode change.
2. **Docker compatibility:** those user-visible ctrs workflows versus a pinned Docker Engine 29
   with its default containerd image store on qualified Linux,
   with the relevant macOS boundary checked on the same Mac.
   A behavior that is wrong in both ctrs configurations is not compatible.

The [current ctrs Docker replacement campaign](https://github.com/joshuarli/ctrs/blob/8354088d8b19655f2b5f1b82b1075e568df0719a/docs/roadmap.md#campaign-docker-replacement-compatibility)
owns D1 (resource/options semantics), D2 (buildx/image store) and
D3 (Compose, clients and the compatibility table).
Asterinas does not fix ignored API options or exporter translation in the host.
Reference dockerd may run in ctrs's devbox on the qualified Linux baseline;
running the oracle only on Asterinas would make it share the candidate's kernel defects.
Keep known ctrs failures visible and re-pin after its fixes land.

## Isolation and rollback

Use separate `CTRS_GUEST_DIR`, `CTRS_DATA_DIR`, `CTRS_STATE_DIR` and `CTRS_SOCKET`
for each owned experimental engine.
The existing `CTRS_GUEST_DIR` override selects kernel/initramfs assets;
a new runtime plugin abstraction is not an initial prerequisite.
Freeze the selected Image, initramfs, disk seed, host binary and device configuration.
Do not replace assets beneath a running VM.

Start with disposable data disks; never attach the user's live Linux disk to the experimental writer.
Retain the accepted Linux kernel, original disk and records for rollback.
Storage interoperability is proved on clones with offline validation and Linux readback,
not by converting or repairing the original in place.
Preserving wire and disk formats does not establish that two kernels can safely share live state.
User containers, builders, Docker contexts and shared daemons are outside the experiment.

## A. Process creation, namespaces, and session setup

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-A01 | `clone3` with `CLONE_INTO_CGROUP` places the child in the target cgroup before it runs; invalid targets create no child | `linux/sys.rs::clone3`, `linux/container.rs` | `partial`: `syscall/clone.rs` logs and ignores `cgroup`; converting flags to `u32` also drops the high `CLONE_INTO_CGROUP` bit | Child reports its cgroup before allocating/forking; verify separate charges, ancestor limits and invalid-fd rollback |
| CC-A02 | Workload-created user namespaces, uid/gid maps and setgroups policy; not a default ctrs container requirement | `linux/container.rs` default clone flags omit `CLONE_NEWUSER` and apply ordinary setgroups/setgid/setuid; nested-runtime/workload fixtures must name their need | `present`: `process/namespace/user_ns.rs` and procfs map files exist; complete isolation and mapping remain unqualified | Explicit nested unshare/clone and map-write fixtures, including denied mappings; `docker run -u` alone is not proof |
| CC-A03 | `CLONE_NEWPID` with reaping of orphans and PID 1 signal rules | `linux/pid1.rs`, `linux/container.rs` | `present`: `namespace/pid_ns.rs` implements the namespace graph; PID 1 semantics need a paired probe | `--init` with a program that ignores SIGTERM; orphan reaping |
| CC-A04 | `CLONE_NEWNET` per container, with `setns` on exec | `linux/container.rs`, `linux/netlink.rs:in_netns` | `absent` as isolation: `net/net_ns.rs` exposes only `get_init_singleton()`; `setns` is dispatched | `docker run --network none`, two containers with the same subnet |
| CC-A05 | `CLONE_NEWNS` and private mount propagation at `/` | `linux/container.rs`, `linux/sys.rs:mount` | `present`: `namespace/nsproxy.rs` handles `CLONE_NEWNS`; `vfs/path/mount_namespace.rs` owns mount namespaces | `--privileged` mount followed by a host-side check that the mount did not propagate |
| CC-A06 | `CLONE_NEWUTS`, `CLONE_NEWIPC` and `CLONE_NEWCGROUP` with isolated resources | `linux/container.rs` clone flags; namespace-mode options also belong to ctrs D1 | `partial`: namespace objects exist, but `ipc/ipc_ns.rs` manages only SysV semaphores; SysV message queues/shared memory and semaphore permission checks remain incomplete | Hostname visibility, cgroup roots, semaphore permissions and independent IPC fixtures; do not count an empty namespace as resource isolation |
| CC-A07 | `prctl(PR_SET_NO_NEW_PRIVS)` and `PR_CAPBSET_DROP` before dropping uid | `linux/container.rs` | `present`: `syscall/prctl.rs` | `conformance/seccomp/run.sh` |
| CC-A08 | uid, gid, supplementary groups, and capability set transitions before `execve` | `linux/container.rs`, `linux/hostopts.rs` | `present`: `capset`, `setuid`, `setgid`, `setgroups` are dispatched; namespace-scoped capability checks need a probe | `docker run --user`, `--group-add`, `--cap-add`, `--cap-drop` |
| CC-A09 | `signalfd4` plus `waitpid` for child exit, and `sigtimedwait` for shutdown | `linux/agent.rs` | `present`: `syscall/signalfd.rs`, `signalfd4` in the dispatch table | `docker stop`, SIGTERM and SIGKILL paths in `conformance/failure.sh` |
| CC-A10 | `fork` for `docker cp` children and PTY allocation for `docker exec -t` | `linux/copy.rs`, `linux/sys.rs:open_pty` | `unverified`: fork exists; PTY master behavior under Asterinas needs a probe | `docker cp` both directions, `docker exec -it` |
| CC-A11 | PTY ioctls `TIOCSPTLCK`, `TIOCGPTN`, `TIOCSWINSZ` and `TIOCSCTTY` | `linux/sys.rs::open_pty`, `linux/container.rs` controlling-terminal setup | `present`: handlers in `kernel/core/src/device/pty/`, `device/tty/mod.rs` and `process/process/terminal.rs`; lifecycle unqualified | `docker exec -it`, attach, resize, foreground signals, disconnect and exit/reap |
| CC-A12 | `openat2` with `RESOLVE_IN_ROOT` and `RESOLVE_NO_MAGICLINKS`, plus `O_PATH` descriptors through `/proc/self/fd/N` | `linux/fsview.rs`, `linux/inroot.rs` | `present`: `syscall/open.rs` parses `IN_ROOT` and `NO_MAGICLINKS`; `O_PATH` exists in the file layer | Absolute symlinks in an image cannot resolve outside the root |
| CC-A13 | `/proc/<pid>/task`, `status`, `stat`, `statm`, `fd`, `cgroup`, `ns` and `/proc/self/fd` | `linux/cgroup.rs`, `linux/fsview.rs`, `linux/copy.rs` | `partial`: procfs has task files, including `uid_map` and `gid_map`; the full path set needs a probe | `docker top`, `docker cp`, `docker inspect` |
| CC-A14 | `clock_gettime(CLOCK_BOOTTIME)` for timestamps; permitted `clock_settime` behavior | `linux/sys.rs::boottime_ns`, `docs/security.md` | `present`: `syscall/clock_gettime.rs` uses `BootTimeClock`; clock_settime is dispatched; privilege and suspend behavior remain unqualified | Monotonic stats timestamps, permitted/refused clock changes and macOS sleep/wake checks |

## B. Root filesystems, images, and storage

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-B01 | overlayfs lower/upper/work directories, multiple lower layers and writable copy-up | `linux/container.rs` overlay mount | `partial`: `fs_impls/overlayfs/fs/mount/options.rs` parses multiple lowers and mount code handles whiteouts/private xattrs; complete image semantics unqualified | Two-layer image with overwrite/delete/rename, opaque directories, hard links and copy-up; verify merged contents |
| CC-B02 | OCI whiteout extraction uses char `0:0`; overlay must also create and consume its own upper whiteouts | `linux/layers.rs`, `linux/copy.rs` | `partial`: `overlayfs/fs/mount/capabilities.rs` probes char and private-xattr forms, but an internal alternative does not waive the agent's `mknod` requirement on the data filesystem | Extract an OCI deletion layer, inspect the char node and hidden file, then delete a lower file, commit/reload and `docker cp` the result |
| CC-B03 | OCI pax xattrs in supported user/trusted/security/system namespaces and overlay opaque-directory metadata | `linux/layers.rs::pax_xattrs` and `set_pax_xattr` | `partial`: overlay private xattrs exist; ext4 rejects `system.*` and metadata-checksummed-image xattr editing at this pin | Read retained attributes and execute capability/ACL checks on regular files; successful unpack is insufficient because ctrs ignores lsetxattr errors |
| CC-B04 | `lsetxattr` never follows the final symlink; unsupported symlink attributes may be refused without changing the target | `linux/layers.rs::symlink_entry_xattrs_do_not_follow_the_link` | `present` no-follow path handling in `syscall/setxattr.rs`; exact symlink/capability results remain unqualified | Victim target retains neither injected user attribute nor capability; regular file retains supported attributes; do not require capabilities on symlinks |
| CC-B05 | `pivot_root(".", ".")` with the old root stacked and detached | `linux/container.rs` | `present`: `syscall/pivot_root.rs` is dispatched; exact stack semantics need a paired run | `docker run` with a minimal rootfs |
| CC-B06 | Bind mounts with `MS_BIND`, `MS_REC`, `MS_REMOUNT`, `MS_RDONLY`, `MS_PRIVATE`, and `noexec`, `nosuid`, `nodev`, `noatime` | `linux/container.rs` | `unverified`: mount flags exist but the propagation and remount matrix was not probed | `docker run -v`, `:ro`, `--read-only`, `--privileged` |
| CC-B07 | proc, sysfs, devpts/newinstance, tmpfs shm, mqueue and cgroup2 mounts, with their actual isolation semantics | `linux/container.rs` default mounts; `linux/mod.rs::mount_kernel_filesystems` | `partial`: procfs/sysfs/tmpfs/devpts/cgroupfs exist; mqueue filesystem and message-queue syscalls are absent | Default startup plus per-mount behavior; expose ignored/failed optional mounts rather than treating container startup as coverage |
| CC-B08 | Device nodes through `mknod`/`mknodat`, including character devices and the container's `/dev` | `linux/sys.rs:mknod`, `linux/container.rs` | `unverified` | Device cgroup probe in `conformance/seccomp/run.sh` |
| CC-B09 | Writable exact ctrs ext4 data template, `noinit_itable` mount option, xattrs/ACLs and recoverable layers/volumes/roots | `xtask/src/main.rs::disk`, `linux/mod.rs::data_dirs`, `docs/architecture.md` | `partial`: default mounts are read-only; separate `ext4_rw_experimental` writes remain behind open LC-14–LC-25 gates; system xattrs/ACLs and normal checksummed xattr edits are known gaps | Record template hash, e2fsprogs version, feature bits and geometry; qualified LC storage plus retained layer/volume contents, fsck and Linux readback on output clones |
| CC-B10 | `BLKGETSIZE64`, conditional `EXT4_IOC_RESIZE_FS`, `syncfs` and post-growth geometry validation | `linux/mod.rs::grow_data_filesystem`; growth occurs only when device capacity exceeds filesystem size | `absent` online ext4 resize ioctl implementation; block-capacity behavior still needs a probe | Unchanged-size boot, larger-device growth, refusal of a shortened device, writes/remount after growth and independent geometry/fsck checks |
| CC-B11 | Read-write VZ virtiofs shares: create/open/read/write/rename/unlink, flush/close, attributes, locking and mmap coherence | `crates/ctrs-vmm/src/apple.rs`; `guest/kernel/patches/0003-0011` are reference adaptations | `partial`: virtio filesystem device and client exist; actual VZ server behavior remains unqualified | Bind a host directory and check contents/permissions from both sides, including open files and failures; qualify semantics without prescribing Linux patch internals |
| CC-B12 | Host edits reach guest contents and inotify through the unchanged agent endpoint `/proc/ctrs/fsnotify` | `linux/fsnotify.rs` opens this file and discards notifications after an open error; `tests/watch-recovery.sh` | `absent`: no endpoint; virtio filesystem config also explicitly lacks notification support | Host create/edit/delete/rename, negative-cache invalidation, watch retention and overflow/rescan recovery; generic FUSE_NOTIFY alone does not implement the agent endpoint |
| CC-B13 | Bounded Mac helper FD/memory and guest live-object growth during large bind traversals, with correct reclamation | `tests/fuse-inode-bound.sh`, `tests/watch-recovery.sh`; Linux uses a 65,536-inode default and LRU pruning | `unverified` resource bound; matching the Linux constant or algorithm is not required | Preserve readback, held-open files and watches, bound host resources and demonstrate recovery; declare any adapter for Linux drop_caches without weakening assertions |
| CC-B14 | Correct cache visibility, flush/close ordering and permission/capability invalidation; evaluate optimizations separately | `guest/kernel/patches/0007-0011`: negative caching, skipped FLUSH, async RELEASE, directory-attribute reuse and S_NOSEC | `unverified` behavioral equivalence; these five Linux mechanisms are reference optimizations, not mandatory Asterinas implementations | Paired correctness/close/fsync/coherence tests, then W12/W13 measurements; notification correctness precedes longer negative caching |
| CC-B15 | `statfs`, `fstat`, hard links, `splice`, and `du -x` semantics over layered storage | `linux/usage.rs`, `linux/copy.rs` | `unverified` | `docker system df`, `docker cp`, `du -x` on a volume |
| CC-B16 | Observed ownership, chown and access behavior across the Mac share, guest and container root/nonroot identities | `linux/container.rs` uses ordinary credential switching; the user-namespace mapping claim in ctrs `docs/security.md` is not supported by that source | `unverified`: user namespace support does not establish VZ host-share UID mapping | Read/write/chown as container root and explicit uid/gid, verify host ownership and permissions, and test denied access |

## C. Resource control and observability

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-C01 | Enforced `memory.max`, `memory.swap.max` and accurate `memory.current` | `linux/cgroup.rs::apply_limits` and `stats` | `absent` behavior: `cgroupfs/controller/memory.rs` only declares a few attributes; reads/writes return AttributeError; current/swap attributes are absent | Real charge/limit tests per container and ancestor, update-under-load and recovery; a written filename is not enforcement |
| CC-C02 | `memory.stat` anon/shmem/kernel components and inactive_file accounting | `linux/cgroup.rs::held` and `stats` | `absent` attribute implementation: memory.stat is declared but reading it fails | Allocate/touch anonymous and shared/file memory; observe nonzero attributable counters and release; missing values must not count as zero usage |
| CC-C03 | `memory.events` oom_kill and an actual cgroup-limit OOM kill | `linux/cgroup.rs::oom_killed`, `conformance/failure.sh` | `absent` memory-controller charging, limit and event behavior | Allocate beyond a disposable container limit; check correct victim, exit/OOMKilled, sibling survival and no leaked charges |
| CC-C04 | `cpu.max` and `cpu.weight` enforced in scheduling, not only stored | `linux/cgroup.rs` | `absent`: `controller/cpu.rs` says `cpu.weight` and `cpu.max` are accepted but not enforced | Two competing containers with fixed shares and quotas |
| CC-C05 | `pids.max`/current count threads as well as processes, with hierarchy and exit/failed-clone rollback | `linux/cgroup.rs`; Linux cgroup v2 PID controller counts TIDs | `partial`: `process/clone.rs` charges process creation but not its CLONE_THREAD branch; migration bypass in pids.rs is intentional Linux behavior | Bounded process and thread exhaustion, ancestor limit, concurrent exits and failed-creation rollback; no unbounded fork bomb |
| CC-C06 | `cgroup.freeze` and cgroup.events reflect actual stopped/resumed execution within a bounded wait | `linux/cgroup.rs::freeze` | `absent` freezer behavior: `cgroupfs/systree_node.rs` reports zero freeze/frozen state and has no working freeze write path | Visible workload progress stops on pause, resumes on unpause, and lifecycle/error behavior matches Linux under load |
| CC-C07 | CPU usage/user/system accounting and io.stat read/write bytes | `linux/cgroup.rs::stats` | `partial`: CPU counters are implemented and charged; no I/O controller or io.stat implementation exists | Known CPU and block-I/O workloads produce attributable counter changes; absent I/O fields are not zero work |
| CC-C08 | `cgroup.procs` and nested cgroup directories for `docker top` | `linux/cgroup.rs` | `partial`: cgroup hierarchy exists; the file interface needs a probe | `docker top` with children in nested cgroups |
| CC-C09 | Guest memory-pressure observability: `/proc/pressure/memory` full avg10 and `/proc/vmstat` oom_kill | `linux/cgroup.rs::memory_trouble` silently substitutes zero when unavailable | `absent` requested paths/fields: procfs has no pressure entry and vmstat exposes only paging/swap counters | Controlled memory pressure and OOM events produce signals; report lack of observability explicitly |
| CC-C10 | `/proc/stat` CPU ticks and `sysconf(_SC_NPROCESSORS_ONLN)` matching the guest vCPU count | `linux/cgroup.rs` | `unverified` | `docker info` and `docker stats` CPU totals |
| CC-C11 | `--ulimit` through `setrlimit`/`prlimit64`, with `CAP_SYS_RESOURCE` for raising hard limits | `linux/hostopts.rs` | `unverified` | `docker run --ulimit nofile=...` |
| CC-C12 | Namespaced sysctls under `/proc/sys` for net, IPC and UTS, and rejection in the host namespace | `linux/hostopts.rs` | `unverified`: net namespaces are absent, so the net sysctl case cannot pass before CC-A04 | `docker run --sysctl` and a rejected host-namespace write |

## D. Security policy

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-D01 | `seccomp(SECCOMP_SET_MODE_FILTER)` with classic BPF and `SECCOMP_FILTER_FLAG_SPEC_ALLOW` | `linux/seccomp.rs`, `docs/security.md` | `present`: `security/seccomp` installs classic BPF filters and accepts `SPEC_ALLOW` | `conformance/seccomp/run.sh` |
| CC-D02 | Filter inheritance across `fork`, `clone`, `clone3` and `execve`, and `TSYNC` where used | `docs/security.md` | `present`: inheritance and TSYNC are implemented in `security/seccomp`; the ctrs filter needs a paired run | `seccomp`, `seccomp_arch`, and `seccomp_policy` fixtures |
| CC-D03 | Capability-dependent seccomp denials for the syscall classes emitted by ctrs | `linux/seccomp.rs`, `conformance/seccomp/run.sh` | `present` policy evaluation before syscall dispatch in `syscall/mod.rs`; absent bpf/io_uring handlers do not prevent a filter from returning EPERM | Exact denied errno/action plus separate allowed-effect probes for relaxed/unconfined cases; !=EPERM or ENOSYS is not proof an allowed operation works |
| CC-D04 | `clone3` returns ENOSYS without `CAP_SYS_ADMIN` so libc falls back to `clone`, and `clone` rejects `CLONE_NEW*` | `linux/seccomp.rs` | `unverified` | architecture and clone fixtures |
| CC-D05 | `socket(AF_VSOCK, ...)` returns `EAFNOSUPPORT` for every container, including `--privileged` | `linux/seccomp.rs`, `docs/security.md` | `unverified`: vsock socket support exists in `net/socket/vsock`, but the filter interaction was not probed | `conformance/seccomp/run.sh` vsock rows |
| CC-D06 | io_uring syscalls return EPERM under ctrs boundary filters, including seccomp=unconfined | `linux/seccomp.rs` always-installed boundary filter | `unverified` ctrs policy result; filtering precedes dispatch, so missing io_uring implementation does not itself fail this denial | Boundary-only filter fixtures with exact errno; unfiltered availability is a distinct workload requirement |
| CC-D07 | No-new-privileges before credential drop; filter installation otherwise needs appropriate CAP_SYS_ADMIN | `linux/container.rs`, `linux/seccomp.rs` | `present`: `security/seccomp/install.rs::check_install_permission` checks NNP or capability in the owning user namespace | Unprivileged refusal and authorized installation, plus fork/exec/credential-transition cases |
| CC-D08 | Device cgroup: `BPF_PROG_LOAD` with `BPF_PROG_TYPE_CGROUP_DEVICE` and `BPF_CGROUP_DEVICE` attach on a cgroup fd | `linux/devices.rs` | `absent`: no `SYS_BPF` or `sys_bpf` implementation in this checkout | With the filter attached, verify default node creation is allowed but block-device read/write opens are denied for both existing and newly created nodes; verify allowed character devices and explicit rule exceptions on disposable devices |
| CC-D09 | Behavior when device BPF attachment fails; CAP_MKNOD removal is not equivalent to denying existing device-node access | `linux/container.rs` clears CAP_MKNOD on failure; root overlay is not mounted nodev | `unverified` fallback confinement; do not award device-isolation parity for denied mknod alone | Check creation and opening of preexisting block/character nodes separately, including image/bind paths and --device/rules; failure blocks device-isolation qualification |
| CC-D10 | `--privileged` gives all capabilities, guest devices, writable `/sys` and writable cgroups, but never the host socket or vsock control channel | `docs/security.md`, `conformance/isolation.sh` | `unverified` | `conformance/isolation.sh`, default and privileged |
| CC-D11 | Native AArch64 seccomp audit value and translated-amd64 syscall/security behavior | `linux/seccomp.rs`; `linux/mod.rs::rosetta` | `present` native AUDIT_ARCH_AARCH64 in `security/seccomp/abi.rs`; Rosetta execution remains blocked/unqualified separately (CC-F13) | Native ARM64 policy fixtures first; translated musl/glibc exec, threads and denied operations only after the Rosetta gate |
| CC-D12 | Truthful `Seccomp:` state in `/proc/<pid>/status` | `bctl/docs/roadmap.md` AS1 | `present`: `procfs/pid/task/status.rs` knows seccomp state; value parity needs a probe | `proc_status` fixture from BCTL-84 |

## E. Networking

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-E01 | rtnetlink bridge/veth creation, link up/down and deletion | `linux/netlink.rs::create_bridge`, `create_veth`, `set_up`, `delete_link` | `partial` existing-link control only: `net/socket/netlink/route/kernel/link.rs` returns EOPNOTSUPP for link creation/replacement; bridge/veth creation absent | Create/delete a user network and veth pair; verify real connectivity, namespace movement and cleanup |
| CC-E02 | rtnetlink address and route messages for IPv4 and IPv6, default routes, and `fib daddr type local` | `linux/netlink.rs:add_address`, `add_default_route`, `set_route`; `docs/firewall.md` | `partial`: route netlink exists; local-address enumeration and FIB behavior need a probe | `docker network create --subnet`, IPv6 network |
| CC-E03 | Moving a veth peer into a container netns by index and fd | `linux/netlink.rs:in_netns`, `linux/net.rs:attach` | `blocked by CC-A04` | `docker run` with a user-defined network |
| CC-E04 | `NETLINK_NETFILTER` with `NFNL_SUBSYS_NFTABLES`, atomic batch replacement of the whole `ctrs` table | `linux/netlink.rs:install_nat_from`, `docs/firewall.md` | `absent`: no `NETLINK_NETFILTER`, `NFNL_SUBSYS_NFTABLES` or `NFT_MSG_*` in this checkout | Apply and remove a ctrs table; a refused message must leave the old table intact |
| CC-E05 | NAT chains and expressions: `masquerade`, `fully-random`, `dnat`, `redirect`, `fib`, `ct state`, `ct status`, `meta iif`, `oifname`, and verdicts | `docs/firewall.md`, `crates/ctrs-init/src/linux/firewall.rs` | `absent` | Every row in `docs/firewall.md` that ctrs installs, compared against a Linux reference |
| CC-E06 | Filter isolation chain: established and related accepted, DNAT accepted, same-bridge accepted, everything else into ctrs dropped | `docs/firewall.md` | `absent` | Cross-network and same-network connectivity matrix |
| CC-E07 | `localnet_guard` and `host_relay_guard` so containers cannot reach host loopback or the relay port unauthenticated | `docs/firewall.md` | `absent` | `conformance/isolation.sh` and port 1026 probe |
| CC-E08 | IPv6 NAT66 table, per-network masquerade, and IPv6 forwarding sysctls restored on removal | `linux/netlink.rs:install_nat6`, `linux/net.rs`, `docs/firewall.md` | `absent`: netfilter is absent; IPv6 forwarding under a real netns also depends on CC-A04 | `tests/ipv6-conformance.sh` |
| CC-E09 | Userspace DHCP client on UDP port 68 with broadcast to 67 for the NAT uplink | `linux/net.rs` | `unverified`: UDP sockets exist; broadcast and port binding need a probe | Boot and obtain an uplink address from the VZ NAT |
| CC-E10 | Embedded DNS on `127.0.0.11:53` and bridge gateways, A and AAAA answers, and relay to the daemon over vsock | `linux/dns.rs` | `unverified`: DNS is userspace in ctrs, so only socket and netns semantics are kernel work | `docker run` with `--dns`, container name lookup, AAAA lookup |
| CC-E11 | Published-port relay: vsock stream on port 1025 carrying `ip[4] port[2]`, TCP and framed UDP, bounded non-blocking buffers | `linux/relay.rs` | `unverified`: vsock streams exist; the relay needs a paired run | `docker run -p` TCP and UDP, throughput and cleanup |
| CC-E12 | Host relay on port 1026 with a token, and reserved address `198.19.248.254` redirect | `docs/firewall.md`, `linux/host_forward.rs` | `absent`: the redirect rule needs netfilter | `host.docker.internal` request from a container |
| CC-E13 | Port-clash refusal on the host side and listener enumeration through socket diagnostics | `docs/development.md`, `linux/net.rs` | `unverified`: sock_diag exists for some families; the needed TCP and UDP rows need a probe | Publish a held port, then `docker ps` with a published port |
| CC-E14 | `--network host` and `--network none` container modes | `linux/container.rs`, `tests/e2e.sh` | `unverified` for host mode, which skips `CLONE_NEWNET`; none mode is `blocked` by CC-A04's network-namespace gap | Verify host mode shares the intended namespace and none has an isolated loopback-only network |
| CC-E15 | `--link` aliases and `/etc/hosts` entries per container | `tests/e2e.sh` | `blocked by CC-A04` | `tests/e2e.sh` link rows |
| CC-E16 | Conntrack state required by the forward chain, including `ct status dnat` | `docs/firewall.md` | `absent` | Forward-chain matrix in E06 |

## F. Host link, devices, and boot

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-F01 | vsock stream sockets between guest CID and host CID 2, connect, listen, accept, and non-blocking I/O | `linux/transport.rs`, `linux/agent.rs`, `crates/ctrs-proto` | `present`: `kernel/core/src/net/socket/vsock` has stream connect, listen and accept states | Exchange `Hello`/`Ping`, exercise partial I/O and stream a layer through `LayerBegin`; `LayerFetch` success additionally requires a readable host-store blob on virtiofs, with failed-fetch fallback tested separately |
| CC-F02 | Correct bounded bulk vsock streams, backpressure, half-close and teardown | `guest/kernel/patches/0005` adjusts receive buffer size; host `apple.rs::tune_vsock_fd` requests larger socket buffers | `unverified`; exact 64 KiB receive sizing is a Linux optimization, not a guest ABI requirement | Large copy/port transfer with byte verification, stalled peer, reconnect and bounded memory; measure throughput separately |
| CC-F03 | VZ block, network, console and entropy devices with actual discovery, interrupts and data paths | `crates/ctrs-vmm/src/apple.rs`, `guest/kernel/ctrs.config` | `partial`: these class drivers exist; ARM PCI configuration access is absent while virtio-MMIO exists; VZ topology is unqualified | Capture actual VZ device topology and negotiated transport/features; exercise each required device rather than inferring support from module names |
| CC-F04 | Correct large TCP transfers and offload negotiation through VZ NAT and container forwarding | `guest/kernel/patches/0002` addresses Linux 64 KiB coalesced-packet forwarding | `unverified`; equivalent correct segmentation/negotiation is required, not the identical Linux patch | Ingress/egress large transfers with checksums, loss/retry counters and simultaneous container flows |
| CC-F05 | virtio-pci reset polling that completes under VZ timing | `guest/kernel/patches/0001` | `unverified` | Cold boot and repeated VM restart |
| CC-F06 | Guest console on `hvc0` captured by the daemon on unexpected VM death | `docs/security.md` | `unverified`: virtio-console exists; the console device name and ownership need a probe | `conformance/failure.sh` VM-death case |
| CC-F07 | AArch64 Linux Image/initramfs boot contract under the unchanged ctrs VZ loader and configured devices | `crates/ctrs-vmm/src/apple.rs`, `crates/ctrs/src/guest.rs::vm_config` | `unverified` VZ boot: ARM startup assumes a fixed DRAM base/load address and EL1, uses FDT, and lacks ARM PCI; historical x86 libkrun ACPI observations do not decide this platform | Early recorded VZ boot with probe PID1, DTB/device manifest, initramfs/command line, console, vsock and clean stop; keep agent acceptance separate |
| CC-F08 | Static musl agent in custom newc initramfs; native ARM64 musl and glibc loaders/libraries in later OCI workloads | `xtask/src/main.rs::guest` packs /init, dev/proc/sys/run/tmp/etc and /dev/console; no distro userspace is in that initramfs | `unverified` exact ctrs image; ELF/shebang loaders exist, but arbitrary dynamic workloads are not qualified | Boot exact ctrs-init bytes, then pinned musl/glibc images with loader, threads, signals, TLS and application behavior checked |
| CC-F09 | `ctrs-proto` version negotiation and bounded frames remain unchanged | `crates/ctrs-proto` | `unverified`: this is an agent build input, not a kernel ABI | `ctrs-proto::tests::round_trip` and a booted handshake |
| CC-F10 | Layer/volume/container records survive the declared restart and crash model | `docs/security.md`, `conformance/failure.sh`; `apple.rs` uses Cached+Fsync | `blocked` by qualified ext4 writes/recovery and the LC durability gates; restart alone does not prove host-power-loss durability | Disposable clones, retained file/namespace/xattr data, crash boundaries, offline fsck and independent Linux readback; preserve the host synchronization mode |
| CC-F11 | Actual configured ARM64 vCPUs, inter-CPU interrupts and SMP execution | `guest.rs::vm_config` defaults to two CPUs; ctrs stats uses online CPU count | `absent` ARM SMP: `ostd/src/arch/arm/boot/smp.rs` returns one CPU and AP bringup is unimplemented; ARM IPI sending is also unimplemented | One-CPU boot remains a diagnostic; qualify at least two CPUs with concurrent workloads, TLB/futex/signal behavior and correct counters |
| CC-F12 | Virtio balloon memory targets and page reporting/reclamation used by ctrs | `apple.rs::set_memory_target`, `crates/ctrs/src/daemon/vmcpu.rs`, guest config | `absent`: balloon device IDs exist but no balloon/page-reporting driver is registered in `kernel/core/comps/virtio` | Reduce/raise target, verify host physical-footprint recovery and successful next-use without lost guest data; presence of a device ID is not support |
| CC-F13 | Rosetta virtiofs share, binfmt_misc registration with CF flags and translated amd64 workloads | `linux/mod.rs::rosetta`, `apple.rs` Rosetta share | `absent` binfmt_misc; program loader handles ELF/shebang only; Rosetta behavior otherwise unverified | Explicit translated-amd64 gate: interpreter remains usable after pivot_root, musl/glibc executables and threads work, seccomp holds; native ARM64 success does not close it |
| CC-F14 | Native AArch64 legacy clone argument order, TLS, child-TID writes/clear and futex wake | musl/glibc pthread workloads, even though ctrs-init itself is single-threaded | `partial`, static defect candidate: ARM passes raw x0..x5 through generic dispatch into the x86-ordered sys_clone signature | Paired raw-clone and pthread_create/join tests with distinct TLS/TID addresses; retain the reproducer before claiming a runtime defect |

## G. Workload-facing Linux ABI

The workload boundary is wider than ctrs-init's own calls.
The pinned `tests/kernel-features.sh` is an extended kernel-feature inventory,
and `tests/e2e.sh` currently requires its selected lines to report `ok`.
Keep these rows visible; a native ARM64 core milestone may precede this breadth,
but it must not be advertised as complete parity with that suite.
“No Kubernetes surface” in ctrs does not make every networking feature below irrelevant to OCI workloads.
Freeze applicability and report missing features instead of deleting rows after a failure.

The initial product workload gate also needs the current ctrs D1–D3 contracts (CC-G11),
which are not covered by this networking-heavy script.
For CC-F14, the [musl AArch64 clone source](https://git.musl-libc.org/cgit/musl/tree/src/thread/aarch64/clone.s)
documents the order `flags, stack, parent_tid, tls, child_tid`.
This is source evidence for a focused probe, not a claimed executed failure.

| ID | Group | Required surface | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-G01 | nft expressions | `reject`, `queue`, `ct label`, `socket transparent`, `tproxy`, `log group`, `limit`, `quota`, `connlimit`, `numgen`, `hash`, `synproxy`, `osf`, `dup`, `xfrm` | `absent` | `tests/kernel-features.sh` |
| CC-G02 | nft families | `netdev` ingress, `arp`, `bridge`, `inet` flowtable | `absent` | `tests/kernel-features.sh` |
| CC-G03 | iptables-nft | `NFQUEUE`, `NFLOG`, `recent`, `hashlimit`, `connlimit`, `string`, `u32`, `state`, `time`, `length`, `mac`, `TPROXY`, `TCPMSS`, `CT --notrack`, `ip6tables -t raw` | `absent` | `tests/kernel-features.sh` |
| CC-G04 | ebtables, ipset, IPVS | `ebtables -L`, `hash:net,net`, `list:set`, IPVS scheduler | `absent` | `tests/kernel-features.sh` |
| CC-G05 | tc | `netem`, `clsact`, `flower` with `action drop` | `absent` | `tests/kernel-features.sh` |
| CC-G06 | socket diagnostics | `ss -tan`, `ss -K` | `partial`: some sock_diag families exist; `ss -K` needs a probe | `tests/kernel-features.sh` |
| CC-G07 | link types | macvlan, ipvlan, VLAN, WireGuard, VRF, bond, Geneve, GRE, IPIP, IP6TNL, IFB | `absent` for these types in the source check | `tests/kernel-features.sh` |
| CC-G08 | IPsec | `ip xfrm state add` with ESP and HMAC-SHA256 | `absent` | `tests/kernel-features.sh` |
| CC-G09 | OCI image workload | Static and dynamic musl binaries, shells, coreutils, package managers, postgres, nginx, node, and BuildKit builds | `unverified` beyond BCTL-84's 43-check probe, which was written for a browser appliance | `tests/e2e.sh`, `conformance/smoke.sh`, `bench/native/pyramid.py` |
| CC-G10 | Long-lived services | SQLite build, nginx, dnsmasq, curl with TLS and chrony under SMP/churn | `unverified`; LC services profile is planned, not evidence of passing ctrs workloads | Qualified service cases through the one harness, then normal container lifecycle and recovery |
| CC-G11 | Docker client and developer workflows | Stock Docker CLI, Compose lifecycle/health/recreate/scale/watch, default Docker-driver and docker-container buildx separately, load/push/export/cache/secrets/SSH/cancel/restart; image contents/tags/platforms/metadata | `unverified` on Asterinas; current ctrs D1–D3 also have product gaps that a kernel swap cannot repair | Same frozen fixtures on ctrs/Linux and ctrs/Asterinas, plus Docker Engine reference on qualified Linux; relevant Testcontainers/Dev Containers cases stay owned by ctrs |
| CC-G12 | Runtime resource and host lifecycle behavior | Concurrent services/builds, guest/daemon death, Mac sleep/wake, restart, logs/events, volume export/restore and cleanup | `unverified`; one boot or one container is insufficient | Normal-use replacement trial and bounded reliability/growth run on actual VZ; preserve failed operations and declared crash boundaries |

## H. Build and distribution contract

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-H01 | Linux guest ABI reports a version that images accept; ctrs currently builds 6.18.58 | `docs/architecture.md`, `guest/kernel/build.sh` | Asterinas reports `Linux 5.13.0` in BCTL-84 | Probe image tooling that branches on `uname -r` |
| CC-H02 | Observable contracts and measured effects associated with the ctrs Linux patch set | `guest/kernel/patches/` contains seventeen reference patches at the audited ctrs pin | `unverified` as a set; /proc/ctrs/fsnotify is a direct dependency, while buffer sizes/cache/release algorithms are implementation choices | Map each patch to required behavior, platform workaround or optional optimization; compare effects instead of demanding a literal patch port |
| CC-H03 | Required namespace/cgroup/security/storage/network/device behavior | `guest/kernel/ctrs.config` and emitted operations from ctrs-init | `partial`: namespace/seccomp/VFS code exists; enforced memory/CPU limits, freezer, device BPF, network namespaces/netfilter/bridge/veth and balloon remain gaps | Per-row behavioral proofs, never config symbols or source-file presence as qualification |
| CC-H04 | Preserve ctrs wire and record formats while selecting isolated guest assets/state | `AGENTS.md` stable contracts; `config.rs` CTRS_GUEST_DIR; CTRS_DATA_DIR/STATE_DIR/SOCKET | `unverified` end-to-end; a common format does not make experimental disk writes safe | Protocol/record round trips, candidate restart and clone-based interoperability; rollback uses retained Linux assets/state, never the live user disk |
| CC-H05 | One shared guest for many containers on macOS; login-user host daemon and root guest agent; no new multi-tenant claims | `docs/security.md` threat-model table and `crates/ctrs-vmm/src/apple.rs`; Linux separately uses a root host agent | Same intended boundary; generic root-daemon wording is inaccurate for normal macOS use | Guest/container/host isolation and host file/socket permissions under default and privileged modes |

## First evidence to collect

Do two bounded investigations in parallel after execution is opened:

1. **Platform admission on Apple silicon.**
   Use the existing ctrs asset override and isolated roots to try the intended VZ image/initramfs contract.
   A small diagnostic PID1 may establish console, DTB/devices, vsock, block reads and shutdown;
   it does not qualify unmodified ctrs-init.
   Record fixed-load/EL assumptions, actual virtio transport and the ARM SMP gap.
   Test native ARM64 clone/TLS behavior early.
2. **Kernel discriminators through the existing qualification harness.**
   Add paired fixtures for network namespace isolation, atomic clone3 cgroup placement,
   memory-limit/freezer enforcement and a transactional nf_tables operation with rollback.
   Freeze architecture, machine devices, expected effects and artifact hashes.
   Linux must provide a valid reference; record the candidate's actual result, including a reviewed unexpected pass.

Reuse BCTL-84's fixture sources and historical failure witnesses where useful.
Do not make its old shell runner a current acceptance gate:
it uses separate remote build/boot steps and gathers Reactor results from historical run directories,
rather than binding one current candidate/reference pair to this campaign's lock.
No `ctrs-*` qualification profiles exist at the audited pin;
the roadmap commands name deliverables to implement and validate, not commands already known to run.
The ARM QEMU script also needs an explicit device manifest:
its current ARM branch returns before the shared VSOCK/VIRTIOFS additions.
Neither x86 QEMU nor ARM QEMU substitutes for the VZ gate.

## Comparison and reporting

For kernel attribution, hold the signed ctrs host, per-architecture initramfs/agent,
OCI digests, VZ devices, CPU/memory budgets, cloned seed data and Cached+Fsync policy fixed.
The baseline is ctrs's patched Linux guest, not an unrelated upstream kernel or VMM.
Use QEMU/TCG for semantic diagnosis only; macOS performance requires paired VZ runs on the same Mac.
Reuse ctrs's benchmark accounting after correctness, with full host/VM/helper costs and output checks.
A different guest kernel does not by itself establish faster builds or host bind I/O.

Report separately: source coverage, executed kernel parity, native ARM64 product workflows,
extended kernel-feature breadth, translated amd64, persistence/recovery and performance.
Keep unsupported and needs-environment cells visible.
Refresh this source inventory and the qualification input lock before new runtime receipts;
historical receipts retain their original pins and scope.
