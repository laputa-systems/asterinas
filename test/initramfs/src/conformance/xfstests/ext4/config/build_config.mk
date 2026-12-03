# SPDX-License-Identifier: MPL-2.0

XFSTESTS_NEEDS_BLOCK_DEVICES := true
XFSTESTS_ATOMIC_NVME := true
XFSTESTS_IMAGE_PREFIX := xfstests_ext4
XFSTESTS_MKFS := mkfs.ext4 -F -b 4096 -I 128 -O ^64bit,^metadata_csum,^metadata_csum_seed
