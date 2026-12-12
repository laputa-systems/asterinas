# Asterinas compact PVH QEMU witness

Purpose: bounded diagnostic for one known Asterinas PVH ELF. An Asterinas kernel with Forge-compiled top-level/OSTD and LLVM-built dependencies is mixed. A strict all-Forge claim requires exact guest compiler receipts without fallback, including the OSDK-generated link crate and OSDK rebuild of core, alloc, and compiler_builtins. QEMU TCG does not replace the pinned Firecracker KVM and full-initramfs CI/Laputa gate.

Source baseline: Asterinas ffd189aad0deb2de2994658acab6f95c00267303; kernel/core/src/syscall/reboot.rs and syscall/arch/x86.rs validate poweroff syscall 169, while ostd/src/arch/x86/power.rs maps isa-debug-exit success/failure to host statuses 33/65. Initramfs setup ensures /dev/console. Marker is not a command line argument or part of the kernel, and init writes it only after observing PID 1 and opening /dev/console; exact full write plus status 33 is success. No file or VM host settings outside a dedicated scratch directory.

Mechanically tested on an x86-64 build host: GNU as and ld built a static ELF without PT_INTERP/dynamic section; excluded native non-PID1 returned 97 silently; Python validated entry/data/padding and the trailer-only control; sizes ELF 8,960 B, compressed positive 549 B, negative 51 B in this build. No QEMU boot was run because the environment has neither QEMU nor KVM. The positive guest marker and exit test below remain proposed.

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

Use matching already-built OSDK, and VDSO_LIBRARY_DIR pointing at repo-pinned linux_vdso 8af571775a3d3a1df3e84fc9709b9d6b160c771a (vdso_x86_64.so SHA256 27cd7bf576a92fa48a891c05988f52fac35b7374d5b9650d6b035e477c5d93a3). From Asterinas kernel directory, `cargo osdk build --boot-method vmm-direct --features pvh_boot --initramfs /absolute/path/init.cpio.gz` (LLVM reference first; OSDK appends the environment's RUSTFLAGS to its guest build config, so Forge only on the candidate boot lane, with exact plugin and no silent fallback). Direct OSDK avoids Make's Nix-built full initramfs; don't bypass its Rust/link flags. Read actual ELF output path and check `readelf -l -n` for LOAD and NOTE, including Xen PVH descriptor. Pin QEMU binary by version and hash if making a receipt.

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

### Executed Forge diagnostic

The branch validated the controls with both backends on QEMU 11.0.5 TCG. The
source was Asterinas `ffd189aad0deb2de2994658acab6f95c00267303`, with
`OSDK_LOCAL_DEV=1` when building the host `cargo-osdk` and the pinned vDSO
above. The Forge plugin was built from
[`b7efc558`](https://github.com/laputa-systems/forge/commit/b7efc55828de3dc7626ff3a26f875d9961c133ad)
for nightly-2026-11-09, SHA-256
`7312609abaa55ac050d043f843eeffcda51dbc553f096fe1b26ac091472ad9b1`.
Both OSDK-generated Cargo.lock files matched at
`4507d7da1a39eb2e416070cbd8e29cf9b31023c7a7b801ccd20591925f181d17`.

The LLVM-only reference kept OSDK's default sysroot build. The Forge
diagnostic used a separate target directory and an explicit scratch Cargo
launcher. For the generated `asterinas-run-base` checkout only, it removed
exactly `-Zbuild-std=core,alloc,compiler_builtins` and
`-Zbuild-std-features=compiler-builtins-mem`, failing unless both were
present. It delegated all other arguments unchanged to the same pinned
Cargo. This selects the stock LLVM-built November 9 guest sysroot openly;
it is not a production flag. The guest build was given only the Forge
plugin via `RUSTFLAGS=-Zcodegen-backend=<pinned-absolute-plugin>`,
`FORGE_EXPERIMENTAL_X86_NONE=1` and `FORGE_NO_LLVM_FALLBACK=1`,
with `__FORGE_LLVM_CODEGEN` unset.

| Build | ELF SHA-256 | Positive | Same-ELF no-init |
| --- | --- | --- | --- |
| LLVM reference | `45aa14c4f2600d6f112f021a9517e462aabe75e86df15ffcec44068cefdf876d` | Exact PID 1 marker, exit 33 | No marker, exit 65 |
| Forge guest crates with prebuilt sysroot | `3bf4b7d9a333e0b88391b41b5d230289f316c3cfb197180cb0dde59e4d5e41b1` | Exact PID 1 marker, exit 33 | No marker, exit 65 |

The Forge ELF contained the Xen PVH entry note. This was a single-vCPU TCG
boot diagnostic, not Firecracker/KVM or Forge-built sysroot qualification.
No artifact promotion or default changes were made.
