#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu
export LC_ALL=C
fail() { printf 'firecracker gate: %s\n' "$*" >&2; exit 1; }
pin() { [ "$(sha256sum "$1" | cut -d ' ' -f 1)" = "$2" ] || fail "unexpected SHA-256: $1"; }
[ "$#" -eq 7 ] || fail 'usage: FIRECRACKER FC_ARGS_SH KERNEL KERNEL_SHA256 INIT_ARCHIVE NO_INIT_ARCHIVE FRESH_OUT'
firecracker=$1 fc_args=$2 kernel=$3 ksha=$4 with_init=$5 without_init=$6 out=$7
marker=ASTERINAS_PVH_INIT_PID1_OK
pin "$firecracker" b33f46cd6d88834cf6a4f8d184f08f219809c636236bffd286d233a60602a2ba
[ "$("$firecracker" --version | head -1)" = 'Firecracker v1.18.0' ] || fail 'need Firecracker v1.18.0'
pin "$kernel" "$ksha"
pin "$with_init" 461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486
pin "$without_init" 2e78a4d30ab22c942efc0399e6932c058fb67d318339171e6cc3bab64a237332
[ -c /dev/kvm ] || fail '/dev/kvm is not available'
mkdir -m 700 "$out"
pid=
stop_vm() { if [ -n "$pid" ]; then kill -KILL "$pid" 2>/dev/null || true; fi; }
trap stop_vm EXIT
trap 'stop_vm; exit 130' INT
trap 'stop_vm; exit 143' TERM
run_case() {
    name=$1 archive=$2
    args=$(KERNEL_PATH=$kernel INITRD_PATH=$archive VCPU=1 MEM=1024 FC_CONFIG_FILE=$out/$name.json \
        BOOT_ARGS='console=ttyS0 earlycon loglevel=error i8042.exist rdinit=/init' bash "$fc_args" boot)
    printf '%s\n' "$args" >"$out/$name.argv"
    [ "$args" = "--no-api --config-file $out/$name.json" ] || fail "$name: unexpected launcher argv: $args"
    "$firecracker" --no-api --config-file "$out/$name.json" >"$out/$name.console" 2>&1 &
    pid=$!
    : >"$out/$name.kvm-fds"
    ticks=0
    while kill -0 "$pid" 2>/dev/null && [ "$ticks" -lt 3000 ]; do
        for fd in /proc/"$pid"/fd/*; do
            link=$(readlink "$fd" 2>/dev/null) || continue
            case "$link" in anon_inode:kvm-vm|anon_inode:kvm-vcpu*) printf '%s\n' "$link" >>"$out/$name.kvm-fds";; esac
        done
        ticks=$((ticks + 1))
        sleep 0.02
    done
    if kill -0 "$pid" 2>/dev/null; then
        kill -KILL "$pid"
        wait "$pid" || true
        printf 'timeout\n' >"$out/$name.exit"
        fail "$name: Firecracker still running after 60 s"
    fi
    status=0
    wait "$pid" || status=$?
    pid=
    printf '%s\n' "$status" >"$out/$name.exit"
    sort -u "$out/$name.kvm-fds" -o "$out/$name.kvm-fds"
    tr -d '\r' <"$out/$name.console" >"$out/$name.norm"
}
kvm_observed() {
    if ! { grep -qx 'anon_inode:kvm-vm' "$out/$1.kvm-fds" && grep -q '^anon_inode:kvm-vcpu' "$out/$1.kvm-fds"; }; then
        fail "$1: no KVM VM and vCPU descriptors observed"
    fi
}
exited_zero() { [ "$(cat "$out/$1.exit")" = 0 ] || fail "$1: Firecracker exited $(cat "$out/$1.exit")"; }
run_case init "$with_init"
grep -Fxq '[kernel] initramfs is ready' "$out/init.norm" || fail 'init: guest never reached the initramfs'
[ "$(grep -Fxc '[kernel] running /init as the init process' "$out/init.norm")" -eq 1 ] || fail 'init: /init not launched'
[ "$(grep -Fxc "$marker" "$out/init.norm")" -eq 1 ] || fail 'init: missing unique PID 1 marker'
kvm_observed init
exited_zero init
run_case missing-init "$without_init"
grep -Fxq '[kernel] initramfs is ready' "$out/missing-init.norm" || fail 'missing-init: guest never reached the initramfs'
! grep -Fq "$marker" "$out/missing-init.norm" || fail 'missing-init: false PID 1 marker'
grep -Fq 'neither an initramfs init nor a usable root filesystem was available' "$out/missing-init.norm" ||
    fail 'missing-init: no missing init/rootfs diagnostic'
kvm_observed missing-init
exited_zero missing-init
pin "$kernel" "$ksha"
printf 'PASS: Firecracker KVM guest reached PID 1 (exit %s); missing init rejected (exit %s)\n' \
    "$(cat "$out/init.exit")" "$(cat "$out/missing-init.exit")"