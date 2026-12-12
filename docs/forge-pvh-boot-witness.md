# Asterinas compact PVH QEMU witness

Purpose: bounded diagnostic for one known Asterinas PVH ELF. An Asterinas kernel with Forge-compiled top-level/OSTD and LLVM-built dependencies is mixed. A strict all-Forge claim requires exact guest compiler receipts without fallback, including the OSDK-generated link crate and OSDK rebuild of core, alloc, and compiler_builtins. QEMU TCG does not replace the pinned Firecracker KVM and full-initramfs CI/Laputa gate.

Source baseline: Asterinas ffd189aad0deb2de2994658acab6f95c00267303; kernel/core/src/syscall/reboot.rs and syscall/arch/x86.rs validate poweroff syscall 169, while ostd/src/arch/x86/power.rs maps isa-debug-exit success/failure to host statuses 33/65. Initramfs setup ensures /dev/console. Marker is not a command line argument or part of the kernel, and init writes it only after observing PID 1 and opening /dev/console; exact full write plus status 33 is success. No file or VM host settings outside a dedicated scratch directory.

Mechanically tested on an x86-64 build host: GNU as and ld built a static ELF without PT_INTERP/dynamic section; excluded native non-PID1 returned 97 silently; Python validated entry/data/padding and the trailer-only control; sizes ELF 8,960 B, compressed positive 549 B, negative 51 B in this build. The original fixture-only environment did not have QEMU or KVM; later exact replay results are below.

From empty scratch, save as init.S:

```asm
.global _start
.text
_start:
    mov $39,%eax                     # getpid
    syscall
    cmp $1,%eax
    jne fail
    mov $2,%eax                      # open("/dev/console", O_WRONLY, 0)
    lea console(%rip),%rdi
    mov $1,%esi
    xor %edx,%edx
    syscall
    test %rax,%rax
    js fail
    mov %eax,%edi
    mov $1,%eax                      # write(console, marker, marker_len)
    lea marker(%rip),%rsi
    mov $marker_len,%edx
    syscall
    cmp $marker_len,%rax
    jne fail
    mov $169,%eax                    # reboot(POWER_OFF)
    mov $0xfee1dead,%edi
    mov $0x28121969,%esi
    mov $0x4321fedc,%edx
    xor %r10d,%r10d
    syscall
fail:
    mov $60,%eax                     # exit(97) if any check or poweroff fails
    mov $97,%edi
    syscall
    ud2
.section .rodata
console: .asciz "/dev/console"
marker: .ascii "ASTERINAS_PVH_INIT_PID1_OK\n"
.set marker_len, .-marker
.section .note.GNU-stack,"",@progbits
```

Save as pack.py (one-time scratch fixture helper; requires only standard Python):

```python
import gzip, pathlib, struct, sys
src = pathlib.Path(sys.argv[1]).read_bytes()
assert src[:5] == b"\x7fELF\x02" and struct.unpack_from("<HH", src, 16) == (2, 62)
def pad(x):
    return x + b"\0" * (-len(x) % 4)
def entry(name, mode, data, ino):
    name = name.encode() + b"\0"
    fields = (ino, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0)
    return pad(("070701" + "".join("%08x" % v for v in fields)).encode() + name) + pad(data)
trailer = entry("TRAILER!!!", 0, b"", 2)
positive = gzip.compress(entry("init", 0o100755, src, 1) + trailer, mtime=0)
negative = gzip.compress(trailer, mtime=0)
if len(sys.argv) == 4:
    pathlib.Path(sys.argv[2]).write_bytes(positive)
    pathlib.Path(sys.argv[3]).write_bytes(negative)
else:
    p, n = gzip.decompress(positive), gzip.decompress(negative)
    assert p[:6] == b"070701" and p[110:115] == b"init\0"
    assert int(p[54:62], 16) == len(src) and p[116:116+len(src)] == src
    assert p[116+len(src)+(-len(src)%4):] == n and n[110:121] == b"TRAILER!!!\0"
    print("ELF and positive/negative archive structure passed:",len(src),len(positive),len(negative))
```

```sh
as --64 -o init.o init.S
ld -m elf_x86_64 -static -o init init.o
readelf -l -d init  # require no INTERP segment and no dynamic section
python3 pack.py init init.cpio.gz no-init.cpio.gz
sha256sum init init.cpio.gz no-init.cpio.gz
```

