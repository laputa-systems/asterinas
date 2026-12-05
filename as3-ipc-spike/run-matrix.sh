#!/bin/sh
# Matrix runner for the as3-ipc worktree on threadripper.
# Usage: run-matrix.sh <logfile> <group>...
set -u
export PATH=/usr/local/bin:/usr/bin:/bin:/home/josh/bin
export SPIKE_DIR=/home/josh/repos/bctl/.work/asterinas-as3-ipc/spike
export ASTERINAS_SRC=/home/josh/repos/bctl/.work/asterinas-as3-ipc/asterinas
export FIRECRACKER_BIN=/tmp/release-v1.16.1-x86_64/firecracker-v1.16.1-x86_64
LOGFILE=$1
shift
echo "SPIKE_DIR=$SPIKE_DIR"
echo "ASTERINAS_SRC=$ASTERINAS_SRC kernel=$(sha256sum $ASTERINAS_SRC/target/osdk/asterinas-osdk-bin.elf | cut -d' ' -f1)"
cd "$SPIKE_DIR"
for g in "$@"; do
    sh "$SPIKE_DIR/guest/boot-one.sh" "$g" 300
done
echo MATRIX_DONE
