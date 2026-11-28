# ctrs VZ admission diagnostic

The Asterinas ARM64 image timed out on Apple Silicon VZ. The matching Linux diagnostic reached PID 1 and connected to the host over vsock. A bare entry probe confirmed VZ loads an Image with the candidate's text offset at `0x70200000` and enters it at EL1 with an FDT pointer. Asterinas checks for entry at `0x40200000`. The Linux guest also found modern virtio PCI devices, which require ARM PCI support. CC-GP and ctrs agent acceptance remain open.

## Readiness

| Boundary | Observed outcome |
| --- | --- |
| ctrs daemon | Started in isolated state and accepted the local wake request in both candidate runs. |
| VZ start | The source at `crates/ctrs/src/guest.rs:237` waits for the guest only after `Vm::start` returns; `crates/ctrs-vmm/src/apple.rs:98` returns from start after VZ reports success. The installed binary's exact source revision is unverified, so this is a source-backed inference from the recorded timeout. |
| Candidate connection and console | Both wake requests returned HTTP 500 with `guest did not connect within 10 s`; each console was zero bytes. The second launcher's exact messages are in [candidate-host.txt](candidate-host.txt). |
| Entry contract | The diagnostic Image had the candidate's text offset `0x200000`, flags `0x2` and ARM64 magic. It invoked PSCI system-off only when its entry was `0x70200000`, `CurrentEL` was EL1 and `x0` pointed to FDT magic. The host observed guest stop. Probes expecting `0x40200000` or `0x70000000` timed out. No Asterinas VZ PID 1 output or device I/O was observed. |
| VZ topology | Linux reports RAM starting at `0x70000000`, GICv3, PSCI over HVC, and a PCI ECAM window starting at `0x40000000`. Eight virtio functions used modern PCI. See [layout output](layout-console.txt) for interrupt and device IDs. |
| Linux control | The same CPIO reached PID 1, read 512 bytes from `/dev/vda`, created and joined a pthread with separate child and parent TLS, and connected over vsock. The expected HTTP 500 `failed to fill whole buffer` followed because the probe closes without sending ctrs `Hello`. See [linux-console.txt](linux-console.txt). |
| Timer and entropy | The Linux VZ layout probe observed a 24 MHz virtual timer, monotonic time advancing across sleep, and eight bytes from `getrandom`. The call does not identify the entropy source. |
| Asterinas ARM64 QEMU | Disabling kache path normalization produced a kernel that reached PID 1 under QEMU. The original probe printed a 512-byte block read, separate pthread TLS values, and successful join. QEMU exited after the poweroff request. No vsock device was attached. |
| Native legacy clone | The same ARM64 initramfs passed TLS, child-TID set and clear, and futex wake on Linux VZ. Asterinas QEMU ran the child and reaped it, but failed all four effects. The clone3-backed glibc pthread result is a separate observation. |
| Shutdown and cleanup | The Linux probe requested poweroff; guest-initiated clean VZ stop was not independently established. The second candidate shutdown request returned HTTP 204 and the bounded daemon exited 0. `ps -p 25213,25216` and `lsof .work/tmp/data/vm/data.img` each exited 1 with no output, and the isolated socket was absent. The VZ XPC process could not be attributed independently amid other VMs. |

The Linux console has CRLF normalized to LF. errno values printed after successful calls are stale. Agent handshake and container lifecycle remain open.

## Inputs and provenance

The Asterinas source was `167c0538c1af1d7073cf958a0a3ec761d98dac18`, with roadmap amendment `0c796c9cbd2`. The exact binary inputs and generated lock were:

| Input | SHA-256 |
| --- | --- |
| Asterinas ARM64 Image | `d51af99e7d1b83040a2ebda1eca10f99376fe5ef24b190b7dc64f0a2659fcb1d` |
| Linux ARM64 control Image | `c159b9d4579c1de570848ce9c5816a7c9e6f9af0f7ed453f265caad9751b7841` |
| Uncompressed newc initramfs | `050890cd0ed69301b689f4c0806bb84794772502efeb75a597656d6202767681` |
| Static ARM64 glibc `/init` | `f285a933855b9a54adaf66fb1d61d4534f266f4ff9eb967464bdc7ee838abace` |
| [OSDK generated workspace lock](kernel-build.Cargo.lock) | `0113d3814dd0b5e21c10a3ae3f4176cf29f2f247ff3c36a91d0935addb2e58bb` |
| Signed ctrs host | `9242ab22e0cb4f841b25ceaa9a8816ed17f00a37faaf53f6f501a2cd78c92824` |

