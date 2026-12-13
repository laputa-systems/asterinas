# Static XSH as PID 1 on two Forge PVH guests

The **same released XSH distribution binary** boots as `/init` on two audited
Asterinas kernel builds and executes the real SQLite example. This is not
the Crabc-linked XSH qualification and does not close the
[joint guest gate](https://github.com/joshuarli/crabc/blob/main/docs/roadmap.md#joint-guest-qualification).
The original `6b08c685…` runtime-only kernel was not used.

Both guests are from diagnostic Asterinas `0fb0860c0af7433a74af51f55e46dd0c69907b49`:
the earlier mixed control uses Forge guest crates with stock LLVM core/alloc;
the later native-pair guest uses native Forge core/alloc and the scoped
memory and i128 division/rem runtime. The latter is not the full
`compiler_builtins` build. Its [separate link receipt](https://github.com/laputa-systems/asterinas/blob/995bde3eddf13d2e16f2a2d9b0dbf41f44a67c0c/docs/forge-pvh-native-pair-opt0.md)
establishes provider ownership. No KVM, Firecracker, performance, or default
change is implied.

| Input | SHA-256 |
|---|---|
| Mixed control kernel | `34e18c3d7cfb741b112c8db8bbc8544bba05c016d8a1de90ab2d0e5167bda963` |
| Native-pair guest kernel | `33ea85a42856e90bc50b47458aa933222a4944aceff1e33fbd462ac97086db9b` |
| [Released static XSH](https://github.com/laputa-systems/xsh/releases/tag/release-439ecf3d859f6cd6bc04fb7d629fa773d35cf8a8) | `3d19fbd5fed823e9cc2b2b8abf39b3c8774d1784c218ce02d374e4040fd4bc2b` |
| Startup script (`print "ready"\n`) | `56f08934a60b3c05b056390a997dde5c56d3a16ab33a37a4a5ce2c23ea1573a2` |
| [SQLite script](https://github.com/laputa-systems/xsh/blob/5cfbcda1b38030662a7b9135a9b4e225c169f90a/examples/sqlite-settings.xsh) | `ac3882dd7731ee35d3451e0a78db4725dd69fc3b98502a81f11d86677b6af01e` |
| Startup initramfs | `de9aef5f54b9255d5b5b5ffed52f4c2ce90f0f00e4588022513e5f9670377c3d` |
| SQLite initramfs | `ccfe42acf1c541987d536d3bad67646e3fd873c1b3ee2e2c131e6fb4398d7a62` |
| Missing-init initramfs | `fca45c36c7b788497c27b802987c5373919622b40efe83225cd7c2406b5fb27c` |

Readelf found no ELF interpreter or dynamic NEEDED dependencies in XSH.
The same deterministic newc archives were reused across guests. Pack with
`PYTHONPATH=test/qualification python3 -B test/qualification/forge-pvh-xsh-initramfs.py XSH SCRIPT NEW_CPIO CASE XSH_SHA256`.
Cases are `startup`, `sqlite`, and `negative` (pass the startup script
for the unused negative script operand). The runner is
`sh test/qualification/forge-pvh-xsh-run.sh CASE KERNEL CPIO LOG KERNEL_SHA256`
inside the pinned Alpine QEMU 11.0.5 environment. It verifies QEMU and both
firmware digests and uses Q35, TCG, one vCPU, 1 GiB and no networking.

| Case | Mixed control | Native core/alloc |
|---|---|---|
| Startup | PID 1; exact `ready`; init result 0 | same |
| SQLite | PID 1; exact consecutive `1 rows updated` and `feature = enabled`; init result 0 | same |
| Missing `/init` | initramfs ready; no PID 1/workload output; missing init/rootfs diagnostic | same |

All six QEMU exits were 0. The positive exit criterion was the independently
checked guest serial init termination, not QEMU's process code alone. The
SQLite workload performs a committed upsert, rollback and query from
`/tmp/settings.sqlite`; this is not disk persistence or application-suite
qualification.

## Independent LLVM kernel comparison

The same three initramfs archives also passed on the retained LLVM PVH
kernel `3bf4b7d9a333e0b88391b41b5d230289f316c3cfb197180cb0dde59e4d5e41b1`
with the same pinned QEMU and VM arguments. Startup and SQLite each exited
from PID 1 with code 0 and identical required output; the missing-init
control reached initramfs and rejected without launching `/init`. All
three QEMU process exits were also 0. This distinguishes the pure LLVM
comparator from the previously tested mixed `34e18c3d…` kernel.
