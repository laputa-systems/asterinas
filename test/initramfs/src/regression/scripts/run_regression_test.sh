#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -ex

echo 'diagnostic begins with ext2 symlink'
/test/fs/ext2/symlink
echo 'diagnostic begins socket bind stress'
/test/fs/ext2/unix_datagram_bind
echo 'diagnostic finished both cases'
