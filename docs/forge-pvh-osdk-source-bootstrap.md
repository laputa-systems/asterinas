# Source-only host OSDK and paired-init bootstrap

This qualification recreates the historical host OSDK executable from its
published source, verifies the actual OSDK-generated guest configuration
and rustc input vectors, and regenerates both historical TCG initramfs
files. It neither builds a complete guest nor boots anything.

## Inputs

* Asterinas `0fb0860c0af7433a74af51f55e46dd0c69907b49` (tree
  `790f2b1808d6ac8ae0535ff86cf3252ad40702dc`), extracted without any
  prebuilt files into the physical mount `/work/asterinas`. Read the
  helper scripts from this review checkout separately.
* Alpine 3.24.2 x86-64 minirootfs SHA-256
  `c5ca053cfe1d85c5b96dff8b9bc57045f7f184a30ffb6b65776409ca90388677`,
  its pinned musl host tools, and the seven [Rust component archive
  hashes](../test/qualification/forge-osdk-source/rust-components.sha256)
  for nightly-2026-11-09 at `/work/tc09`. The verifier checks installed
  cargo, rustc and the OSDK lock before starting.
* A source-only Cargo registry cache under `/work/cargo-home/registry`.
  Warm it using the pinned Asterinas repository Cargo configuration and
  lock checksums; do not seed Cargo target directories or put git
  credentials in the cache. OSDK's standalone lock and the root Asterinas
  lock are distinct. The pinned guest graph also needs
  `inherit-methods-macro` 0.1.0 from the configured alternate registry
  (crate SHA `16360ab39977d88b5e65b917ff206019f1b21067ac7c8d2fa45bd78b8aad17f5`).
  The reviewed replay used a read-only source cache and completely fresh
  target directories. A hosted cache may be populated independently;
  the actual resolver outputs must still match the pins below.
* Published `asterinas/linux_vdso` commit
  `8af571775a3d3a1df3e84fc9709b9d6b160c771a`, x86-64 vDSO at
  `/work/linux_vdso/vdso_x86_64.so`; its file hash is checked.
* A fresh writable host target at `/work/osdk-target`, and an independent
  writable guest-capture mount at `/mnt`. Start `/mnt` with only
  `.cargo/config.toml` copied unchanged from the pristine guest checkout.
  The layout is part of the evidence: `CARGO_TARGET_DIR=/mnt/cargo-target`,
  OSDK output `/mnt/osdk`, and compiler-archive vectors in `/mnt/captured`.

## Qualification

Set `VERIFY` to the absolute review checkout path of
`test/qualification/forge-osdk-source/verify.sh`. Use the review scripts on a
read-only mount for Alpine steps; they do not need to modify the guest source.
The small deterministic init fixture has no external dependencies beyond
GNU binutils and Python's standard-library newc/gzip encoder. Run it on the
outer Linux host if Alpine does not contain Python:

```sh
bash "$VERIFY" init /absolute/new-init-dir
```

Bind or copy the checked `init.cpio.gz` to `/work/init.cpio.gz` in Alpine.
Retain `no-init.cpio.gz` as a distinct later boot control.

```sh
# In pinned Alpine, offline:
bash "$VERIFY" host
bash "$VERIFY" capture
```

The critical host settings are `OSDK_LOCAL_DEV=1` and
`CARGO_PROFILE_DEV_DEBUG=0`, with no ambient RUSTFLAGS, followed by
`cargo build --locked --offline --target-dir /work/osdk-target` from
`/work/asterinas/osdk`. Without local-dev, the generated manifest selects
published allocator dependencies and no longer matches the witness.
Then run the real `cargo-osdk osdk build` under the checked-in rustc wrapper.
The wrapper passes through core and compiler_builtins LLVM-control
compilation to obtain metadata and deliberately stops alloc at exit 99.
That is the expected result, not a completed kernel build.

Verified exact same host executable SHA-256, not only version:
`34ccab2ab284bd550c484c3499a32f1745bf62dae830c2e25e5f2c5d34755b8e`.
Both paired initramfs hashes, all three generated Cargo.lock/Cargo.toml/linker
script pins, and all three original core/compiler_builtins/alloc argv pins
are checked by the helper. These hashes are the existing witness pins,
not a replacement evidence set.

This does not reproduce the separately pinned historical mixed-guest
kernel ELF, qualify an alternate QEMU environment, or execute a hosted
workflow. Keep those gates and the strict native-pair linker audit independent.