The signed host resolved to `/Users/josh/repos/ctrs/target/release/ctrs` and had the `com.apple.security.virtualization` entitlement. Its exact source revision was not established. The Linux control Image was copied from `/Users/josh/repos/ctrs/guest/out/Image`; the installed asset had changed during the work, so the earlier Linux control used a different Image and is not used as the paired result.

The Linux control Image embeds `Linux version 6.18.58`, GCC `14.2.0`, GNU ld `2.44`, and build time `Sat Nov 28 20:19:51 UTC 2026`. The adjacent `guest/out/.config` had SHA-256 `2debbf38bd58673ccbaa93d3d2a55280c4f686bff114c6c63bdab49865d118ba`; both files had modification time `2026-11-28T12:19:59-0800`. The config says `CONFIG_IKCONFIG` is disabled. The current `guest/kernel/build.sh` defaults to 6.18.58, but local `guest` and `target` searches found no receipt binding the Image hash to that config, a Linux source revision, or the exact ctrs patches. The kernel source inputs changed after the Image timestamp. Matching version and timestamps do not establish provenance. The GPL-2.0-only Linux Image's corresponding source and exact build configuration remain unverified.

The Apple Silicon host reports `Mac17,7`, macOS `27.2` and build `26B123`. Both VMs used one CPU, 1024 MiB and `console=hvc0 rdinit=/init panic=-1 rcupdate.rcu_expedited=1 swiotlb=noforce`. ctrs source configures VZ generic platform, virtio console, entropy, balloon, vsock, block, NAT and a host share. Rosetta remains unverified. The block attachment uses Cached and Fsync. The VMs used separate clones of a template with clean ext4, 4096-byte blocks, 268435456 blocks, UUID `58a5d5dd-4ea0-468c-9893-f49de838ae76`, and features `has_journal ext_attr resize_inode dir_index orphan_file filetype extent 64bit flex_bg metadata_csum_seed sparse_super large_file huge_file dir_nlink extra_isize metadata_csum`.

The dev image was `asterinas/dev:0.19.0-20261012`, ID `sha256:6a62f4eb57337e23733f3b40036bbbea5b022c972f21ed9557ad9a4437848306`, with Rust nightly 2026-07-21, GCC 13.3.0 and GNU cpio 2.15. The cached Linux `cargo-osdk` was SHA-256 `74e2fc47e4180751fc543c95fff9e72a9f9eab84c152fa4b4c7968b92f0cd27a`. kache 2.0.0-rc.2 and its engine came from local image `tinyland-tests:local`, ID `sha256:f9ba1dcdf8f36e5564325259938ed73a3fc9bb78f51ae10ab4e1624155903ed0`; their SHA-256 values were `1a0b7ef3eb012a68e8b68402aca081a5cc4bf1115e7d3dc4d126bd02f799d7d0` and `af534a31b3085483b0d7d5f5d6f853d116587b0402abfbe6e0b9e1d5799fdb28`.

OSDK generated a separate Cargo workspace and resolved its own lock without `--locked`. The generated workspace selected `time` 0.3.55 and the repository root lock pins 0.3.53. A later rebuild kept the generated lock hash and produced Image SHA-256 `52fe7fd7788208151d619f455da239af5aa407c083990b0edbd3f85e799588a4`. Exact kernel reconstruction remains open.

## Replay the recorded guest inputs

The tested kernel images, initramfs and signed host binary are retained in `~/backups/openorange/asterinas/ctrs-vz-20261128`. The backup also contains a clone of the local data template. The recorded ext4 metadata identifies the template used in the original runs. Those runs did not record a whole-image hash.

Run from this directory on the owned Apple Silicon host. Verify the retained binary hashes before launching. Use fresh isolated paths, a short relative socket path and a disposable clone of the data template.

```sh
receipt="$HOME/backups/openorange/asterinas/ctrs-vz-20261128"
mkdir -p .work/tmp/home .work/tmp/data/vm .work/tmp/state
cp -c "$receipt/data-template.img" .work/tmp/data/vm/data.img
env HOME="$PWD/.work/tmp/home" CTRS_GUEST_DIR="$receipt/candidate" CTRS_DATA_DIR="$PWD/.work/tmp/data" CTRS_STATE_DIR="$PWD/.work/tmp/state" CTRS_SOCKET=.work/tmp/engine.sock CTRS_CPUS=1 CTRS_MEMORY_MIB=1024 timeout 45 "$receipt/host/ctrs" daemon
```

From another terminal in this directory, after the daemon reports ready:

