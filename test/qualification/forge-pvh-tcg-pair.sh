#!/bin/sh
# Replay paired QEMU TCG controls with the pinned Forge mixed-guest witness.
# This boot check does not inspect or authorize a link's provider provenance.
set -eu
export LC_ALL=C

fail() { printf 'PVH TCG gate: %s\n' "$*" >&2; exit 1; }
[ "$#" -eq 4 ] || [ "$#" -eq 7 ] || fail 'usage: BASELINE INITRD MISSING_INITRD FRESH_OUT [RAW_CANDIDATE OSDK_CANDIDATE EXPECTED_OSDK_SHA256]'
baseline=$(realpath "$1")
with_init=$(realpath "$2")
without_init=$(realpath "$3")
out=$4
qemu=/usr/bin/qemu-system-x86_64
marker=ASTERINAS_PVH_INIT_PID1_OK
sha() { sha256sum "$1" | cut -d ' ' -f 1; }
require_sha() { [ "$(sha "$1")" = "$2" ] || fail "unexpected SHA-256: $1"; }

require_sha "$baseline" 34e18c3d7cfb741b112c8db8bbc8544bba05c016d8a1de90ab2d0e5167bda963
require_sha "$with_init" 461de04aa5f2889ccdde29c68d8c3bf4fc1eecad5823c10d37cd357e44f43486
require_sha "$without_init" 2e78a4d30ab22c942efc0399e6932c058fb67d318339171e6cc3bab64a237332
require_sha "$qemu" 14c01e9bd3cb1e3d6266712906b3fc1ad943716b14cbc697fe4e426c59388e68
require_sha /usr/share/qemu/bios-256k.bin ae6f6aa973aaccc143f57aa960fb035fd9de4daee4ad0cd713322f8c259e7650
require_sha /usr/share/qemu/pvh.bin 918ff03a118615c2f4611a5df2d9496aabe099b5cfaaf69e544ebf973305d59d
version=$("$qemu" --version)
[ "$(printf '%s\n' "$version" | head -1)" = 'QEMU emulator version 11.0.5' ] || fail 'need QEMU 11.0.5'

mkdir -m 700 "$out"
out=$(realpath "$out")
sha256sum "$qemu" /usr/share/qemu/bios-256k.bin /usr/share/qemu/pvh.bin "$baseline" "$with_init" "$without_init" >"$out/inputs.sha256"
printf '%s\n' "$version" >"$out/qemu-version.txt"

machine() { od -An -tx1 -j18 -N2 "$1" | tr -d ' \n'; }
inspect_elf() {
    elf=$1 log=$2
    readelf -h -lW -nW "$elf" >"$log"
    grep -Eq 'Class: *ELF64$' "$log" || fail 'not ELF64'
    grep -Eq 'Data: .*little endian$' "$log" || fail 'not little endian'
    grep -Eq 'Type: *EXEC ' "$log" || fail 'not an executable ELF'
    [ "$(machine "$elf")" = 0300 ] || fail 'not OSDK postprocessed EM_386 ELF'
    grep -Eq 'Entry point address: *0x8001248$' "$log" || fail 'changed pinned ELF entry'
    grep -Eq '^ *NOTE +0x' "$log" || fail 'missing PT_NOTE'
    grep -Eq 'Xen +0x00000004.*0x00000012.*38 12 00 08' "$log" || fail 'missing pinned Xen PVH physical entry note (0x08001238)'
    if grep -Eq '^ *(INTERP|DYNAMIC) +0x' "$log"; then fail 'unexpected runtime loader'; fi
}
inspect_elf "$baseline" "$out/baseline-elf.txt"

if [ "$#" -eq 7 ]; then
    raw=$(realpath "$5")
    candidate=$(realpath "$6")
    candidate_sha=$7
    require_sha "$candidate" "$candidate_sha"
    [ "$candidate_sha" != "$(sha "$baseline")" ] || fail 'candidate is baseline'
    [ "$(machine "$raw")" = 3e00 ] || fail 'raw candidate has no EM_X86_64 tag'
    inspect_elf "$candidate" "$out/candidate-elf.txt"
    # OSDK rewrites only the two bytes of e_machine. Stream the rest, avoiding
    # a second large file or any modification of the native link artifact.
    [ "$(head -c 18 "$raw" | sha256sum)" = "$(head -c 18 "$candidate" | sha256sum)" ] &&
        [ "$(tail -c +21 "$raw" | sha256sum)" = "$(tail -c +21 "$candidate" | sha256sum)" ] ||
        fail 'OSDK postprocessing changed bytes outside e_machine'
    sha256sum "$raw" "$candidate" >>"$out/inputs.sha256"
fi

run_case() {
    rk=$1 archive=$2 log=$3 expected=$4
    status=0
    timeout -k 5 90 "$qemu" \
        -accel tcg -machine q35 -cpu max -m 1024 -smp 1 \
        -display none -monitor none -serial stdio -nic none -no-reboot \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
        -kernel "$rk" -initrd "$archive" \
        -append 'console=ttyS0 earlycon loglevel=error i8042.exist rdinit=/init' \
        >"$log" 2>&1 || status=$?
    printf '%s\t%s\n' "$(basename "$log")" "$status" >>"$out/exit.tsv"
    [ "$status" -eq "$expected" ] || fail "$log exited $status (expected $expected)"
    tr -d '\r' <"$log" >"$log.normalized"
    grep -Fxq '[kernel] initramfs is ready' "$log.normalized" || fail "$log did not reach guest initramfs"
    case "$expected" in
      33)
        grep -Fxq '[kernel] running /init as the init process' "$log.normalized" || fail "$log did not launch /init"
        [ "$(grep -Fxc "$marker" "$log.normalized")" -eq 1 ] || fail "$log missing unique PID 1 marker";;
      65)
        if grep -Fq "$marker" "$log.normalized"; then fail "$log has a false PID 1 marker"; fi
        grep -Fq 'neither an initramfs init nor a usable root filesystem was available' "$log.normalized" ||
            fail "$log did not report missing init/rootfs";;
      *) fail 'bad expected exit';;
    esac
}

run_case "$baseline" "$with_init" "$out/baseline-init.log" 33
run_case "$baseline" "$without_init" "$out/baseline-missing-init.log" 65
if [ "$#" -eq 7 ]; then
    run_case "$candidate" "$with_init" "$out/candidate-init.log" 33
    run_case "$candidate" "$without_init" "$out/candidate-missing-init.log" 65
    require_sha "$candidate" "$candidate_sha"
fi
sha256sum -c "$out/inputs.sha256" >/dev/null
printf '%s\n' 'PASS: paired PID 1 + missing-init under QEMU TCG; provider provenance is a separate gate'
