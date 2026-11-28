# ctrs guest-kernel compatibility inventory

This is a reference list of what ctrs asks of its guest kernel. It is a
planning input for the [ctrs compatibility campaign](roadmap.md#ctrs-compatibility),
not an authorization to implement anything and not a record of passing tests.

The pins are ctrs `042a8164bf0ab08ec6e6278afd6433aab3dfce7e` and this fork at
`5a3f4671a7d`. The ctrs files cited below are paths in that checkout. Asterinas
states come from source inspection at the fork pin and from the BCTL-84 probe
report at `bctl/docs/research/asterinas-compatibility.md`, which was pinned to
fork commit `388bb192`. No ctrs binary has been run on Asterinas.

Status values:

| Status | Meaning |
| --- | --- |
| `present` | A code path implementing the ABI exists in this fork. It is not qualified. |
| `partial` | Some of the surface exists; the named gap remains. |
| `absent` | No implementation was found in `kernel/` or `ostd/` at the pin. |
| `unverified` | The source check did not settle the row. A probe must decide it. |

Every row needs a paired rootfs and a Linux reference. A source hit is never a
pass. The [qualification rules](roadmap.md#qualification-rules) bind the
evidence for this campaign as they bind the Linux compatibility campaign.

## Contract layers

| Layer | What ctrs supplies | What the kernel must do |
| --- | --- | --- |
| Agent | `ctrs-init` as PID 1, a single-threaded musl binary | Syscalls, namespaces, cgroups, seccomp, signals, mounts |
| Image store | OCI blobs over vsock, unpacked by the agent | overlayfs, xattrs, capabilities, hard links, symlinks, whiteouts |
| Container | One `clone3` into namespaces and a cgroup, then `pivot_root` and `execve` | Process and namespace lifetime, mount propagation, reaping |
| Network | rtnetlink and nf_tables messages built by hand in `netlink.rs` | Bridges, veth, addresses, routes, nftables, conntrack, vsock |
| Host link | Framed `ctrs-proto` messages and port relays over vsock | vsock streams, enough TCP and UDP for relays and DNS |
| Data disk | ext4 `data.img` with image layers, volumes and container roots | Writable ext4 with xattrs and atomic durability |
| Workloads | Arbitrary OCI images, Docker CLI, BuildKit | A broad Linux userspace ABI, not only the agent's syscalls |

## A. Process creation, namespaces, and session setup

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-A01 | `clone3` with `CLONE_INTO_CGROUP` and a cgroup fd places the child in that cgroup | `linux/sys.rs:101-130`, `linux/container.rs:1-5` | `partial`: `sys_clone3` is dispatched (`syscall/clone.rs`), but the `cgroup` argument logs `cgroup is not supported` and is ignored | Start two containers with different `memory.max`; charge each to its own cgroup |
| CC-A02 | `CLONE_NEWUSER` with uid and gid maps and `setgroups` deny | `linux/container.rs:459-470`, `linux/hostopts.rs` | `present`: `user_ns.rs`, `/proc/<pid>/uid_map`, `gid_map`, `setgroups` | `conformance/isolation.sh`, `docker run -u` |
| CC-A03 | `CLONE_NEWPID` with reaping of orphans and PID 1 signal rules | `linux/pid1.rs`, `linux/container.rs` | `present`: `namespace/pid_ns.rs` implements the namespace graph; PID 1 semantics need a paired probe | `--init` with a program that ignores SIGTERM; orphan reaping |
| CC-A04 | `CLONE_NEWNET` per container, with `setns` on exec | `linux/container.rs:459`, `linux/netlink.rs:in_netns` | `absent` as isolation: `net/net_ns.rs` exposes only `get_init_singleton()`; `setns` is dispatched | `docker run --network none`, two containers with the same subnet |
| CC-A05 | `CLONE_NEWNS` and private mount propagation at `/` | `linux/container.rs:1074`, `linux/sys.rs:mount` | `present`: `namespace/nsproxy.rs` handles `CLONE_NEWNS`; `vfs/path/mount_namespace.rs` owns mount namespaces | `--privileged` mount followed by a host-side check that the mount did not propagate |
| CC-A06 | `CLONE_NEWUTS`, `CLONE_NEWIPC`, `CLONE_NEWCGROUP` | `linux/container.rs:459-470` | `present`: all four non-user namespaces exist in `NsProxy` | `docker run --uts`, `--ipc`, SysV message queue isolation |
| CC-A07 | `prctl(PR_SET_NO_NEW_PRIVS)` and `PR_CAPBSET_DROP` before dropping uid | `linux/container.rs:1219-1229` | `present`: `syscall/prctl.rs` | `conformance/seccomp/run.sh` |
| CC-A08 | uid, gid, supplementary groups, and capability set transitions before `execve` | `linux/container.rs`, `linux/hostopts.rs` | `present`: `capset`, `setuid`, `setgid`, `setgroups` are dispatched; namespace-scoped capability checks need a probe | `docker run --user`, `--group-add`, `--cap-add`, `--cap-drop` |
| CC-A09 | `signalfd4` plus `waitpid` for child exit, and `sigtimedwait` for shutdown | `linux/agent.rs:1-4` | `present`: `syscall/signalfd.rs`, `signalfd4` in the dispatch table | `docker stop`, SIGTERM and SIGKILL paths in `conformance/failure.sh` |
| CC-A10 | `fork` for `docker cp` children and PTY allocation for `docker exec -t` | `linux/copy.rs:1-6`, `linux/sys.rs:open_pty` | `unverified`: fork exists; PTY master behavior under Asterinas needs a probe | `docker cp` both directions, `docker exec -it` |
| CC-A11 | PTY ioctls `TIOCSPTLCK`, `TIOCGPTN`, `TIOCSWINSZ`, `TIOCSCTTY` | `linux/sys.rs:266-283`, `linux/container.rs:1178` | `unverified`: no inventory of PTY ioctls was made | `docker exec -it sh`, `docker attach`, resize |
| CC-A12 | `openat2` with `RESOLVE_IN_ROOT` and `RESOLVE_NO_MAGICLINKS`, plus `O_PATH` descriptors through `/proc/self/fd/N` | `linux/fsview.rs:1-10`, `linux/inroot.rs:1-10` | `present`: `syscall/open.rs` parses `IN_ROOT` and `NO_MAGICLINKS`; `O_PATH` exists in the file layer | Absolute symlinks in an image cannot resolve outside the root |
| CC-A13 | `/proc/<pid>/task`, `status`, `stat`, `statm`, `fd`, `cgroup`, `ns` and `/proc/self/fd` | `linux/cgroup.rs`, `linux/fsview.rs`, `linux/copy.rs` | `partial`: procfs has task files, including `uid_map` and `gid_map`; the full path set needs a probe | `docker top`, `docker cp`, `docker inspect` |
| CC-A14 | `clock_gettime(CLOCK_BOOTTIME)` for stats timestamps and `clock_settime` for `--privileged` time changes | `linux/sys.rs:10-16`, `docs/security.md:113` | `partial`: `CLOCK_BOOTTIME` support is unverified; `sys_clock_settime` is dispatched | `docker stats`, privileged `date -s` |

## B. Root filesystems, images, and storage

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-B01 | overlayfs mount with `lowerdir`, `upperdir`, and `workdir`, including more than one lower layer | `linux/container.rs:442-443` | `partial`: `fs_impls/overlayfs` handles mount policy, private xattrs and whiteouts; multiple lowers and image layer semantics need a paired run | Start an image with two layers and write to the upper |
| CC-B02 | Whiteout form the upper can publish, char `0:0` or a private-xattr record | `linux/layers.rs:251`, `linux/copy.rs:357` | `present`: `overlayfs/fs/mount/capabilities.rs` probes both forms | Delete a lower-layer file in a container, then `docker cp` the result |
| CC-B03 | `trusted.overlay.opaque` and pax xattrs in `user.`, `trusted.`, `security.`, `system.` namespaces on unpack | `linux/layers.rs:279-308` | `partial`: overlayfs has private xattr support; the full namespace set on ext4 and the symlink rule need a probe | `layers::tests::symlink_entry_xattrs_do_not_follow_the_link`, image fixtures |
| CC-B04 | `lsetxattr` does not follow a symlink at the final component; `security.capability` applies only to the link | `docs/security.md:60-67` | `unverified` | The named ctrs regression test, run against Asterinas |
| CC-B05 | `pivot_root(".", ".")` with the old root stacked and detached | `linux/container.rs:1097-1100` | `present`: `syscall/pivot_root.rs` is dispatched; exact stack semantics need a paired run | `docker run` with a minimal rootfs |
| CC-B06 | Bind mounts with `MS_BIND`, `MS_REC`, `MS_REMOUNT`, `MS_RDONLY`, `MS_PRIVATE`, and `noexec`, `nosuid`, `nodev`, `noatime` | `linux/container.rs:934-991` | `unverified`: mount flags exist but the propagation and remount matrix was not probed | `docker run -v`, `:ro`, `--read-only`, `--privileged` |
| CC-B07 | `proc`, `sysfs`, `devpts` with `newinstance`, `tmpfs` shm, `mqueue` and `cgroup2` mounted inside the container | `linux/container.rs:1304-1354` | `partial`: procfs, sysfs, tmpfs, devpts and cgroupfs exist; mqueue needs a check | Container startup with all default mounts |
| CC-B08 | Device nodes through `mknod`/`mknodat`, including character devices and the container's `/dev` | `linux/sys.rs:mknod`, `linux/container.rs` | `unverified` | Device cgroup probe in `conformance/seccomp/run.sh` |
| CC-B09 | Writable ext4 data disk holding layers, volumes and roots, with POSIX ACLs and security xattrs | `guest/kernel/ctrs.config:103-105`, `docs/architecture.md:35-39` | `partial`: ext4 mounts are read-only by default and writes use the separate `ext4_rw_experimental` kernel; roadmap LC-14–LC-25 remain open | Extend the `storage-ext4` profile to a ctrs image and volume workload |
| CC-B10 | `FS_IOC_RESIZE` on the data disk root filesystem | `linux/mod.rs:398` | `unverified` | Disk growth followed by a write and remount |
| CC-B11 | virtiofs client for read-write host bind mounts, including `FUSE_CREATE`, `FLUSH`, `RELEASE`, `GETATTR`, `FORGET` | `docs/security.md:118-130`, `guest/kernel/patches/0003-0011` | `partial`: `kernel/core/comps/virtio/src/device/filesystem` and `fs_impls/virtiofs` exist; the ctrs-specific FUSE behavior is not implemented | Bind a host directory, create, unlink, rename, and read back |
| CC-B12 | Guest-visible change notification for host edits under a bind mount | `linux/fsnotify.rs:1-16`, `guest/kernel/patches/0006`, `0012-0016` | `absent`: no `FUSE_NOTIFY` path or `/proc/ctrs/fsnotify` in this fork | Edit a host file under a bind mount and observe inotify in the container |
| CC-B13 | Bounded live virtiofs dentries with LRU pruning at 65,536 inodes | `docs/decisions.md:117`, `guest/kernel/patches/0017` | `absent` | `tests/fuse-inode-bound.sh`, `tests/watch-recovery.sh` |
| CC-B14 | Negative dentry caching, skipped `FLUSH`, async `RELEASE`, directory attribute reuse, and `S_NOSEC` for new files | `guest/kernel/patches/0007-0011` | `unverified`: no paired source or runtime check was made for these five behaviors | Microbenchmarks in `docs/evidence/native-w12-w13-2026-11-18.md` |
| CC-B15 | `statfs`, `fstat`, hard links, `splice`, and `du -x` semantics over layered storage | `linux/usage.rs:1-12`, `linux/copy.rs` | `unverified` | `docker system df`, `docker cp`, `du -x` on a volume |
| CC-B16 | uid mapping so host files do not appear as guest root inside a container | `docs/security.md:134-135` | `present` depends on CC-A02 and CC-B03; needs a paired run | Bind a host file owned by the invoking user and read it as container root |

## C. Resource control and observability

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-C01 | `memory.max`, `memory.swap.max`, and `memory.current` | `linux/cgroup.rs:14-23,88-89` | `partial`: `cgroupfs/controller/memory.rs` exists; the attribute and enforcement matrix needs a paired run | `docker run --memory`, `docker stats` |
| CC-C02 | `memory.stat` with `anon`, `shmem`, `kernel` or its components, and `inactive_file` | `linux/cgroup.rs:43-57,90` | `unverified` | `docker stats` memory accounting |
| CC-C03 | `memory.events` with `oom_kill`, and a real OOM kill at the limit | `linux/cgroup.rs:61-63`, `conformance/failure.sh` | `unverified` | `docker run --memory 24m` on an allocating workload; expect exit 137 and `OOMKilled=true` |
| CC-C04 | `cpu.max` and `cpu.weight` enforced in scheduling, not only stored | `linux/cgroup.rs:19-21` | `absent`: `controller/cpu.rs:232,290` says `cpu.weight` and `cpu.max` are accepted but not enforced | Two competing containers with fixed shares and quotas |
| CC-C05 | `pids.max`, `pids.current`, and fork-time charging | `linux/cgroup.rs:22,94` | `partial`: `controller/pids.rs` charges at fork and documents where `pids.max` is not enforced per cgroup v2 | `docker run --pids-limit` with a fork bomb |
| CC-C06 | `cgroup.freeze` and `cgroup.events` with a bounded wait | `linux/cgroup.rs:26-37` | `unverified` | `docker pause` and `docker unpause` under load |
| CC-C07 | `cpu.stat` with `usage_usec`, `user_usec`, `system_usec`, and `io.stat` with `rbytes`, `wbytes` | `linux/cgroup.rs:84-125` | `unverified` | `docker stats` CPU and block I/O columns |
| CC-C08 | `cgroup.procs` and nested cgroup directories for `docker top` | `linux/cgroup.rs:129-150` | `partial`: cgroup hierarchy exists; the file interface needs a probe | `docker top` with children in nested cgroups |
| CC-C09 | `/proc/pressure/memory` PSI `full avg10` and `/proc/vmstat` `oom_kill` | `linux/cgroup.rs:65-79` | `unverified` | Guest memory-pressure signal in `docker info` paths |
| CC-C10 | `/proc/stat` CPU ticks and `sysconf(_SC_NPROCESSORS_ONLN)` matching the guest vCPU count | `linux/cgroup.rs:96-102` | `unverified` | `docker info` and `docker stats` CPU totals |
| CC-C11 | `--ulimit` through `setrlimit`/`prlimit64`, with `CAP_SYS_RESOURCE` for raising hard limits | `linux/hostopts.rs:244` | `unverified` | `docker run --ulimit nofile=...` |
| CC-C12 | Namespaced sysctls under `/proc/sys` for net, IPC and UTS, and rejection in the host namespace | `linux/hostopts.rs:203-232` | `unverified`: net namespaces are absent, so the net sysctl case cannot pass before CC-A04 | `docker run --sysctl` and a rejected host-namespace write |

## D. Security policy

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-D01 | `seccomp(SECCOMP_SET_MODE_FILTER)` with classic BPF and `SECCOMP_FILTER_FLAG_SPEC_ALLOW` | `linux/seccomp.rs:229`, `docs/security.md:69-103` | `present`: `security/seccomp` installs classic BPF filters and accepts `SPEC_ALLOW` | `conformance/seccomp/run.sh` |
| CC-D02 | Filter inheritance across `fork`, `clone`, `clone3` and `execve`, and `TSYNC` where used | `docs/security.md:99-103` | `present`: inheritance and TSYNC are implemented in `security/seccomp`; the ctrs filter needs a paired run | `seccomp`, `seccomp_arch`, and `seccomp_policy` fixtures |
| CC-D03 | Capability-conditional EPERM for keyrings, modules, kexec, clock, swap, quota, NUMA, new mounts and namespaces, `bpf`, `perf_event_open`, `userfaultfd`, and io_uring | `linux/seccomp.rs:91-145` | `partial`: the filter engine evaluates syscalls, but syscalls such as `bpf`, `userfaultfd` and io_uring are not dispatched, so deny rules for them have different observable behavior | Every row of `conformance/seccomp/run.sh` under default, unconfined and eight `--cap-add` modes |
| CC-D04 | `clone3` returns ENOSYS without `CAP_SYS_ADMIN` so libc falls back to `clone`, and `clone` rejects `CLONE_NEW*` | `linux/seccomp.rs:208-217` | `unverified` | architecture and clone fixtures |
| CC-D05 | `socket(AF_VSOCK, ...)` returns `EAFNOSUPPORT` for every container, including `--privileged` | `linux/seccomp.rs:171-182`, `docs/security.md:86-89` | `unverified`: vsock socket support exists in `net/socket/vsock`, but the filter interaction was not probed | `conformance/seccomp/run.sh` vsock rows |
| CC-D06 | io_uring returns EPERM for every container even with `seccomp=unconfined` | `linux/seccomp.rs:184-195` | `unverified`: no io_uring syscalls found in the dispatch table | boundary-only filter fixtures |
| CC-D07 | `no_new_privs` is set before the uid change; installation without it requires `CAP_SYS_ADMIN` | `linux/container.rs:1225`, `linux/seccomp.rs:222-224` | `unverified` | `seccomp_requires_nnp` fixture from BCTL-84 |
| CC-D08 | Device cgroup: `BPF_PROG_LOAD` with `BPF_PROG_TYPE_CGROUP_DEVICE` and `BPF_CGROUP_DEVICE` attach on a cgroup fd | `linux/devices.rs:1-10,173-206` | `absent`: no `SYS_BPF` or `sys_bpf` implementation in this checkout | Load a device filter, then try `mknod` of a block device from a container |
| CC-D09 | Fallback to dropping `CAP_MKNOD` when the device filter cannot attach | `linux/devices.rs:10-13,262-274` | `unverified` | Run with the filter refused and confirm the container cannot open a disk node |
| CC-D10 | `--privileged` gives all capabilities, guest devices, writable `/sys` and writable cgroups, but never the host socket or vsock control channel | `docs/security.md:105-116`, `conformance/isolation.sh` | `unverified` | `conformance/isolation.sh`, default and privileged |
| CC-D11 | Architecture field `AUDIT_ARCH_AARCH64` for guest binaries, including Rosetta-translated ones | `linux/seccomp.rs:10-15` | `unverified`: aarch64 dispatch exists, but the audit value and translated binaries were not probed | `conformance/seccomp/run.sh` on Apple silicon |
| CC-D12 | Truthful `Seccomp:` state in `/proc/<pid>/status` | `bctl/docs/roadmap.md` AS1 | `present`: `procfs/pid/task/status.rs` knows seccomp state; value parity needs a probe | `proc_status` fixture from BCTL-84 |

## E. Networking

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-E01 | rtnetlink `RTM_NEWLINK` for bridges named `ctrs*`, veth pairs, link up, and link deletion | `linux/netlink.rs:create_bridge`, `create_veth`, `set_up`, `delete_link`; `docs/firewall.md:28-30` | `partial`: `net/socket/netlink/route/kernel/link.rs` has link handling; bridge and veth device types need a paired run | `docker network create`, two containers on one network |
| CC-E02 | rtnetlink address and route messages for IPv4 and IPv6, default routes, and `fib daddr type local` | `linux/netlink.rs:add_address`, `add_default_route`, `set_route`; `docs/firewall.md:141-165` | `partial`: route netlink exists; local-address enumeration and FIB behavior need a probe | `docker network create --subnet`, IPv6 network |
| CC-E03 | Moving a veth peer into a container netns by index and fd | `linux/netlink.rs:in_netns`, `linux/net.rs:attach` | `blocked by CC-A04` | `docker run` with a user-defined network |
| CC-E04 | `NETLINK_NETFILTER` with `NFNL_SUBSYS_NFTABLES`, atomic batch replacement of the whole `ctrs` table | `linux/netlink.rs:install_nat_from`, `docs/firewall.md:32-47` | `absent`: no `NETLINK_NETFILTER`, `NFNL_SUBSYS_NFTABLES` or `NFT_MSG_*` in this checkout | Apply and remove a ctrs table; a refused message must leave the old table intact |
| CC-E05 | NAT chains and expressions: `masquerade`, `fully-random`, `dnat`, `redirect`, `fib`, `ct state`, `ct status`, `meta iif`, `oifname`, and verdicts | `docs/firewall.md:112-181`, `crates/ctrs-init/src/linux/firewall.rs` | `absent` | Every row in `docs/firewall.md` that ctrs installs, compared against a Linux reference |
| CC-E06 | Filter isolation chain: established and related accepted, DNAT accepted, same-bridge accepted, everything else into ctrs dropped | `docs/firewall.md:81-93,174-181` | `absent` | Cross-network and same-network connectivity matrix |
| CC-E07 | `localnet_guard` and `host_relay_guard` so containers cannot reach host loopback or the relay port unauthenticated | `docs/firewall.md:22-25,88-93` | `absent` | `conformance/isolation.sh` and port 1026 probe |
| CC-E08 | IPv6 NAT66 table, per-network masquerade, and IPv6 forwarding sysctls restored on removal | `linux/netlink.rs:install_nat6`, `linux/net.rs:556-590`, `docs/firewall.md:97-104` | `absent`: netfilter is absent; IPv6 forwarding under a real netns also depends on CC-A04 | `tests/ipv6-conformance.sh` |
| CC-E09 | Userspace DHCP client on UDP port 68 with broadcast to 67 for the NAT uplink | `linux/net.rs:237-356` | `unverified`: UDP sockets exist; broadcast and port binding need a probe | Boot and obtain an uplink address from the VZ NAT |
| CC-E10 | Embedded DNS on `127.0.0.11:53` and bridge gateways, A and AAAA answers, and relay to the daemon over vsock | `linux/dns.rs:1-14` | `unverified`: DNS is userspace in ctrs, so only socket and netns semantics are kernel work | `docker run` with `--dns`, container name lookup, AAAA lookup |
| CC-E11 | Published-port relay: vsock stream on port 1025 carrying `ip[4] port[2]`, TCP and framed UDP, bounded non-blocking buffers | `linux/relay.rs:1-16` | `unverified`: vsock streams exist; the relay needs a paired run | `docker run -p` TCP and UDP, throughput and cleanup |
| CC-E12 | Host relay on port 1026 with a token, and reserved address `198.19.248.254` redirect | `docs/firewall.md:106-108`, `linux/host_forward.rs` | `absent`: the redirect rule needs netfilter | `host.docker.internal` request from a container |
| CC-E13 | Port-clash refusal on the host side and listener enumeration through socket diagnostics | `docs/development.md:126-136`, `linux/net.rs:735` | `unverified`: sock_diag exists for some families; the needed TCP and UDP rows need a probe | Publish a held port, then `docker ps` with a published port |
| CC-E14 | `--network host` and `--network none` container modes | `tests/e2e.sh:381` | `blocked by CC-A04` | `tests/e2e.sh` network rows |
| CC-E15 | `--link` aliases and `/etc/hosts` entries per container | `tests/e2e.sh:437-440` | `blocked by CC-A04` | `tests/e2e.sh` link rows |
| CC-E16 | Conntrack state required by the forward chain, including `ct status dnat` | `docs/firewall.md:81-93` | `absent` | Forward-chain matrix in E06 |

## F. Host link, devices, and boot

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-F01 | vsock stream sockets between guest CID and host CID 2, connect, listen, accept, and non-blocking I/O | `linux/transport.rs:1-16`, `crates/ctrs-proto` | `present`: `kernel/core/src/net/socket/vsock` has stream connect, listen and accept states | Boot and exchange `Hello`, `Ping` and `LayerFetch` frames |
| CC-F02 | 64 KiB vsock receive buffers for bulk streams | `guest/kernel/patches/0005` | `unverified`: buffer sizing is not in the source inventory | `docker cp` of a large file, published-port throughput |
| CC-F03 | virtio-blk data disk, virtio-net uplink, virtio-console, virtio-rng, and balloon with page reporting | `guest/kernel/ctrs.config:78-87`, `docs/architecture.md:35-39` | `present`: device drivers exist under `kernel/core/comps/virtio/src/device`; VZ device enumeration needs a probe | Boot under the intended VMM and mount the data disk |
| CC-F04 | 64 KiB coalesced TCP packets from the VZ NAT forwarded into containers without segmentation loss | `guest/kernel/patches/0002` | `unverified` | `docker run -p` with a large transfer |
| CC-F05 | virtio-pci reset polling that completes under VZ timing | `guest/kernel/patches/0001` | `unverified` | Cold boot and repeated VM restart |
| CC-F06 | Guest console on `hvc0` captured by the daemon on unexpected VM death | `docs/security.md:183-186` | `unverified`: virtio-console exists; the console device name and ownership need a probe | `conformance/failure.sh` VM-death case |
| CC-F07 | Boots under Virtualization.framework on Apple silicon with an uncompressed initramfs and an ext4 `data.img` | `docs/architecture.md:35`, `xtask/src/main.rs` | `unverified` and a named blocker: the fork has an aarch64 OSDK scheme, but no Apple hypervisor boot is recorded. BCTL-84 says libkrun x86 has neither ACPI nor a supported initramfs, and Apple-Hypervisor viability is unproven | One recorded boot under VZ on this host class |
| CC-F08 | Ubuntu or Alpine musl userspace in the initramfs and in images, including glibc and musl dynamic loaders | `conformance/fixtures`, `tests/e2e.sh` | `unverified` | Boot with the ctrs initramfs, then run `alpine:3.22` and a glibc image |
| CC-F09 | `ctrs-proto` version negotiation and bounded frames remain unchanged | `crates/ctrs-proto` | `unverified`: this is an agent build input, not a kernel ABI | `ctrs-proto::tests::round_trip` and a booted handshake |
| CC-F10 | Data disk and image records survive VM restart and daemon SIGKILL | `docs/security.md:156-169`, `conformance/failure.sh` | `absent` until CC-B09 and the LC durability gates pass | SIGKILL at rest, mid-run, and after a committed layer |

## G. Workload-facing Linux ABI

ctrs does not run only its agent. Any OCI image can run arbitrary programs.
`tests/kernel-features.sh:22-99` is the closest existing inventory of that
surface; `tests/e2e.sh:793-801` requires every line to report `ok`. The groups
below are copied from that script and are part of the workload gate, not
requirements of `ctrs-init` itself.

| ID | Group | Required surface | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-G01 | nft expressions | `reject`, `queue`, `ct label`, `socket transparent`, `tproxy`, `log group`, `limit`, `quota`, `connlimit`, `numgen`, `hash`, `synproxy`, `osf`, `dup`, `xfrm` | `absent` | `tests/kernel-features.sh:23-38` |
| CC-G02 | nft families | `netdev` ingress, `arp`, `bridge`, `inet` flowtable | `absent` | `tests/kernel-features.sh:39-47` |
| CC-G03 | iptables-nft | `NFQUEUE`, `NFLOG`, `recent`, `hashlimit`, `connlimit`, `string`, `u32`, `state`, `time`, `length`, `mac`, `TPROXY`, `TCPMSS`, `CT --notrack`, `ip6tables -t raw` | `absent` | `tests/kernel-features.sh:49-65` |
| CC-G04 | ebtables, ipset, IPVS | `ebtables -L`, `hash:net,net`, `list:set`, IPVS scheduler | `absent` | `tests/kernel-features.sh:66-73` |
| CC-G05 | tc | `netem`, `clsact`, `flower` with `action drop` | `absent` | `tests/kernel-features.sh:74-78` |
| CC-G06 | socket diagnostics | `ss -tan`, `ss -K` | `partial`: some sock_diag families exist; `ss -K` needs a probe | `tests/kernel-features.sh:80-82` |
| CC-G07 | link types | macvlan, ipvlan, VLAN, WireGuard, VRF, bond, Geneve, GRE, IPIP, IP6TNL, IFB | `absent` for these types in the source check | `tests/kernel-features.sh:84-98` |
| CC-G08 | IPsec | `ip xfrm state add` with ESP and HMAC-SHA256 | `absent` | `tests/kernel-features.sh:99` |
| CC-G09 | OCI image workload | Static and dynamic musl binaries, shells, coreutils, package managers, postgres, nginx, node, and BuildKit builds | `unverified` beyond BCTL-84's 43-check probe, which was written for a browser appliance | `tests/e2e.sh`, `conformance/smoke.sh`, `bench/native/pyramid.py` |
| CC-G10 | Long-lived services | SQLite build, nginx, dnsmasq, curl with TLS, chrony under SMP and churn | `planned` in the LC campaign as profile `services`; not yet qualified | `run.py run --profile services --candidate asterinas` |

## H. Build and distribution contract

| ID | Requirement | ctrs evidence | Asterinas at pin | Proof |
| --- | --- | --- | --- | --- |
| CC-H01 | Linux guest ABI reports a version that images accept; ctrs currently builds 6.18.58 | `docs/architecture.md:35`, `guest/kernel/build.sh` | Asterinas reports `Linux 5.13.0` in BCTL-84 | Probe image tooling that branches on `uname -r` |
| CC-H02 | Seventeen ctrs-specific guest kernel patches, including `/proc/ctrs/fsnotify` and five FUSE behavior patches | `guest/kernel/patches/` | `absent`: none of the ctrs patches is in this fork | Compare the named proc file and FUSE traces against Linux |
| CC-H03 | Guest kernel config includes namespaces, cgroup v2, seccomp, BPF syscall, overlayfs, ext4, virtiofs, nftables and veth | `guest/kernel/ctrs.config:42-47,103-115,120-137,146-169` | `partial`: most subsystems exist; `CONFIG_BPF_SYSCALL`, netfilter and the VZ-specific FUSE behavior do not | Per-row probes above, not a config-file diff |
| CC-H04 | No change to ctrs's on-disk formats or host↔guest wire protocol | `AGENTS.md:28-30` in ctrs | No kernel work may change them | `vm.json` and `ctrs-proto` tests, then a restart with the same data root |
| CC-H05 | Root daemon plus a single shared guest kernel remains the threat model; asterinas does not add multi-tenant claims | `docs/security.md:188-206` | Same constraint | `conformance/isolation.sh` |

## First probe to run

The fastest discriminator is CC-A04 plus CC-E04. If a container cannot get a
network namespace of its own and the agent cannot install a whole nftables
table, no amount of filesystem work makes `ctrs-init` usable. Run the existing
BCTL-84 probe harness once to refresh the compatibility table, then add a small
fixture that opens `NETLINK_NETFILTER` and one that calls `clone3` with
`CLONE_NEWNET`; both should fail on Asterinas today and pass on the Linux
reference. That gives the campaign a concrete first row and a reproducible
baseline before any kernel change is proposed.
