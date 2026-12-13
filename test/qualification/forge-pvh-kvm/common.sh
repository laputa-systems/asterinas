# SPDX-License-Identifier: MPL-2.0
export LC_ALL=C
qemu=/usr/bin/qemu-system-x86_64
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
fail() { printf '%s: %s\n' "${0##*/}" "$*" >&2; exit 1; }
pin() { [ "$(sha256sum "$1" | cut -d ' ' -f 1)" = "$2" ] || fail "unexpected SHA-256: $1"; }
pin "$qemu" 14c01e9bd3cb1e3d6266712906b3fc1ad943716b14cbc697fe4e426c59388e68
pin /usr/share/qemu/bios-256k.bin ae6f6aa973aaccc143f57aa960fb035fd9de4daee4ad0cd713322f8c259e7650
pin /usr/share/qemu/pvh.bin 918ff03a118615c2f4611a5df2d9496aabe099b5cfaaf69e544ebf973305d59d
[ "$("$qemu" --version | head -1)" = 'QEMU emulator version 11.0.5' ] || fail 'need QEMU 11.0.5'
[ -c /dev/kvm ] && [ -r /dev/kvm ] && [ -w /dev/kvm ] || fail '/dev/kvm is not usable'

kvm_vm() {
    prefix=$1 seconds=$2
    shift 2
    status=0
    python3 -I "$here/qmp-run.py" "$prefix" "$seconds" "$qemu" -accel kvm -machine q35 -cpu max \
        -m 1024 -smp 1 -display none -monitor none -serial stdio -nic none -no-reboot "$@" || status=$?
    case "$status" in
        0) ;;
        3) fail "$prefix: KVM was not active";;
        4) fail "$prefix: VM did not exit within $seconds s";;
        *) fail "$prefix: QMP runner failed ($status)";;
    esac
    if ! { grep -q '"enabled": true' "$prefix.qmp.json" && grep -q '"present": true' "$prefix.qmp.json"; }; then
        fail "$prefix: no KVM proof in the QMP record"
    fi
    tr -d '\r' <"$prefix.serial" >"$prefix.norm"
    cat "$prefix.exit"
}
unique() { [ "$(grep -Fxc -- "$2" "$1")" -eq 1 ] || fail "$1: expected one line: $2"; }
absent() { ! grep -Eq -- "$2" "$1" || fail "$1: unexpected match: $2"; }