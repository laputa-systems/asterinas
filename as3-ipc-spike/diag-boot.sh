#!/bin/sh
# Diagnostic-only boot with a quieter console (loglevel=4) to test whether
# getsockname_unmap_race is throughput-limited by serial WARN spam.
# NOT part of the matrix evidence.
set -u
export PATH=/usr/local/bin:/usr/bin:/bin:/home/josh/bin
SPIKE_DIR=/home/josh/repos/bctl/.work/asterinas-as3-ipc/spike
AST=/home/josh/repos/bctl/.work/asterinas-as3-ipc/asterinas
KERN=$AST/target/osdk/asterinas-osdk-bin.elf
INITRD=$SPIKE_DIR/guest/asterinas-probes.cpio.gz
GROUP=${1:?group}; TIMEOUT=${2:?timeout}
CFG=$SPIKE_DIR/fc/diag-$GROUP.json
UDS=$SPIKE_DIR/fc/diag-vsock-$GROUP.uds
LOG=$SPIKE_DIR/runs/diag-$GROUP.log
rm -f "$UDS"
cd "$AST"
KERNEL_PATH=$KERN INITRD_PATH=$INITRD \
	BOOT_ARGS="console=ttyS0 earlycon loglevel=4 astgroup=$GROUP" \
	VCPU=2 MEM=1024 FC_CONFIG_FILE=$CFG \
	bash tools/firecracker_args.sh boot >/dev/null
python3 - "$CFG" "$SPIKE_DIR/fc/testdisk.img" "$UDS" << "PYEOF"
import json, sys
cfg, disk, uds = sys.argv[1], sys.argv[2], sys.argv[3]
d = json.load(open(cfg))
d["drives"] = [{"drive_id": "testdisk", "path_on_host": disk,
                "is_root_device": False, "is_read_only": False}]
d["vsock"] = {"guest_cid": 3, "uds_path": uds}
json.dump(d, open(cfg, "w"), indent=2)
PYEOF
FC=/tmp/release-v1.16.1-x86_64/firecracker-v1.16.1-x86_64
rm -f "$LOG"
"$FC" --no-api --config-file "$CFG" >"$LOG" 2>&1 &
FCPID=$!
echo "boot $GROUP: fc pid $FCPID log $LOG"
for i in $(seq 1 "$TIMEOUT"); do
	sleep 1
	kill -0 $FCPID 2>/dev/null || break
	grep -aq "AST-GROUP $GROUP END" "$LOG" 2>/dev/null && break
done
if kill -0 $FCPID 2>/dev/null; then
	echo "firecracker still alive; killing"
	kill -KILL $FCPID 2>/dev/null
	echo "FIRECRACKER-KILLED" >>"$LOG"
else
	echo "firecracker exited on its own"
fi
wait $FCPID 2>/dev/null
echo done
