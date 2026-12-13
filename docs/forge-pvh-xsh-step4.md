# XSH process and filesystem under Forge PVH

Use the pinned Crabc-linked XSH executable
`cea5da89749987c2ed474c3a68b283f3cea1de559698af9a42ba5ac3754fc0d7`
from the [prior consumer check](forge-pvh-xsh-consumer.md#exact-crabc-linked-xsh).
The same executable is PID 1 and the child; no second userspace binary,
package install, shell, services, or network is required.

The composition follows the pinned XSH
[process primitives](https://github.com/laputa-systems/xsh/blob/5cfbcda1b38030662a7b9135a9b4e225c169f90a/tests/xsh/stdlib/process.xsh),
[wait-status examples](https://github.com/laputa-systems/xsh/blob/5cfbcda1b38030662a7b9135a9b4e225c169f90a/tests/xsh/stdlib/process_prims.xsh)
and [filesystem primitives](https://github.com/laputa-systems/xsh/blob/5cfbcda1b38030662a7b9135a9b4e225c169f90a/tests/xsh/stdlib/fs_prims.xsh).
The spawned child reads stdin through EOF and echoes the exact binary payload
including NUL and 0xff. PID 1 waits for exit 7, reads the resulting file,
then waits for a second child with empty stdin to close immediately and exit 0.
It checks create/write/read, renames without replacement, re-reads after
rename, and unlinks both files strictly. This is one boot and its temporary
filesystem; it says nothing about persistence across reboot or a block-device
filesystem.

Host preflight with the same Crabc executable passed both success markers.
Changing only the expected child status from 7 to 8 rejected the assertion,
exited 3, and emitted no markers. The guest variants use the very same archive
and differ only in that argument; pinned Asterinas logs raw wait status
768 for init exit 3. **Both** the exact stdout markers and init status
must match the selected case. A QEMU exit of 0 alone is never a pass.

| Immutable kernel | Expected 7 | Deliberate mismatch 8 |
|---|---|---|
| LLVM `3bf4b7d9a333e0b88391b41b5d230289f316c3cfb197180cb0dde59e4d5e41b1` | both markers; init 0 | failed status assertion; no markers; raw init status 768 |
| Mixed Forge `34e18c3d7cfb741b112c8db8bbc8544bba05c016d8a1de90ab2d0e5167bda963` | same | same |
| Native core/alloc alternate `33ea85a42856e90bc50b47458aa933222a4944aceff1e33fbd462ac97086db9b` | same | same |

All six cases used pinned QEMU 11.0.5 TCG and verified both kernel and
initramfs SHA before and after execution. Two separate packings were
identical, and all six reads used the same archive digest:
`c164936875617eed6aabc240ebf1b82aeb2d6cb1f949a1486ed5122a508aabbe`.
The parent script SHA-256 is
`5e4af9a55d17133bde1ce5ca82357dc835f941afa43a6991b69483f4dbb57d1b`;
the child script SHA-256 is
`26cf1652a54603151749125acbfe0d2792e5a64db106306f8bde0b93c30b025a`.

From the repo root:
```sh
case_dir=test/qualification/forge-pvh-xsh-step4
PYTHONPATH=test/qualification python3 -B "$case_dir/pack.py" \
  XSH "$case_dir/process-fs.xsh" "$case_dir/child.xsh" NEW_CPIO XSH_SHA256
# Run inside the same pinned Alpine QEMU root as the prior consumer check:
sh "$case_dir/run.sh" okay KERNEL CPIO LOG KERNEL_SHA256 CPIO_SHA256
sh "$case_dir/run.sh" mismatch KERNEL CPIO LOG KERNEL_SHA256 CPIO_SHA256
```

This compares **kernel** behavior with fixed Crabc userspace. The original
runtime-only `6b08c685…` guest was not recovered; this still uses the newer
audited alternate. No KVM, release, or default was changed.

## Matching musl control

An independent clean offline Forge `--no-store --no-llvm-fallback` build
reproduced the [previously attested musl control](https://github.com/joshuarli/crabc/blob/main/docs/evidence/native-consumer-closure.md#joint-guest-qualification-2026-12-13)
byte-for-byte: SHA-256
`7a0777644116bf6748d4756f4b7f54c7f06eda91999d36bc3f130c5427d402e6`,
31,981,168 bytes, no ELF interpreter or needed shared library. It uses the
same XSH source and Forge codegen as the Crabc executable, with the documented
musl link and allocator configuration and `SOURCE_DATE_EPOCH=1797109913`.
This compares the two runtime-and-allocator configurations, not only libc.

Two fresh packings using the same fixture scripts produced the musl initramfs
SHA-256 `9c7bb90f1b2bc90beee11fa6e46c843c9dd74ffd54597a93f60c3ab4562594d9`.
Both runtimes matched the expected outcomes on each of the three kernels:
both success markers and init 0 on the positive case; the expected failed
assertion, no success markers, and raw wait status 768 on the negative.
All twelve runs verified the exact kernel and initramfs before and after use.
This adds a fixed-kernel runtime control to the Step 4 witness, not disk
persistence, general libc compatibility or KVM evidence.