Use matching already-built OSDK, and VDSO_LIBRARY_DIR pointing at repo-pinned linux_vdso 8af571775a3d3a1df3e84fc9709b9d6b160c771a (vdso_x86_64.so SHA256 27cd7bf576a92fa48a891c05988f52fac35b7374d5b9650d6b035e477c5d93a3). From Asterinas kernel directory, `cargo osdk build --boot-method vmm-direct --features pvh_boot --initramfs /absolute/path/init.cpio.gz` for the LLVM reference. For Forge, verify the actual guest Cargo invocation explicitly selects the backend; a parent RUSTFLAGS setting alone did not survive OSDK.. Direct OSDK avoids Make's Nix-built full initramfs; don't bypass its Rust/link flags. Read actual ELF output path and check `readelf -l -n` for LOAD and NOTE, including Xen PVH descriptor. Pin QEMU binary by version and hash if making a receipt.

```sh
KERNEL=/absolute/path/to/asterinas-osdk-bin.elf
run_vm() {
    archive=$1
    log=$2
    status=0
    timeout -k 5s 90s qemu-system-x86_64 \
        -accel tcg -machine q35 -cpu max -m 1024 -smp 1 \
        -display none -monitor none -serial stdio -nic none -no-reboot \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
        -kernel "$KERNEL" -initrd "$archive" \
        -append 'console=ttyS0 earlycon loglevel=error i8042.exist rdinit=/init' \
        >"$log" 2>&1 || status=$?
    printf '%s\n' "$status"
}
has_marker() { tr -d '\r' <"$1" | grep -qx 'ASTERINAS_PVH_INIT_PID1_OK'; }
positive=$(run_vm init.cpio.gz positive.log)
test "$positive" -eq 33 && has_marker positive.log || exit 1
negative=$(run_vm no-init.cpio.gz negative.log)
if has_marker negative.log || [ "$negative" -eq 33 ]; then exit 1; fi
printf 'positive=%s negative=%s\n' "$positive" "$negative"
```

Expected positive only: marker and 33. Panic 65, generic QEMU 1 and timeout 124/137 are not positive. Negative control uses the same guest ELF and exact same boot arguments with only the archive replaced, so a serial line replay or kernel-command-line echo cannot masquerade as scheduled userspace. A negative generic host setup error isn't informative; collect log to confirm the negative got into the guest (panic or no-init diagnostic is useful). Repeat positive on exact same inputs under LLVM and Forge. Only try SMP separately after the single-vCPU diagnostic.

### Executed controls and Forge link blocker

Both controls passed single-vCPU QEMU 11.0.5 TCG at Asterinas
`ffd189aad0deb2de2994658acab6f95c00267303`, with the pinned vDSO and
a same-checkout `OSDK_LOCAL_DEV=1` host OSDK. A previous version of
this receipt called the second control Forge-compiled. That was wrong:
Cargo fingerprints show the wrapper omitted the build-std arguments but
OSDK dropped the parent backend flag.

| Build | ELF SHA-256 | Positive | Same-ELF no-init |
| --- | --- | --- | --- |
| LLVM guest and rebuilt sysroot | `45aa14c4f2600d6f112f021a9517e462aabe75e86df15ffcec44068cefdf876d` | PID 1 marker, exit 33 | No marker, exit 65 |
| LLVM guest and prebuilt sysroot | `3bf4b7d9a333e0b88391b41b5d230289f316c3cfb197180cb0dde59e4d5e41b1` | PID 1 marker, exit 33 | No marker, exit 65 |
| Explicit Forge guest and prebuilt sysroot | `f3c4a058863a8ad332eb2a0d9f7dd0b9e47da08aa566a10cef6e83797a5057f5` | Not booted: missing Xen PVH note | Not run |

