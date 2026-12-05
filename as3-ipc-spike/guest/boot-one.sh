#!/bin/sh
# boot-one.sh GROUP TIMEOUT_SECS -- boot Asterinas via Firecracker for one group.
# Uses the fork's tools/firecracker_args.sh for the base config, then merges
# drives + vsock (documented Firecracker API fields). Runs Firecracker
# detached, drives vsock for group boot, waits for the group end marker, and
# reports whether Firecracker exited on its own (clean termination) or had to
# be killed.
# Env overrides: ASTERINAS_SRC (fork checkout), FIRECRACKER_BIN, SPIKE_DIR.
set -u
SPIKE_DIR=${SPIKE_DIR:-/home/josh/repos/bctl/.work/asterinas-spike}
GROUP=${1:?group}; TIMEOUT=${2:?timeout}
AST=${ASTERINAS_SRC:-$SPIKE_DIR/asterinas}
KERN=$AST/target/osdk/asterinas-osdk-bin.elf
INITRD=$SPIKE_DIR/guest/asterinas-probes.cpio.gz
CFG=$SPIKE_DIR/fc/vm-$GROUP.json
UDS=$SPIKE_DIR/fc/vsock-$GROUP.uds
LOG=$SPIKE_DIR/runs/$GROUP.log
rm -f "$UDS"
cd "$AST"
KERNEL_PATH=$KERN INITRD_PATH=$INITRD \
	BOOT_ARGS="console=ttyS0 earlycon loglevel=7 astgroup=$GROUP" \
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
FC=${FIRECRACKER_BIN:-/tmp/release-v1.16.1-x86_64/firecracker-v1.16.1-x86_64}
rm -f "$LOG"
"$FC" --no-api --config-file "$CFG" >"$LOG" 2>&1 &
FCPID=$!
echo "boot $GROUP: fc pid $FCPID log $LOG"
DIALRC=skip
if [ "$GROUP" = boot ]; then
	for i in $(seq 1 90); do
		sleep 1
		grep -aq "VSOCK-ECHO listening" "$LOG" 2>/dev/null && break
	done
	if grep -aq "VSOCK-ECHO listening" "$LOG" 2>/dev/null; then
		sleep 1
		python3 "$(dirname "$0")/vsock-dial.py" "$UDS" 4242 "vsock-ping-asterinas-$GROUP" 2>&1 | tee "$LOG.dial"
		DIALRC=$?
	else
		echo "vsock listen marker not seen"
		DIALRC=listen-timeout
	fi
fi
for i in $(seq 1 "$TIMEOUT"); do
	sleep 1
	kill -0 $FCPID 2>/dev/null || break
	grep -aq "AST-GROUP $GROUP END" "$LOG" 2>/dev/null && break
done
if grep -aq "AST-GROUP $GROUP END" "$LOG" 2>/dev/null; then
	for i in $(seq 1 30); do kill -0 $FCPID 2>/dev/null || break; sleep 1; done
fi
if kill -0 $FCPID 2>/dev/null; then
	echo "boot $GROUP: firecracker still alive after group end/timeout; killing"
	kill -KILL $FCPID 2>/dev/null
	echo "FIRECRACKER-KILLED" >>"$LOG"
else
	echo "boot $GROUP: firecracker exited on its own"
fi
wait $FCPID 2>/dev/null
echo "boot $GROUP done dial=$DIALRC"