```sh
curl --max-time 20 --unix-socket .work/tmp/engine.sock -sS -i -X POST http://localhost/ctrs/wake
wc -c .work/tmp/data/vm-console.log
cat .work/tmp/data/vm-console.log
curl --max-time 5 --unix-socket .work/tmp/engine.sock -sS -i -X POST http://localhost/ctrs/shutdown
```

In the repeated candidate run, both curl commands exited 0, the wake response was HTTP 500, the shutdown response was HTTP 204, and the daemon exited 0. curl was not invoked with `--fail`.

For the Linux control, use independent guest, home, data, state and socket paths:

```sh
receipt="$HOME/backups/openorange/asterinas/ctrs-vz-20261128"
mkdir -p .work/tmp/linux/home .work/tmp/linux/data/vm .work/tmp/linux/state
cp -c "$receipt/data-template.img" .work/tmp/linux/data/vm/data.img
env HOME="$PWD/.work/tmp/linux/home" CTRS_GUEST_DIR="$receipt/control" CTRS_DATA_DIR="$PWD/.work/tmp/linux/data" CTRS_STATE_DIR="$PWD/.work/tmp/linux/state" CTRS_SOCKET=.work/tmp/linux.sock CTRS_CPUS=1 CTRS_MEMORY_MIB=1024 timeout 45 "$receipt/host/ctrs" daemon
```

After the daemon reports ready, use another terminal in this directory:

```sh
curl --max-time 20 --unix-socket .work/tmp/linux.sock -sS -i -X POST http://localhost/ctrs/wake
cat .work/tmp/linux/data/vm-console.log
curl --max-time 5 --unix-socket .work/tmp/linux.sock -sS -i -X POST http://localhost/ctrs/shutdown
```

Its wake response was HTTP 500 `failed to fill whole buffer`, and its shutdown response was HTTP 204. The bounded daemon exited 0.

## Repeat the platform diagnostics

Build the layout, legacy clone and entry artifacts in the pinned ARM64 dev image.

```sh
mkdir -p .work/tmp/platform
docker run --rm --network none -v "$PWD:/probe:ro" -v "$PWD/.work/tmp/platform:/out" -w /probe asterinas/dev:0.19.0-20261012 sh ./build-platform.sh /out
```

For each VZ launch, use a fresh data clone and separate home, state, and socket as above. Use the retained Linux Image with `layout/initramfs.cpio` or `clone/initramfs.cpio`. For each bare entry test, use that test's Image and the original diagnostic archive. The bare images have no vsock path. The host reports their poweroff as HTTP 500 `guest stopped before connecting: None`.

| Artifact | SHA-256 | Observed result |
| --- | --- | --- |
| Layout initramfs | `e0e25e1ffb851d22d929e7930172bdc0eda365b61577f444fc5bee142df22d53` | Linux reported the layout, timer progress, and getrandom. |
| Legacy clone initramfs | `6448566cba2211f5e7f92e361d688dcfde3e1e4d0e771277a33c1085f718a3bf` | Linux TLS/set/clear/wake were `1/1/1/1`. Asterinas reported `0/0/0/0`. Both reported the child ran and exited. |
| Entry, unconditional | `a9c0e20871e53a0d2e61013d120b089e0dcd2e6651671847a3911c5d9092ffe7` | Guest stopped before connecting. |
| Entry, address plus EL1 and FDT checks | `03212c02fee0be3c3856f959520f4c5182ce2a7f2e377b2019277dee2be7624a` | Guest stopped before connecting. |
| Entry, QEMU address | `e026614100fbb6e808ef7e1ab0d08396fc35129e3971326ad6e11972a298a4bb` | Guest connection timed out. |
| Entry, RAM base without the text offset | `da8e68c14e0b71b9cc770307be4c187b6060f96e057fed6a423f1ed36558a89f` | Guest connection timed out. |

The original Asterinas ARM64 Image panicked in QEMU with `NotIncludeAllComponent("/proc/self/cwd")`. The component registry matches source paths and kache's default path normalization changes those paths. Rebuilding with `KACHE_RUSTC_PATH_NORMALIZE=0` and a fresh Cargo target kept the generated lock and produced SHA-256 `7e97afaf9b43cd8be276da3e7fdf0ba7e130b8ce4c71fdc0d3d03fb13b151456`. The rebuilt Image is retained under `candidate-no-remap`. It also timed out on VZ with an empty console.

Run the legacy clone archive on the rebuilt Asterinas Image with QEMU 11.1.2. The Linux legacy clone reference ran on VZ. The results establish the observed native ARM64 syscall effects under those configurations.

