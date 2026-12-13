# XSH clean ext2 restart: exact readback, shared unmount refusal

This diagnostic uses the same static Crabc-linked XSH
`cea5da89749987c2ed474c3a68b283f3cea1de559698af9a42ba5ac3754fc0d7`
as the [previous consumer qualification](forge-pvh-xsh-consumer.md#exact-crabc-linked-xsh).
No host disks, KVM, crash injection, kernel default, or runtime code changed.

Each kernel booted a fresh, separate synthetic 16 MiB ext2 image as its
only block device. XSH ran as PID 1, created, closed and re-read the same
binary record (including NUL and 0xff), successfully unmounted ext2, and
requested guest poweroff. QEMU exited 0 without a guest panic. Read-only
`e2fsck -fn` passed on both written images before the next boot.

| Pinned kernel | Writer (writable virtio, ext2 RW) | Fresh VM (same written disk, block RO and ext2 RO) |
|---|---|---|
| LLVM `3bf4b7d9a333e0b88391b41b5d230289f316c3cfb197180cb0dde59e4d5e41b1` | exact write/readback, clean unmount and poweroff | exact record read, then `umount`: EIO |
| Native Forge core/alloc alternate `33ea85a42856e90bc50b47458aa933222a4944aceff1e33fbd462ac97086db9b` | same | same |

Both readers emitted the exact fresh-boot data marker, then failed the
required unmount assertion; guest PID 1 raw wait status was 768 (exit 3).
A QEMU process exit of 0 was **not** a pass. The complete clean-reader
gate is still open; the fresh blank negative, writable-block/RO-mount
discriminator, reciprocal kernel readback and matched-musl disk matrix
were not verified before the executor reset. This is not evidence for
fsync or crash durability, and RO unmount EIO is shared with LLVM, not
a Forge-specific regression.

The pinned VFS unmount syncs before detaching. Ext2 filesystem sync calls
`sync_all()` then block-device sync; its end-write-session code separately
skips writes on read-only mounts. A second plausible source is dirty atime:
read paths set atime and the inode sync path can write back dirty inode
metadata. No block request trace was captured, so neither cause is proven.
Next try mounted/no-read, successful read under an unchanged-atime or
noatime condition, and a disposable writable-block clone mounted RO, logging
the QEMU block request types to discriminate a WRITE from a FLUSH refusal.

## Replay inputs

Build `disk.c` as a guest-only utility with Alpine GCC 15.2.0-r5
(`gcc -static -O2 -Wall -Wextra -Werror disk.c -o disk-helper`). This helper
provisions only the serial-identified virtio scratch device; it does not
write the test record. Use the existing Asterinas deterministic newc helper
to pack the same attested XSH and both guest files:
```sh
fixture=test/qualification/forge-pvh-xsh-ext2
# Compile disk-helper next to the guest fixture in a private copy.
PYTHONPATH=test/qualification python3 -B "$fixture/pack.py" \
  PRIVATE_FIXTURE XSH XSH_SHA256 CRABC_CPIO
# In the pinned Alpine QEMU root, with only a synthetic /mnt/*.ext2 image:
sh "$fixture/run.sh" write KERNEL CRABC_CPIO /mnt/PRIVATE.ext2 LOG KERNEL_SHA256 CPIO_SHA256
# Start a fresh QEMU process against an exact same writer image:
sh "$fixture/run.sh" read KERNEL CRABC_CPIO /mnt/PRIVATE.ext2 LOG KERNEL_SHA256 CPIO_SHA256
```

The 16 MiB blank seed used signature-verified Alpine e2fsprogs 1.47.4-r0,
`E2FSPROGS_FAKE_TIME=1797109913`, and
`mke2fs -q -F -t ext2 -b 4096 -I 128 -U 6c636f36-6164-4070-7465-723031323334 -E hash_seed=11111111-2222-3333-4444-555555555555 IMAGE`.
The packaged Alpine `mke2fs.conf` was used. Both blank seed and final
initramfs were independently packed twice with byte-identical outcomes.

| Evidence | SHA-256 |
|---|---|
| Synthetic blank ext2 | `179e506b7cd3063720ebeb2b70278ca48119711f6459cfe2cbe487563dde660a` |
| Final Crabc initramfs | `5c316578b044edd1133929fd87f12966c2b376ca5143415b95440e3310e94868` |
| LLVM writer disk after clean poweroff | `a837f154abd8fc217ceca3539e5c4507879aa16c5aa7e72f558705d74219df00` |
| Native Forge writer disk after clean poweroff | `217b3097ea5d47d3a71fc779ae5e3ec3d09b581666562824218c2893d4eeadb5` |
| Static disk helper | `c626c8c4cf8c3382c591eaf9993743c18ad7f8c638fe33cd7f9838b50bb68237` |
| Signed e2fsprogs APK | `c7a99a18206827b09f0cfa2373e6f1db0963845ad8468a378a3b99a7e716a0e8` |
| Signed e2fsprogs-libs APK | `2e067395a6981b06cfd2cd3abf0e6c6574f7ef64d02e01f75fc5323d4a337fb9` |

The synthetic disk images and logs were not retained by the cloud executor.
The exact helper source, XSH source and shell runner were reconstructed
and matched their pre-reset SHA-256 values. No binaries are included.

## Independent LLVM control: readonly atime writeback

A subsequent Cloud replay recovered the attested Crabc-linked XSH and the
exact LLVM ELF. The signed e2fsprogs recipe reproduced the blank ext2 hash
above. It used a freshly compiled helper and one shared diagnostic initramfs
(`8e3bac3a7d7d9dc9023d1d6bd1b8d3db15c5b59dc7563e4aa9b54fb5219cfc3d`).
This was not a second run with the earlier helper/initramfs byte hashes.

| Condition | Guest result | QEMU block trace |
|---|---|---|
| Mount RO on a read-only device; skip file read | Clean unmount and poweroff | No WRITE |
| Same mount and device; read the known record | Exact bytes, then unmount EIO / raw status 768 | One WRITE: sector 32, 8 sectors; device completion status 1 |
| Mount RO on a fresh read-only disk; check missing file | NotFound, then clean unmount and poweroff | No WRITE |
| Read identical record from a writable device clone mounted RO | Exact bytes; clean unmount and poweroff | Same one WRITE; the only changed on-disk byte was in the record inode's atime field |

QEMU traced `virtio_blk_handle_read`, `virtio_blk_handle_write`,
`virtio_blk_req_complete` and `blk_co_pwritev`. The read-only refusal
was a rejected WRITE to the inode table, not an unexplained flush failure.
Independent ext2 parsing found inode 12, atime offset 17800. The clone
changed atime from 1797155761 to 1797155787 with no other image byte changed.
The immutable control image digest remained
`6f92aaa63cc7da78cb793d3aa6526eca1c13a1e9098f102da0a40dc649a64b91`.
This identifies atime writeback on the LLVM control; the earlier native
Forge observation established the same unmount symptom, not a second
instrumented trace. Fix the atime path without suppressing real writable
writeback errors, and rerun the controls before closing this gate.
