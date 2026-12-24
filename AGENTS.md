# Agents Guidelines for Asterinas

Asterinas is a Linux-compatible, general-purpose OS kernel
written in Rust using the framekernel architecture.
`unsafe` Rust is confined to OSTD (`ostd/`);
the kernel (`kernel/`) is entirely safe Rust.

Read the [Asterinas Fork Charter](docs/charter.md) before design or priority decisions.

## Roadmap

All current and planned work, including the Linux compatibility and reliability campaign,
is in [the roadmap](docs/roadmap.md).
Read its Status section first; "resume the roadmap" means continue from there.

## Repository Layout

| Directory    | Purpose                                                  |
|--------------|----------------------------------------------------------|
| `kernel/`    | Safe-Rust OS kernel (syscalls, VFS, networking, etc.)    |
| `ostd/`      | OS framework — the only crate permitted to use `unsafe`  |
| `osdk/`      | `cargo-osdk` CLI tool for building/running/testing       |
| `test/`      | Regression and syscall tests (C user-space programs)     |
| `distro/`    | Asterinas NixOS distribution configuration               |
| `tools/`     | Utility scripts (formatting, Docker, benchmarking, etc.) |
| `book/`      | The Asterinas Book (mdBook documentation)                |

## Building and Running

All development is done inside the project Docker container:

```bash
docker run -it --privileged --network=host -v /dev:/dev \
  -v $(pwd)/asterinas:/root/asterinas \
  "asterinas/dev:$(cat asterinas/DOCKER_IMAGE_VERSION)"
```

`make clean` removes checkout-local Rust, book, and initramfs build outputs.
It preserves the installed `cargo-osdk` executable and external build directories.

Key Makefile targets:

| Command              | What it does                                         |
|----------------------|------------------------------------------------------|
| `make kernel`        | Build initramfs and the kernel                       |
| `make run_kernel`    | Build and run in QEMU                                |
| `make test`          | Unit tests for non-OSDK crates (`cargo test`)        |
| `make ktest`         | Kernel-mode unit tests via `cargo osdk test` in QEMU |
| `make lint`          | Clippy over the workspace (the CI lint job)          |
| `make check`         | Whitespace, format, clippy, and typo checks          |
| `make format`        | Auto-format Rust, Nix, and C code                    |
| `make docs`          | Build rustdocs for all crates                        |

Set `TARGET_ARCH` to `x86_64` (default), `riscv64`, or `loongarch64`.

## Toolchain

- **Rust nightly** pinned in `rust-toolchain.toml`.
- **Edition:** 2024.
- `rustfmt.toml`: imports grouped as Std / External / Crate
  (`imports_granularity = "Crate"`, `group_imports = "StdExternalCrate"`).
- Clippy lints are configured in the workspace `Cargo.toml`
  under `[workspace.lints.clippy]`.
  Every member crate must have `[lints] workspace = true`.

## Coding Guidelines

The coding guidelines are the authoritative standard
for both **writing** and **reviewing** code.
The guidelines are organized by **persona**:
five durable engineering roles,
each a page whose Index doubles as that persona's review checklist.
Consult the persona whose concern matches your change.
Each Index lists every guideline as a stable `short-name` paired with a one-line gist,
so you can grasp a rule from the table and open its full text only when needed.

| Persona | Focus | Index |
|---|---|---|
| Project maintainer | Is the code well-shaped and understandable? | [For Maintainability](book/src/to-contribute/coding-guidelines/for-maintainability/README.md) |
| Kernel developer | Is it correct and efficient? | [For Development](book/src/to-contribute/coding-guidelines/for-development/README.md) |
| Security expert | Is it safe and secure? | [For Security](book/src/to-contribute/coding-guidelines/for-security/README.md) |
| Hardware expert | Is it correct against the hardware contract? | [For Hardware](book/src/to-contribute/coding-guidelines/for-hardware/README.md) |
| Documentation writer | Are the user-facing docs well-written? | [For Documentation](book/src/to-contribute/coding-guidelines/for-documentation/README.md) |

## Architecture Notes

Asterinas is a framekernel
comprising a safe upper half (`kernel/`)
and an unsafe lower half (`ostd/`).

The `ostd` crate is a minimal Rust OS development framework
that encapsulates `unsafe` Rust code within safe APIs.
`unsafe` Rust code is confined to OSTD (`ostd/`);
kernel code under `kernel/` must remain safe Rust.

The kernel code under `kernel/` is written using `ostd` APIs
and is organized as an acyclic graph of kernel crates
arranged in layers, from highest to lowest:

1. The assembler crate (`kernel/src/`).
2. High-level component crates (`kernel/comps/`).
3. The `aster-core` crate (`kernel/core/`).
4. Low-level component crates (`kernel/core/comps/`).
5. Kernel libraries (`kernel/libs/`).

A kernel crate may depend on crates in the same layer
or any lower layer.

## CI

The active workflows are [ci.yml](.github/workflows/ci.yml),
[ktest.yml](.github/workflows/ktest.yml),
[regression.yml](.github/workflows/regression.yml)
and [lint.yml](.github/workflows/lint.yml), using pinned development containers.
The current CI job runs host unit tests, builds the x86-64 PVH kernel,
and checks a userspace boot marker under Firecracker.
The ktest job runs `make ktest` under KVM, except for docs-only changes,
and fails if no test ran.
The regression job runs the guest regression programs
that the `run_test.sh` scripts list, under KVM, except for docs-only changes.
It fails when a test function fails or ends early,
when the kernel panics, or when the job times out.
The lint job runs `make lint`.

These jobs do not run the full conformance and architecture matrices.
Expanding CI to runtime qualification is a Later entry in [the roadmap](docs/roadmap.md).