```sh
receipt="$HOME/backups/openorange/asterinas/ctrs-vz-20261128"
timeout 45 qemu-system-aarch64 -accel tcg -cpu cortex-a72 -machine virt,gic-version=3 -m 1024 -smp 1 -no-reboot -display none -monitor none -serial stdio -nodefaults -nic none -kernel "$receipt/candidate-no-remap/Image" -initrd .work/tmp/platform/clone/initramfs.cpio -append 'console=ttyS0 earlycon rdinit=/init loglevel=warn'
```

## Reconstruct the initramfs

The pinned container can rebuild the exact `/init`. [make-initramfs.py](make-initramfs.py) restores the recorded newc metadata and rejects a different executable or output hash:

```sh
mkdir -p .work/tmp
docker run --rm --network none -v "$PWD:/probe" -w /probe asterinas/dev:0.19.0-20261012 gcc -static -pthread -O2 -o .work/tmp/init-rebuilt probe.c
python3 make-initramfs.py .work/tmp/init-rebuilt .work/tmp/reconstructed.cpio
```

The reconstructed archive compared byte for byte equal to the tested archive with `cmp`, exit 0. The script deliberately preserves the recorded archive's metadata and is specific to this diagnostic.

## Rebuild the kernel

The kernel build used a `git archive` of the Asterinas pin in an isolated source tree, the cached OSDK and local kache binaries above, a private Cargo home, and the pinned dev image. Copy the source tree's `.cargo/config.toml` into the private Cargo home because OSDK creates a generated workspace outside the source tree. From the repository root, prepare those inputs with:

```sh
CTRS_VZ_DIR="$PWD/test/qualification/ctrs-vz"
mkdir -p "$CTRS_VZ_DIR/.work/tmp/rebuild/source" "$CTRS_VZ_DIR/.work/tmp/rebuild/bin" "$CTRS_VZ_DIR/.work/tmp/rebuild/cargo" "$CTRS_VZ_DIR/.work/tmp/rebuild/tmp" "$CTRS_VZ_DIR/.work/tmp/rebuild/guest"
git archive 167c0538c1af1d7073cf958a0a3ec761d98dac18 | tar -x -C "$CTRS_VZ_DIR/.work/tmp/rebuild/source"
cp /Users/josh/repos/laputa-systems/asterinas/target/qualification/inputs/cache/cargo-osdk "$CTRS_VZ_DIR/.work/tmp/rebuild/bin/cargo-osdk"
cp "$CTRS_VZ_DIR/.work/tmp/rebuild/source/.cargo/config.toml" "$CTRS_VZ_DIR/.work/tmp/rebuild/cargo/config.toml"
cp "$CTRS_VZ_DIR/.work/tmp/reconstructed.cpio" "$CTRS_VZ_DIR/.work/tmp/rebuild/guest/initramfs.cpio"
docker run --rm --network none -v "$CTRS_VZ_DIR/.work/tmp/rebuild/bin:/out" --entrypoint /bin/sh tinyland-tests:local -c 'cp /usr/local/bin/kache /usr/local/bin/kache-engine /out/'
```

Check the OSDK binary and kache image hashes above. Run the first build with:

```sh
docker run --rm -v "$PWD/test/qualification/ctrs-vz/.work/tmp/rebuild:/work" -v "$PWD/test/qualification/ctrs-vz/.work/tmp/rebuild/source:/root/asterinas" -w /root/asterinas/kernel -e PATH=/work/bin:/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin -e CARGO_HOME=/work/cargo -e CARGO_TARGET_DIR=/work/target -e TMPDIR=/work/tmp -e RUSTUP_TOOLCHAIN=nightly-2026-07-21-aarch64-unknown-linux-gnu -e RUSTC_WRAPPER=/work/bin/kache asterinas/dev:0.19.0-20261012 cargo osdk build --target-arch aarch64 --scheme aarch64 --initramfs /work/guest/initramfs.cpio --output /work/output
```

The first build creates the OSDK generated workspace. To test the retained lock, run this command from the repository root:

```sh
cp test/qualification/ctrs-vz/kernel-build.Cargo.lock test/qualification/ctrs-vz/.work/tmp/rebuild/output/asterinas-run-base/Cargo.lock
```

Run the build command again with `--hostname d6aa2bb52051` added to `docker run`. Check that the resulting lock hash remains the value above. Both rebuilds exited 0, but the resulting kernel did not match the tested binary hash. Rebuilding must not be described as exact until that difference is explained.
