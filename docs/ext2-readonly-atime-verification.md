# ext2 implicit atime on a read-only filesystem

The [source fix](https://github.com/laputa-systems/asterinas/commit/6bb4cf705d0be1cf366ff6045e3e7e65f4a28b1d)
prevents the ext2 buffered read, direct read and readdir paths from changing
implicit atime on a filesystem flagged read-only. The VFS explicit timestamp
setter, writeback, flush and error handling are unchanged. The earlier
[traced reproducer](https://github.com/laputa-systems/asterinas/blob/be2645f1acc5bd844e18285a2ac0750e395c8e6b/docs/forge-pvh-xsh-ext2.md#independent-llvm-control-readonly-atime-writeback)
established that a successful read had dirtied atime and tried to write
to the inode table during unmount.

## Cloud before/after

Built both revisions with the same source-matched OSDK, pinned
`nightly-2026-11-09` musl host toolchain, LLVM codegen and PVH config
(`cargo-osdk osdk build --boot-method vmm-direct --features pvh_boot`).
The QEMU 11.0.5 TCG replay used the previously published small
[ext2 witness](https://github.com/laputa-systems/asterinas/blob/d0c80727436ae1c443d93b4b0178bd9c643ef7db/docs/forge-pvh-xsh-ext2.md),
the attested Crabc-linked XSH and synthetic images only.

| Case | Observable guest result |
|---|---|
| Base, read-only virtio + ext2 RO, existing record | Exact record read, then unmount EIO; raw init wait status 768; no guest poweroff marker |
| Fixed, same read-only block device and image | Same exact record, clean unmount and guest poweroff; image SHA unchanged |
| Fixed, blank read-only disk | Missing record rejected as NotFound, clean unmount and poweroff; image SHA unchanged |
| Fixed, blank writable disk | Record created, closed and read back; clean unmount and poweroff; `e2fsck -fn` passed all five checks |
| Fixed, a fresh VM with the fixed writer's disk read-only | Exact record recovered; clean unmount and poweroff; writer image SHA unchanged |

QEMU exited 0 in all five cases, including the base failure. Acceptance
uses the guest markers and the immutable image checks, not just the host
process exit.

| Input | SHA-256 |
|---|---|
| Base `46170858960be42cf88cd0a456981b149a32e7f9` PVH ELF | `e48f0574bc12d66f17af3770739b1d0d1211e7b8a4db041b82595aa9bbb6cea3` |
| Fixed `6bb4cf705d0be1cf366ff6045e3e7e65f4a28b1d` PVH ELF | `86dfb14d09eeb840e2e00e564d472f61ae3b869f1f1d20f9291f31fb6d5f012f` |
| Crabc-linked XSH | `cea5da89749987c2ed474c3a68b283f3cea1de559698af9a42ba5ac3754fc0d7` |
| Guest initramfs used for all five tests | `4a0f41a945b7e407ec828a49ac7d8173c3e900f609ca1656c9e2c15c0bca6d39` |
| Seed image | `179e506b7cd3063720ebeb2b70278ca48119711f6459cfe2cbe487563dde660a` |
| Written input image for both read tests | `71dc594f3978297c53f354e83b8b2f3741d61f4567fa50e6a412823227a78b12` |
| Fixed writer image after successful fsck | `12abd7f8e5c85c28966230a0bb9bd3049a6b6fb6a244cd4b7b45e98f41857159` |

The boot matrix demonstrates the buffered-read regression and normal
writable operation. It does not separately qualify O_DIRECT/readdir
at runtime, remount races, bind-mount policy, error injection, native Forge,
KVM, or crash durability. No kernel default changed.