The fresh launcher injected the Forge plugin directly into the validated
guest Cargo command. OSDK-link crate and OSTD fingerprints both include
the exact [Forge plugin](https://github.com/laputa-systems/forge/commit/b7efc55828de3dc7626ff3a26f875d9961c133ad),
SHA-256 `7312609abaa55ac050d043f843eeffcda51dbc553f096fe1b26ac091472ad9b1`.
Lock SHA-256 matched the earlier controls
(`4507d7da1a39eb2e416070cbd8e29cf9b31023c7a7b801ccd20591925f181d17`).
This verified Forge compilation and the final linked output, not boot.

Forge emits the Xen note into a separate OSTD assembly archive member.
That member defines no symbol to trigger archive extraction. The
linker's `KEEP` retains sections only from extracted members, so the
final output has an empty `.note.Xen` while the boot entry symbol still
exists. Fix member reachability, verify the final note, and rerun the
same positive/no-init controls. Firecracker/KVM and Forge-built sysroot
qualification remain separate. No hardware or default change.

### Explicit launcher and Xen note compatibility

From a tracked-clean checkout with a same-checkout `OSDK_LOCAL_DEV=1`
`cargo-osdk`, Linux x86-64 musl Nov 9 Rust, the reviewed Forge backend,
GNU binutils, the pinned vDSO directory and an offline Cargo cache:

```sh
sh test/qualification/forge-pvh-prebuilt.sh \
  "$SCRATCH" "$ASTERINAS" "$CARGO" "$TOOLCHAIN" "$CARGO_OSDK" \
  "$FORGE_BACKEND" "$INITRAMFS" "$VDSO_DIR" "$CARGO_CACHE_SEED"
```

Paths are absolute. The launcher checks the generated guest command,
inserts the exact backend at that invocation, and removes only the two
build-std arguments to select the pinned LLVM-built guest sysroot. It
writes receipts only to a fresh private scratch directory. It builds and
checks the ELF; it does not start a VM. The shell fixture passed the mock
positive and eight negative controls, including swallowed build, changed
flags and an OSDK built against a different checkout.

The x86 boot source now puts the optional Xen note in the live BSP
assembly member. The reduced pinned linker control proved a split note
is dropped, the non-PVH build emits no note, and the co-located PVH
descriptor matches the linked `__pvh_boot`. The fresh full kernel link
verified 129 guest Cargo fingerprints with the exact Forge backend and
ELF SHA-256 `a915d819e9074e34452ff3d943705892c679a645b957bef89a019b2679bb4cc8`.
Its loadable Xen note points to `0x08001238`, the linked boot entry.

The first true Forge TCG replay entered 64-bit guest code but did not
reach userspace. It shut down after an invalid instruction at
`GS::read_base` with CR4.FSGSBASE unset; QEMU's uninformative exit 0 is
not a pass. The LLVM controls above still pass. The next gate is fixing
that divergence and rerunning the same positive and no-init controls.
No default changed or Firecracker/KVM tested.

### Verified Forge PID-1 boot with the prebuilt sysroot

The [Forge CPUID fix](https://github.com/laputa-systems/forge/commit/be0fe2bc0c1ecd2589563326bbbde750eb69b36f)
separates kernel hardware discovery from hosted Rust feature dispatch.
The exact Linux musl Nov 9 plugin (`8c65638e532d0a71546b8e204cbef777184048095d430f2b613d9464f58483e8`)
matched all four hardware registers in 12 canonical and nine
alternative-form CPUID queries. Hosted masking remained unchanged.

Fresh opt-in OSDK link on the co-located note source verified all 129
guest lib/bin Cargo fingerprints include that exact plugin, including
OSTD and the OSDK link crate. Generated lock SHA-256 remained
`4507d7da1a39eb2e416070cbd8e29cf9b31023c7a7b801ccd20591925f181d17`.
The final Xen descriptor matched linked `__pvh_boot=0x08001238`.

| Exact ELF SHA-256 | Positive | Same ELF, no init |
| --- | --- | --- |
| `34e18c3d7cfb741b112c8db8bbc8544bba05c016d8a1de90ab2d0e5167bda963` | PID 1 marker and exit 33 | No marker, exit 65 |

This is the first confirmed Forge guest boot in this witness: QEMU 11.0.5
single-vCPU TCG, direct guest Forge backend and explicit pinned LLVM-built
Nov 9 guest sysroot. Forge-built sysroot archives and Firecracker/KVM
remain separate qualification gates. No production artifact or default
backend changed.

### Opt-in Firecracker setup on the qualification host

With a clean [Buildlib checkout at `c7f060e8`](https://github.com/laputa-systems/buildlib/commit/c7f060e8352fee25a262134ee8f0d3d50e29f7b9)
and an absolute, user-private scratch or cache path:

```sh
sh test/qualification/setup-firecracker.sh "$BUILDLIB_CHECKOUT" "$PRIVATE_CACHE"
```

The helper uses Buildlib's existing bootstrap, verified source-input
lock and safe archive extractor to prepare the official pinned
[Firecracker v1.18.0](https://github.com/firecracker-microvm/firecracker/releases/tag/v1.18.0)
for Linux x86-64. It does not change system packages, PATH, or KVM
permissions. It verifies the exact member digest, architecture, lack of
an ELF interpreter or dynamic dependencies, and executable version
before returning the absolute binary path. Keep it local to this
qualification setup.

Threadripper cold and warm installs passed; a modified cached executable
was rejected. The verified Firecracker process started with its default
seccomp and a private Unix socket, reported v1.18.0 and Not started, and
accepted and read back a one-vCPU/128-MiB machine configuration. It shut
down without starting a guest. That proves setup and API operation, not
Firecracker's KVM guest execution or an Asterinas boot.
