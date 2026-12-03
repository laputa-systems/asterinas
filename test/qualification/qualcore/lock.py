import json
import os
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .errors import ManifestError
from .initramfs import write_selfcheck_initramfs
from .manifest import Selection, load_case_index, load_profile
from .qemu import BASE_CMDLINE, qemu_version, resolve_qemu_path
from .util import atomic_write_bytes, parse_json, read_json_file, sha256_bytes, sha256_canonical


LOCK_PATH = Path("test/qualification/inputs.lock.json")
CACHE_DIR = Path("target/qualification/inputs/cache")
DEV_IMAGE = "asterinas/dev:" + (Path(__file__).resolve().parents[3] / "DOCKER_IMAGE_VERSION").read_text().strip()


class LockError(Exception):
    pass


@dataclass(frozen=True)
class LockVerification:
    lock_hash: str
    checked: tuple[str, ...]
    repository: dict[str, Any]
    document: dict[str, Any]


def _sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def _run(command: list[str], description: str) -> subprocess.CompletedProcess[str]:
    try:
        completed = subprocess.run(command, capture_output=True, text=True, check=False)
    except OSError as error:
        raise LockError(f"{description} failed to start: {error}") from error
    if completed.returncode != 0:
        detail = (completed.stderr or completed.stdout).strip()
        raise LockError(f"{description} exited {completed.returncode}: {detail}")
    return completed


def _docker_build(repo: Path, script: str, description: str) -> None:
    command = [
        "docker",
        "run",
        "--rm",
        "--privileged",
        "-v",
        f"{repo}:/root/asterinas",
        "-v",
        "asterinas-qualification-nix:/nix",
        "-w",
        "/root/asterinas",
        DEV_IMAGE,
        "sh",
        "-lc",
        script,
    ]
    _run(command, description)


def build_linux(repo: Path, clean: bool = False) -> None:
    script = "make -C test/qualification/linux"
    if clean:
        script = "make -C test/qualification/linux clean && " + script
    _docker_build(repo, script, "reference Linux build")


def build_probe(repo: Path) -> None:
    script = (
        "set -eu; "
        "mkdir -p target/qualification/inputs/cache; "
        "result=$(nix-build --no-out-link test/qualification/probe/default.nix); "
        "cp -L \"$result/init\" target/qualification/inputs/cache/probe.tmp; "
        "mv target/qualification/inputs/cache/probe.tmp target/qualification/inputs/cache/probe"
    )
    _docker_build(repo, script, "qualification probe build")


def build_asterinas(repo: Path) -> None:
    script = (
        "set -eu; "
        "mkdir -p target/qualification/inputs/cache; "
        "osdk_root=target/qualification/inputs/cache/osdk-root; "
        "osdk=$osdk_root/bin/cargo-osdk; "
        "OSDK_LOCAL_DEV=1 cargo install cargo-osdk --path osdk --root \"$osdk_root\" --force >/dev/null; "
        "for suffix in '' '-rw'; do "
        "features=pvh_boot; "
        "if [ -n \"$suffix\" ]; then features=$features,ext4_rw_experimental; fi; "
        "cd kernel; "
        "CARGO_INCREMENTAL=0 OSDK_TARGET_ARCH=x86_64 /root/asterinas/$osdk osdk build --boot-method=vmm-direct --strip-elf --features=\"$features\" "
        "--kcmd-args=loglevel=error --kcmd-args=earlycon --kcmd-args=console=ttyS0 >/dev/null; "
        "cd ..; "
        "output=target/qualification/inputs/cache/asterinas-kernel$suffix; "
        "cp target/osdk/asterinas/asterinas-osdk-bin.elf \"$output.tmp\"; "
        "mv \"$output.tmp\" \"$output\"; "
        "done"
    )
    _docker_build(repo, script, "Asterinas qualification kernel build")


def build_initramfs(repo: Path) -> None:
    write_selfcheck_initramfs(
        repo / CACHE_DIR / "probe",
        repo / "test/qualification/probe/input.txt",
        repo / CACHE_DIR / "initramfs.cpio",
    )


def build_adapter_fixtures(repo: Path) -> None:
    script = (
        "set -eu; "
        "result=$(nix-build --no-out-link test/qualification/adapter/e2fsprogs.nix); "
        "export SOURCE_DATE_EPOCH=0 E2FSPROGS_FAKE_TIME=0; "
        "staging=/tmp/qual-adapter-mkfs; "
        "rm -rf \"$staging\"; "
        "mkdir -p \"$staging/good\" \"$staging/wrong\" \"$staging/ext4\" \"$staging/multigroup\" \"$staging/sparse\"; "
        "printf 'lc06-adapter\\n' > \"$staging/good/marker.txt\"; "
        "printf 'lc06-adapter\\n' > \"$staging/wrong/marker.txt\"; "
        "printf 'lc14-basic\\n' > \"$staging/ext4/marker.txt\"; "
        "for i in $(seq 1 64); do printf 'group-%03d\\n' \"$i\" > \"$staging/multigroup/f$i.txt\"; done; "
        "printf 'lc14-sparse\\n' > \"$staging/sparse/marker.txt\"; "
        "truncate -s 12M \"$staging/sparse/sparse.bin\"; printf 'tail\\n' >> \"$staging/sparse/sparse.bin\"; "
        "rm -f target/qualification/inputs/cache/adapter-disk.ext2.tmp; truncate -s 16M target/qualification/inputs/cache/adapter-disk.ext2.tmp; "
        "\"$result/bin/mkfs.ext2\" -q -F -b 4096 -I 128 -d \"$staging/good\" -U 6c636f36-6164-4070-7465-723031323334 -E hash_seed=11111111-2222-3333-4444-555555555555 target/qualification/inputs/cache/adapter-disk.ext2.tmp; "
        "mv target/qualification/inputs/cache/adapter-disk.ext2.tmp target/qualification/inputs/cache/adapter-disk.ext2; "
        "truncate -s 16M \"$staging/adapter-disk.ext4\"; "
        "\"$result/bin/mkfs.ext4\" -q -F -b 4096 -I 128 -O ^64bit,^metadata_csum,^metadata_csum_seed -d \"$staging/ext4\" -U 6c636f36-6164-4070-7465-723031323334 -E hash_seed=11111111-2222-3333-4444-555555555555 \"$staging/adapter-disk.ext4\" >/dev/null 2>&1; "
        "\"$result/bin/e2fsck\" -fn \"$staging/adapter-disk.ext4\"; "
        "cp \"$staging/adapter-disk.ext4\" target/qualification/inputs/cache/adapter-disk.ext4.tmp; "
        "mv target/qualification/inputs/cache/adapter-disk.ext4.tmp target/qualification/inputs/cache/adapter-disk.ext4; "
        "sh test/qualification/fixtures/ext4/make-recovery-adapter.sh \"$result/bin/debugfs\" \"$staging/adapter-disk.ext4\" target/qualification/inputs/cache/adapter-recovery.ext4 \"$staging\"; "
        "cp \"$staging/adapter-disk.ext4\" target/qualification/inputs/cache/adapter-bad-root.ext4.tmp; "
        "\"$result/bin/debugfs\" -w -R 'set_inode_field <2> mode 0100755' target/qualification/inputs/cache/adapter-bad-root.ext4.tmp; "
        "mv target/qualification/inputs/cache/adapter-bad-root.ext4.tmp target/qualification/inputs/cache/adapter-bad-root.ext4; "
        "truncate -s 16M \"$staging/adapter-checksummed.ext4\"; "
        "\"$result/bin/mkfs.ext4\" -q -F -b 4096 -I 256 -O metadata_csum,^metadata_csum_seed -d \"$staging/ext4\" -U 6c636f36-6164-4070-7465-723031323334 -E hash_seed=11111111-2222-3333-4444-555555555555 \"$staging/adapter-checksummed.ext4\"; "
        "\"$result/bin/e2fsck\" -fn \"$staging/adapter-checksummed.ext4\"; "
        "cp \"$staging/adapter-checksummed.ext4\" target/qualification/inputs/cache/adapter-bad-root-checksum.ext4.tmp; "
        "root_location=$(\"$result/bin/debugfs\" -R 'imap <2>' target/qualification/inputs/cache/adapter-bad-root-checksum.ext4.tmp); "
        "case \"$root_location\" in *'located at block 35, offset 0x0100'*) ;; *) exit 1 ;; esac; "
        "\"$result/bin/debugfs\" -w -R 'zap_block -b 3040 35' target/qualification/inputs/cache/adapter-bad-root-checksum.ext4.tmp; "
        "root_status=$(\"$result/bin/debugfs\" -R 'stat <2>' target/qualification/inputs/cache/adapter-bad-root-checksum.ext4.tmp 2>&1); "
        "case \"$root_status\" in *'Inode checksum does not match inode'*) ;; *) exit 1 ;; esac; "
        "cp \"$staging/adapter-checksummed.ext4\" target/qualification/inputs/cache/adapter-checksummed.ext4.tmp; "
        "mv target/qualification/inputs/cache/adapter-checksummed.ext4.tmp target/qualification/inputs/cache/adapter-checksummed.ext4; "
        "mv target/qualification/inputs/cache/adapter-bad-root-checksum.ext4.tmp target/qualification/inputs/cache/adapter-bad-root-checksum.ext4; "
        "rm -f target/qualification/inputs/cache/adapter-multigroup.ext4.tmp; truncate -s 128M target/qualification/inputs/cache/adapter-multigroup.ext4.tmp; "
        "\"$result/bin/mkfs.ext4\" -q -F -b 1024 -I 128 -O ^64bit,^metadata_csum,^metadata_csum_seed -d \"$staging/multigroup\" -U 6c636f36-6164-4070-7465-723031323335 -E hash_seed=11111111-2222-3333-4444-555555555555 target/qualification/inputs/cache/adapter-multigroup.ext4.tmp >/dev/null 2>&1; "
        "\"$result/bin/e2fsck\" -fn target/qualification/inputs/cache/adapter-multigroup.ext4.tmp; "
        "mv target/qualification/inputs/cache/adapter-multigroup.ext4.tmp target/qualification/inputs/cache/adapter-multigroup.ext4; "
        "rm -f target/qualification/inputs/cache/adapter-sparse.ext4.tmp; truncate -s 16M target/qualification/inputs/cache/adapter-sparse.ext4.tmp; "
        "\"$result/bin/mkfs.ext4\" -q -F -b 4096 -I 128 -O ^64bit,^metadata_csum,^metadata_csum_seed -d \"$staging/sparse\" -U 6c636f36-6164-4070-7465-723031323336 -E hash_seed=11111111-2222-3333-4444-555555555555 target/qualification/inputs/cache/adapter-sparse.ext4.tmp >/dev/null 2>&1; "
        "\"$result/bin/e2fsck\" -fn target/qualification/inputs/cache/adapter-sparse.ext4.tmp; "
        "mv target/qualification/inputs/cache/adapter-sparse.ext4.tmp target/qualification/inputs/cache/adapter-sparse.ext4; "
        "rm -f target/qualification/inputs/cache/adapter-wrong-disk.ext2.tmp; truncate -s 16M target/qualification/inputs/cache/adapter-wrong-disk.ext2.tmp; "
        "\"$result/bin/mkfs.ext2\" -q -F -b 4096 -I 128 -d \"$staging/wrong\" -U 77726f6e-6764-4973-6b31-323334353637 -E hash_seed=11111111-2222-3333-4444-555555555555 target/qualification/inputs/cache/adapter-wrong-disk.ext2.tmp; "
        "mv target/qualification/inputs/cache/adapter-wrong-disk.ext2.tmp target/qualification/inputs/cache/adapter-wrong-disk.ext2; "
        "rm -f target/qualification/inputs/cache/adapter-wrong-filesystem.img; truncate -s 16M target/qualification/inputs/cache/adapter-wrong-filesystem.img"
    )
    _docker_build(repo, script, "adapter disk fixture build")


def _docker_image_digest() -> str:
    completed = _run(
        ["docker", "image", "inspect", DEV_IMAGE, "--format", "{{json .RepoDigests}}"],
        "dev container image inspection",
    )
    digests = json.loads(completed.stdout)
    expected_prefix = DEV_IMAGE.split(":", 1)[0] + "@sha256:"
    matches = sorted(item for item in digests if isinstance(item, str) and item.startswith(expected_prefix))
    if len(matches) != 1:
        raise LockError(f"dev container image has no unique repo digest: {digests!r}")
    return matches[0].split("@", 1)[1]


def _git_output(repo: Path, arguments: list[str], description: str) -> str:
    return _run(["git", "-C", str(repo), *arguments], description).stdout


def _delta_entries(repo: Path, base_commit: str) -> list[dict[str, Any]]:
    diff_output = _git_output(
        repo,
        ["diff", "--name-only", "-z", base_commit, "--", ".", f":(exclude){LOCK_PATH}"],
        "repository delta enumeration",
    )
    untracked_output = _git_output(repo, ["ls-files", "--others", "--exclude-standard", "-z"], "untracked file enumeration")
    names = {item for item in diff_output.split("\0") if item}
    names.update(item for item in untracked_output.split("\0") if item)
    entries: list[dict[str, Any]] = []
    for name in sorted(names):
        if name == str(LOCK_PATH) or name.startswith("target/"):
            continue
        path = repo / name
        entry: dict[str, Any] = {"path": name}
        if path.is_symlink():
            entry.update({"kind": "symlink", "target": str(path.readlink())})
        elif path.is_file():
            entry.update({"kind": "file", "sha256": _sha256_file(path), "mode": path.stat().st_mode & 0o777})
        else:
            entry["kind"] = "deleted"
        entries.append(entry)
    return entries


def repository_provenance(repo: Path) -> dict[str, Any]:
    commit = _git_output(repo, ["rev-parse", "HEAD"], "repository commit resolution").strip()
    fingerprint = sha256_canonical(_delta_entries(repo, commit))
    return {
        "asterinas_commit": commit,
        "dirty_diff_sha256": fingerprint,
    }


SOURCE_TREE_EXCLUDED_DIRS = frozenset({".git", "target", ".work", "__pycache__"})
INITRAMFS_BUILD_DIR = Path("test/initramfs/build")
SOURCE_TREE_EXCLUDED_FILES = frozenset(
    {
        ".git",
        "kernel/libs/short-vis-path/tests/syntax-and-behavior/Cargo.lock",
        "qemu-serial.log",
        "qemu.log",
        "test/qualification/inputs.lock.json",
        "test/qualification/linux/bzImage",
    }
)
CORPUS_CONTROL_PATHS = (
    "test/qualification/qualcore/corpus.py",
    "test/qualification/qualcore/gtest.py",
    "test/qualification/qualcore/kirk.py",
    "test/qualification/qualcore/tap.py",
    "test/qualification/qualcore/xfstests.py",
    "test/qualification/registry/registry.py",
    "test/qualification/registry/test_registry.py",
    "test/qualification/tests/test_conformance_reports.py",
    "test/qualification/tests/test_corpus.py",
    "test/qualification/tests/test_corpus_binding.py",
    "test/qualification/tests/test_kirk.py",
    "test/qualification/tests/test_xfstests.py",
    "test/qualification/test_tap.py",
    "test/initramfs/src/conformance/gvisor/run_gvisor_test.sh",
    "test/initramfs/src/conformance/kselftest/run_kselftest.sh",
    "test/initramfs/src/conformance/ltp/run_ltp_test.sh",
    "test/initramfs/src/conformance/pjdfstest/capture-tap.sh",
    "test/initramfs/src/conformance/pjdfstest/run_pjdfstest_test.sh",
    "test/initramfs/src/conformance/xfstests/run_xfstests.sh",
)


def repository_policy() -> dict[str, str]:
    return {
        "binding": "run-effective-lock",
        "delta_semantics": "content digest of the working-tree delta against HEAD, excluding inputs.lock.json and target outputs",
        "source_tree_semantics": (
            "content digest over every repository file except generated output directories "
            f"{sorted(SOURCE_TREE_EXCLUDED_DIRS)}, {INITRAMFS_BUILD_DIR}, and checkout-local or separately bound files "
            f"{sorted(SOURCE_TREE_EXCLUDED_FILES)}; includes vendored dependencies and nested Cargo configuration"
        ),
    }


def harness_file_paths(repo: Path) -> list[str]:
    paths = [repo / "test/qualification/run.py", repo / "test/qualification/replay-xfs-unlinked-refusal.py",
             repo / "test/qualification/check-xfs-read-write-refusal.py"]
    paths.extend(sorted((repo / "test/qualification/qualcore").glob("*.py")))
    paths.extend(repo / relative for relative in CORPUS_CONTROL_PATHS)
    return sorted({str(path.relative_to(repo)) for path in paths})


def harness_lock(repo: Path) -> dict[str, Any]:
    files: dict[str, str] = {}
    for relative in harness_file_paths(repo):
        path = repo / relative
        if not path.is_file():
            raise LockError(f"harness input is missing: {relative}")
        files[relative] = _sha256_file(path)
    return {"files": files}


def verify_harness_files(repo: Path, paths: list[str], expected_files: dict[str, Any]) -> dict[str, str]:
    if not all(isinstance(relative, str) for relative in expected_files):
        raise LockError("invalid harness input path in policy")
    if sorted(expected_files) != sorted(paths):
        raise LockError("harness input set drift")
    actual_hashes: dict[str, str] = {}
    failures: list[str] = []
    for relative in paths:
        path = repo / relative
        if not path.is_file():
            failures.append(f"harness input is missing: {relative}")
            continue
        try:
            actual_hash = _sha256_file(path)
        except OSError as error:
            failures.append(f"harness input cannot be read: {relative}: {error}")
            continue
        actual_hashes[relative] = actual_hash
        expected_hash = expected_files[relative]
        if not isinstance(expected_hash, str) or actual_hash != expected_hash:
            failures.append(f"harness input {relative} hash drift: got {actual_hash} expected {expected_hash}")
    if failures:
        raise LockError("; ".join(failures))
    return actual_hashes


def verify_corpus_lock(repo: Path) -> tuple[LockVerification, Selection, dict[str, str]]:
    document, policy_hash = _load_lock(repo)
    _require_lock_shape(document)
    if document["repository"].get("binding") != "run-effective-lock":
        raise LockError(f"repository binding drift: {document['repository'].get('binding')!r}")
    if not _verify_version(sys.version.split()[0]):
        raise LockError(f"Python is below the locked minimum: {sys.version.split()[0]}")
    try:
        selection = _load_selection(repo, "corpus-smoke")
    except (ManifestError, OSError, ValueError) as error:
        raise LockError(f"corpus-smoke selection resolution failed: {error}") from error
    failures: list[str] = []
    checked: list[str] = []
    _verify_selection(repo, document, "corpus-smoke", failures, checked)

    expected_files = document["harness"].get("files")
    actual_paths = harness_file_paths(repo)
    actual_hashes: dict[str, str] = {}
    try:
        if not isinstance(expected_files, dict):
            raise LockError("harness file hashes are missing")
        actual_hashes = verify_harness_files(repo, actual_paths, expected_files)
    except LockError as error:
        failures.append(str(error))
    else:
        checked.append("corpus control and registry sources")

    if failures:
        raise LockError("; ".join(failures))
    if _sha256_file(repo / LOCK_PATH) != policy_hash:
        raise LockError("input policy changed during verification")
    checked.append("input policy")
    verification = LockVerification(policy_hash, tuple(checked), repository_provenance(repo), document)
    return verification, selection, actual_hashes


def _load_selection(repo: Path, profile_name: str) -> Selection:
    contracts_dir = repo / "test/qualification/contracts"
    paths = sorted(contracts_dir.glob("*/*.json"))
    if not paths:
        raise LockError("no contract manifests found")
    case_index = load_case_index(paths)
    return load_profile(profile_name, repo / "test/qualification/profiles", case_index)


def _normalization_rules(selection: Selection) -> list[str]:
    rules: set[str] = set()
    for case in selection.cases:
        for subtest in case.expected_subtests:
            for assertion in subtest.assertions:
                rules.update(assertion.normalization)
    return sorted(rules)


def _selection_lock(selection: Selection) -> dict[str, Any]:
    return {
        "manifest_hash": selection.manifest_hash,
        "payload_hash": selection.payload_hash,
        "case_ids": list(selection.case_ids),
        "cases": [
            {
                "id": case.case_id,
                "contract_revision": case.contract_revision,
                "deadline_seconds": case.deadline_seconds,
                "artifacts": list(case.artifacts),
                "validators": list(case.validators),
            }
            for case in selection.cases
        ],
        "excluded": [{"case": case, "reason": reason} for case, reason in selection.excluded],
        "normalization_rules": _normalization_rules(selection),
    }


def _qemu_lock() -> dict[str, str]:
    discovered = shutil.which("qemu-system-x86_64")
    if discovered is None:
        raise LockError("qemu-system-x86_64 is missing from PATH")
    qemu_path = Path(discovered)
    resolved = resolve_qemu_path(qemu_path)
    if not resolved.exists():
        raise LockError(f"qemu binary is missing: {qemu_path}")
    return {
        "path": str(qemu_path),
        "resolved_path": str(resolved),
        "version": qemu_version(qemu_path),
        "sha256": _sha256_file(resolved),
    }


def asterinas_source_tree_hash(repo: Path) -> str:
    entries: list[dict[str, Any]] = []
    for root, directories, files in os.walk(repo):
        root_path = Path(root)
        relative_root = root_path.relative_to(repo)
        directories[:] = sorted(
            name for name in directories
            if name not in SOURCE_TREE_EXCLUDED_DIRS and relative_root / name != INITRAMFS_BUILD_DIR
        )
        for name in sorted(files):
            path = root_path / name
            relative = path.relative_to(repo).as_posix()
            if relative in SOURCE_TREE_EXCLUDED_FILES:
                continue
            entry: dict[str, Any] = {"path": relative}
            if path.is_symlink():
                entry.update({"kind": "symlink", "target": os.readlink(path)})
            elif path.is_file():
                entry.update({"kind": "file", "sha256": _sha256_file(path), "mode": path.stat().st_mode & 0o777})
            else:
                entry["kind"] = "missing"
            entries.append(entry)
    return sha256_canonical(entries)


def _linux_rebuild_required(repo: Path, linux_path: Path, dev_digest: str) -> bool:
    if not linux_path.is_file():
        return True
    try:
        previous = read_json_file(repo / LOCK_PATH)
    except Exception:
        return True
    if not isinstance(previous, dict):
        return True
    linux = previous.get("linux")
    build = previous.get("asterinas_build")
    container = previous.get("dev_container")
    if not isinstance(linux, dict) or not isinstance(build, dict) or not isinstance(container, dict):
        return True
    current = {
        "makefile_sha256": _sha256_file(repo / "test/qualification/linux/Makefile"),
        "nix_sha256": _sha256_file(repo / "test/qualification/linux/default.nix"),
        "config_sha256": _sha256_file(repo / "test/qualification/linux/config"),
        "bzimage_sha256": _sha256_file(linux_path),
    }
    build_inputs_match = (
        build.get("flake_lock_sha256") == _sha256_file(repo / "flake.lock")
        and build.get("nixpkgs_sha256") == _sha256_file(repo / "distro/nixpkgs.nix")
        and container.get("digest") == dev_digest
    )
    linux_inputs_match = all(linux.get(key) == value for key, value in current.items())
    return not (build_inputs_match and linux_inputs_match)


def _probe_rebuild_required(repo: Path, probe_path: Path, dev_digest: str) -> bool:
    if not probe_path.is_file():
        return True
    try:
        previous = read_json_file(repo / LOCK_PATH)
    except Exception:
        return True
    if not isinstance(previous, dict):
        return True
    probe = previous.get("probe")
    build = previous.get("asterinas_build")
    container = previous.get("dev_container")
    if not isinstance(probe, dict) or not isinstance(build, dict) or not isinstance(container, dict):
        return True
    recorded: dict[str, Any] = dict(probe)
    recorded.update(build)
    recorded["dev_container_digest"] = container.get("digest")
    current = {
        "source_sha256": _sha256_file(repo / "test/qualification/probe/probe.c"),
        "nix_sha256": _sha256_file(repo / "test/qualification/probe/default.nix"),
        "binary_sha256": _sha256_file(probe_path),
        "flake_lock_sha256": _sha256_file(repo / "flake.lock"),
        "nixpkgs_sha256": _sha256_file(repo / "distro/nixpkgs.nix"),
        "rust_toolchain_sha256": _sha256_file(repo / "rust-toolchain.toml"),
        "dev_container_digest": dev_digest,
    }
    return any(recorded.get(key) != value for key, value in current.items())


def generate_lock(repo: Path) -> dict[str, Any]:
    from fixtures import xfs, xfs_dirty

    linux_path = repo / "test/qualification/linux/bzImage"
    dev_digest = _docker_image_digest()
    if _linux_rebuild_required(repo, linux_path, dev_digest):
        build_linux(repo, clean=True)
    probe_path = repo / CACHE_DIR / "probe"
    if _probe_rebuild_required(repo, probe_path, dev_digest):
        build_probe(repo)
    build_initramfs(repo)
    initramfs_path = repo / CACHE_DIR / "initramfs.cpio"
    build_adapter_fixtures(repo)
    generated_xfs = xfs.build(repo)
    expected_xfs = read_json_file(repo / xfs.MANIFEST_PATH)
    if generated_xfs != expected_xfs:
        raise LockError("XFS fixture manifest drift")
    dirty_xfs = repo / xfs.FIXTURE_DIR / "dirty-cut.xfs"
    xfs_dirty.ensure(repo / xfs.FIXTURE_DIR / "clean.xfs", dirty_xfs)
    xfs_dirty.ensure_unlinked(repo / xfs.FIXTURE_DIR / "clean.xfs", repo / xfs.FIXTURE_DIR / "unlinked.xfs")
    xfs_dirty.ensure_attr(repo / xfs.FIXTURE_DIR / "clean.xfs", repo / xfs.FIXTURE_DIR / "attr-cut.xfs")
    xfs_dirty.ensure_efi(repo / xfs.FIXTURE_DIR / "clean.xfs", repo / xfs.FIXTURE_DIR / "efi-cut.xfs")
    xfs_dirty.ensure_rui_home_cut(
        repo / xfs.FIXTURE_DIR / "efi-cut.xfs",
        repo / xfs.FIXTURE_DIR / "rui-home-cut.xfs",
    )
    build_asterinas(repo)
    adapter_disk = repo / CACHE_DIR / "adapter-disk.ext2"
    adapter_wrong_disk = repo / CACHE_DIR / "adapter-wrong-disk.ext2"
    adapter_wrong_filesystem = repo / CACHE_DIR / "adapter-wrong-filesystem.img"
    adapter_ext4_disk = repo / CACHE_DIR / "adapter-disk.ext4"
    adapter_multigroup_disk = repo / CACHE_DIR / "adapter-multigroup.ext4"
    adapter_sparse_disk = repo / CACHE_DIR / "adapter-sparse.ext4"
    selection = _load_selection(repo, "selfcheck")
    control_selection = _load_selection(repo, "lc02-selftest")
    corpus_selection = _load_selection(repo, "corpus-smoke")
    adapter_selection = _load_selection(repo, "adapter")
    pilot_selection = _load_selection(repo, "pilot-ext2")
    effects_selection = _load_selection(repo, "effects")
    fd_selection = _load_selection(repo, "pilot-fd")
    errors_selection = _load_selection(repo, "s0-errors")
    block_selection = _load_selection(repo, "s0-block")
    persistence_selection = _load_selection(repo, "s0-persistence")
    ext4_read_selection = _load_selection(repo, "ext4-read")
    ext4_policy_selection = _load_selection(repo, "ext4-policy")
    ext4_recovery_selection = _load_selection(repo, "ext4-recovery")
    ext4_extra_selection = _load_selection(repo, "ext4-read-extra")
    ext4_journal_selection = _load_selection(repo, "ext4-journal")
    ext4_alloc_selection = _load_selection(repo, "ext4-alloc")
    ext4_dir_selection = _load_selection(repo, "ext4-dir")
    ext4_ops_selection = _load_selection(repo, "ext4-ops")
    ext4_orphan_selection = _load_selection(repo, "ext4-orphan")
    ext4_xattr_selection = _load_selection(repo, "ext4-xattr")
    ext4_durability_selection = _load_selection(repo, "ext4-durability")
    ext4_errors_selection = _load_selection(repo, "ext4-errors")
    return {
        "schema": 1,
        "lock_revision": "lc07-r1",
        "repository": repository_policy(),
        "harness": harness_lock(repo),
        "dev_container": {
            "image": DEV_IMAGE,
            "digest": dev_digest,
        },
        "python": {
            "minimum_version": "3.11",
        },
        "qemu": _qemu_lock(),
        "linux": {
            "version": "6.18.65",
            "makefile_path": "test/qualification/linux/Makefile",
            "makefile_sha256": _sha256_file(repo / "test/qualification/linux/Makefile"),
            "nix_path": "test/qualification/linux/default.nix",
            "nix_sha256": _sha256_file(repo / "test/qualification/linux/default.nix"),
            "config_path": "test/qualification/linux/config",
            "config_sha256": _sha256_file(repo / "test/qualification/linux/config"),
            "cmdline": BASE_CMDLINE,
            "bzimage_path": "test/qualification/linux/bzImage",
            "bzimage_sha256": _sha256_file(linux_path),
        },
        "adapter": {
            "e2fsprogs_nix_path": "test/qualification/adapter/e2fsprogs.nix",
            "e2fsprogs_nix_sha256": _sha256_file(repo / "test/qualification/adapter/e2fsprogs.nix"),
            "xfsprogs_nix_path": "test/qualification/adapter/xfsprogs.nix",
            "xfsprogs_nix_sha256": _sha256_file(repo / "test/qualification/adapter/xfsprogs.nix"),
            "xfs_images": {
                f"xfs-{entry['name']}.xfs": {"path": str(xfs.FIXTURE_DIR / f"{entry['name']}.xfs"), "sha256": entry["sha256"]}
                for entry in generated_xfs["fixtures"] if entry["name"] in (*xfs.NAMES, *xfs.CORRUPTIONS)
            } | {
                "xfs-dirty-cut.xfs": {"path": str(xfs.FIXTURE_DIR / "dirty-cut.xfs"), "sha256": xfs_dirty.IMAGE_SHA256},
                "xfs-attr-cut.xfs": {"path": str(xfs.FIXTURE_DIR / "attr-cut.xfs"), "sha256": xfs_dirty.ATTR_IMAGE_SHA256},
                "xfs-efi-cut.xfs": {"path": str(xfs.FIXTURE_DIR / "efi-cut.xfs"), "sha256": xfs_dirty.EFI_IMAGE_SHA256},
                "xfs-rui-home-cut.xfs": {"path": str(xfs.FIXTURE_DIR / "rui-home-cut.xfs"), "sha256": xfs_dirty.RUI_HOME_CUT_IMAGE_SHA256},
                "xfs-unlinked.xfs": {"path": str(xfs.FIXTURE_DIR / "unlinked.xfs"), "sha256": xfs_dirty.UNLINKED_IMAGE_SHA256},
            },
            "disk_size_bytes": 16777216,
            "serial": "qual-lc06-adapter",
            "disk_path": str(CACHE_DIR / "adapter-disk.ext2"),
            "disk_sha256": _sha256_file(adapter_disk),
            "ext4_disk_path": str(CACHE_DIR / "adapter-disk.ext4"),
            "ext4_disk_sha256": _sha256_file(adapter_ext4_disk),
            "bad_root_disk_path": str(CACHE_DIR / "adapter-bad-root.ext4"),
            "bad_root_disk_sha256": _sha256_file(repo / CACHE_DIR / "adapter-bad-root.ext4"),
            "checksummed_disk_path": str(CACHE_DIR / "adapter-checksummed.ext4"),
            "checksummed_disk_sha256": _sha256_file(repo / CACHE_DIR / "adapter-checksummed.ext4"),
            "bad_root_checksum_disk_path": str(CACHE_DIR / "adapter-bad-root-checksum.ext4"),
            "bad_root_checksum_disk_sha256": _sha256_file(repo / CACHE_DIR / "adapter-bad-root-checksum.ext4"),
            "recovery_disk_path": str(CACHE_DIR / "adapter-recovery.ext4"),
            "recovery_disk_sha256": _sha256_file(repo / CACHE_DIR / "adapter-recovery.ext4"),
            "multigroup_disk_path": str(CACHE_DIR / "adapter-multigroup.ext4"),
            "multigroup_disk_sha256": _sha256_file(adapter_multigroup_disk),
            "sparse_disk_path": str(CACHE_DIR / "adapter-sparse.ext4"),
            "sparse_disk_sha256": _sha256_file(adapter_sparse_disk),
            "wrong_disk_path": str(CACHE_DIR / "adapter-wrong-disk.ext2"),
            "wrong_disk_sha256": _sha256_file(adapter_wrong_disk),
            "wrong_filesystem_path": str(CACHE_DIR / "adapter-wrong-filesystem.img"),
            "wrong_filesystem_sha256": _sha256_file(adapter_wrong_filesystem),
        },
        "probe": {
            "source_path": "test/qualification/probe/probe.c",
            "source_sha256": _sha256_file(repo / "test/qualification/probe/probe.c"),
            "nix_path": "test/qualification/probe/default.nix",
            "nix_sha256": _sha256_file(repo / "test/qualification/probe/default.nix"),
            "binary_path": str(CACHE_DIR / "probe"),
            "binary_sha256": _sha256_file(probe_path),
            "input_path": "test/qualification/probe/input.txt",
            "input_payload_sha256": _sha256_file(repo / "test/qualification/probe/input.txt"),
            "initramfs_path": str(CACHE_DIR / "initramfs.cpio"),
            "initramfs_sha256": _sha256_file(initramfs_path),
        },
        "asterinas_build": {
            "cargo_lock_path": "Cargo.lock",
            "cargo_lock_sha256": _sha256_file(repo / "Cargo.lock"),
            "rust_toolchain_path": "rust-toolchain.toml",
            "rust_toolchain_sha256": _sha256_file(repo / "rust-toolchain.toml"),
            "flake_lock_path": "flake.lock",
            "flake_lock_sha256": _sha256_file(repo / "flake.lock"),
            "nixpkgs_path": "distro/nixpkgs.nix",
            "nixpkgs_sha256": _sha256_file(repo / "distro/nixpkgs.nix"),
            "kernel_path": str(CACHE_DIR / "asterinas-kernel"),
            "kernel_sha256": _sha256_file(repo / CACHE_DIR / "asterinas-kernel"),
            "rw_kernel_path": str(CACHE_DIR / "asterinas-kernel-rw"),
            "rw_kernel_sha256": _sha256_file(repo / CACHE_DIR / "asterinas-kernel-rw"),
            "source_tree_sha256": asterinas_source_tree_hash(repo),
        },
        "selections": {
            "selfcheck": _selection_lock(selection),
            "lc02-selftest": _selection_lock(control_selection),
            "adapter": _selection_lock(adapter_selection),
            "pilot-ext2": _selection_lock(pilot_selection),
            "pilot-fd": _selection_lock(fd_selection),
            "effects": _selection_lock(effects_selection),
            "s0-errors": _selection_lock(errors_selection),
            "s0-block": _selection_lock(block_selection),
            "s0-persistence": _selection_lock(persistence_selection),
            "ext4-read": _selection_lock(ext4_read_selection),
            "ext4-policy": _selection_lock(ext4_policy_selection),
            "ext4-recovery": _selection_lock(ext4_recovery_selection),
            "ext4-read-extra": _selection_lock(ext4_extra_selection),
            "ext4-journal": _selection_lock(ext4_journal_selection),
            "ext4-alloc": _selection_lock(ext4_alloc_selection),
            "ext4-dir": _selection_lock(ext4_dir_selection),
            "ext4-ops": _selection_lock(ext4_ops_selection),
            "ext4-orphan": _selection_lock(ext4_orphan_selection),
            "ext4-xattr": _selection_lock(ext4_xattr_selection),
            "ext4-durability": _selection_lock(ext4_durability_selection),
            "ext4-errors": _selection_lock(ext4_errors_selection),
            "xfs-policy": _selection_lock(_load_selection(repo, "xfs-policy")),
            "xfs-read": _selection_lock(_load_selection(repo, "xfs-read")),
            "xfs-recovery": _selection_lock(_load_selection(repo, "xfs-recovery")),
            "xfs-recovery-refusal": _selection_lock(_load_selection(repo, "xfs-recovery-refusal")),
            "xfs-read-write-refusal": _selection_lock(_load_selection(repo, "xfs-read-write-refusal")),
            "corpus-smoke": _selection_lock(corpus_selection),
        },
    }


def write_lock(repo: Path) -> Path:
    document = generate_lock(repo)
    path = repo / LOCK_PATH
    atomic_write_bytes(path, (json.dumps(document, sort_keys=True, indent=2) + "\n").encode("utf-8"))
    return path


def _require(condition: bool, message: str, failures: list[str]) -> bool:
    if not condition:
        failures.append(message)
        return False
    return True


def _check_file_hash(repo: Path, relative: str, expected: str, label: str, failures: list[str], checked: list[str]) -> None:
    path = repo / relative
    if not _require(path.is_file(), f"{label} is missing: {relative}", failures):
        return
    try:
        actual = _sha256_file(path)
    except OSError as error:
        failures.append(f"{label} cannot be read: {relative}: {error}")
        return
    if _require(actual == expected, f"{label} hash drift: {relative} got {actual} expected {expected}", failures):
        checked.append(label)


def _load_lock(repo: Path) -> tuple[dict[str, Any], str]:
    path = repo / LOCK_PATH
    if not path.exists():
        raise LockError(f"input lock is missing: {LOCK_PATH}")
    try:
        lock_bytes = path.read_bytes()
        document = parse_json(lock_bytes)
    except (OSError, ValueError) as error:
        raise LockError(f"cannot read input policy {LOCK_PATH}: {error}") from error
    if not isinstance(document, dict):
        raise LockError("input lock root is not an object")
    if document.get("schema") != 1:
        raise LockError("input lock schema is not 1")
    return document, sha256_bytes(lock_bytes)


def _verify_version(version: str) -> bool:
    parts = version.split(".")
    try:
        numbers = tuple(int(part) for part in parts)
    except ValueError:
        return False
    return numbers >= (3, 11)


def _verify_selection(repo: Path, lock: dict[str, Any], profile_name: str, failures: list[str], checked: list[str]) -> None:
    expected = lock["selections"][profile_name]
    try:
        selection = _load_selection(repo, profile_name)
    except Exception as error:
        failures.append(f"{profile_name} selection resolution failed: {error}")
        return
    if selection.manifest_hash != expected["manifest_hash"]:
        failures.append(f"{profile_name} manifest hash drift: got {selection.manifest_hash} expected {expected['manifest_hash']}")
    if selection.payload_hash != expected["payload_hash"]:
        failures.append(f"{profile_name} payload hash drift: got {selection.payload_hash} expected {expected['payload_hash']}")
    if list(selection.case_ids) != expected["case_ids"]:
        failures.append(f"{profile_name} case selection drift: got {list(selection.case_ids)!r} expected {expected['case_ids']!r}")
    revisions = {case.case_id: case.contract_revision for case in selection.cases}
    expected_revisions = {case["id"]: case["contract_revision"] for case in expected["cases"]}
    if revisions != expected_revisions:
        failures.append(f"{profile_name} contract revision drift: got {revisions!r} expected {expected_revisions!r}")
    if _normalization_rules(selection) != expected["normalization_rules"]:
        failures.append(f"{profile_name} normalization rules drift")
    if sorted((case, reason) for case, reason in selection.excluded) != sorted(
        (item["case"], item["reason"]) for item in expected["excluded"]
    ):
        failures.append(f"{profile_name} exclusion drift")
    if _selection_lock(selection)["cases"] != expected["cases"]:
        failures.append(f"{profile_name} case policy drift")
    checked.append(f"{profile_name} selection")


def _require_lock_shape(lock: dict[str, Any]) -> None:
    required = (
        ("repository", "binding"),
        ("harness", "files"),
        ("dev_container", "digest"),
        ("qemu", "path"),
        ("qemu", "resolved_path"),
        ("qemu", "version"),
        ("qemu", "sha256"),
        ("linux", "version"),
        ("linux", "makefile_path"),
        ("linux", "makefile_sha256"),
        ("linux", "nix_path"),
        ("linux", "nix_sha256"),
        ("linux", "config_path"),
        ("linux", "config_sha256"),
        ("linux", "cmdline"),
        ("linux", "bzimage_path"),
        ("linux", "bzimage_sha256"),
        ("adapter", "e2fsprogs_nix_path"),
        ("adapter", "e2fsprogs_nix_sha256"),
        ("adapter", "xfsprogs_nix_path"),
        ("adapter", "xfsprogs_nix_sha256"),
        ("adapter", "xfs_images"),
        ("adapter", "disk_size_bytes"),
        ("adapter", "serial"),
        ("adapter", "disk_path"),
        ("adapter", "disk_sha256"),
        ("adapter", "ext4_disk_path"),
        ("adapter", "ext4_disk_sha256"),
        ("adapter", "bad_root_disk_path"),
        ("adapter", "bad_root_disk_sha256"),
        ("adapter", "checksummed_disk_path"),
        ("adapter", "checksummed_disk_sha256"),
        ("adapter", "bad_root_checksum_disk_path"),
        ("adapter", "bad_root_checksum_disk_sha256"),
        ("adapter", "recovery_disk_path"),
        ("adapter", "recovery_disk_sha256"),
        ("adapter", "multigroup_disk_path"),
        ("adapter", "multigroup_disk_sha256"),
        ("adapter", "sparse_disk_path"),
        ("adapter", "sparse_disk_sha256"),
        ("adapter", "wrong_disk_path"),
        ("adapter", "wrong_disk_sha256"),
        ("adapter", "wrong_filesystem_path"),
        ("adapter", "wrong_filesystem_sha256"),
        ("probe", "source_path"),
        ("probe", "source_sha256"),
        ("probe", "nix_path"),
        ("probe", "nix_sha256"),
        ("probe", "binary_path"),
        ("probe", "binary_sha256"),
        ("probe", "input_path"),
        ("probe", "input_payload_sha256"),
        ("probe", "initramfs_path"),
        ("probe", "initramfs_sha256"),
        ("asterinas_build", "cargo_lock_path"),
        ("asterinas_build", "cargo_lock_sha256"),
        ("asterinas_build", "rust_toolchain_path"),
        ("asterinas_build", "rust_toolchain_sha256"),
        ("asterinas_build", "flake_lock_path"),
        ("asterinas_build", "flake_lock_sha256"),
        ("asterinas_build", "nixpkgs_path"),
        ("asterinas_build", "nixpkgs_sha256"),
        ("asterinas_build", "kernel_path"),
        ("asterinas_build", "kernel_sha256"),
        ("asterinas_build", "rw_kernel_path"),
        ("asterinas_build", "rw_kernel_sha256"),
        ("asterinas_build", "source_tree_sha256"),
        ("selections", "selfcheck", "manifest_hash"),
        ("selections", "selfcheck", "payload_hash"),
        ("selections", "selfcheck", "case_ids"),
        ("selections", "selfcheck", "cases"),
        ("selections", "selfcheck", "excluded"),
        ("selections", "selfcheck", "normalization_rules"),
        ("selections", "lc02-selftest", "manifest_hash"),
        ("selections", "lc02-selftest", "payload_hash"),
        ("selections", "lc02-selftest", "case_ids"),
        ("selections", "lc02-selftest", "cases"),
        ("selections", "lc02-selftest", "excluded"),
        ("selections", "lc02-selftest", "normalization_rules"),
        ("selections", "adapter", "manifest_hash"),
        ("selections", "adapter", "payload_hash"),
        ("selections", "adapter", "case_ids"),
        ("selections", "adapter", "cases"),
        ("selections", "adapter", "excluded"),
        ("selections", "adapter", "normalization_rules"),
        ("selections", "pilot-ext2", "manifest_hash"),
        ("selections", "pilot-ext2", "payload_hash"),
        ("selections", "pilot-ext2", "case_ids"),
        ("selections", "pilot-ext2", "cases"),
        ("selections", "pilot-ext2", "excluded"),
        ("selections", "pilot-ext2", "normalization_rules"),
        ("selections", "pilot-fd", "manifest_hash"),
        ("selections", "pilot-fd", "payload_hash"),
        ("selections", "pilot-fd", "case_ids"),
        ("selections", "pilot-fd", "cases"),
        ("selections", "pilot-fd", "excluded"),
        ("selections", "pilot-fd", "normalization_rules"),
        ("selections", "s0-errors", "manifest_hash"),
        ("selections", "s0-errors", "payload_hash"),
        ("selections", "s0-errors", "case_ids"),
        ("selections", "s0-errors", "cases"),
        ("selections", "s0-errors", "excluded"),
        ("selections", "s0-errors", "normalization_rules"),
        ("selections", "s0-persistence", "manifest_hash"),
        ("selections", "s0-persistence", "payload_hash"),
        ("selections", "s0-persistence", "case_ids"),
        ("selections", "s0-persistence", "cases"),
        ("selections", "s0-persistence", "excluded"),
        ("selections", "s0-persistence", "normalization_rules"),
        ("selections", "corpus-smoke", "manifest_hash"),
        ("selections", "corpus-smoke", "payload_hash"),
        ("selections", "corpus-smoke", "case_ids"),
        ("selections", "corpus-smoke", "cases"),
        ("selections", "corpus-smoke", "excluded"),
        ("selections", "corpus-smoke", "normalization_rules"),
    )
    missing: list[str] = []
    for path in required:
        value: Any = lock
        for part in path:
            if not isinstance(value, dict) or part not in value:
                missing.append(".".join(path))
                break
            value = value[part]
    if missing:
        raise LockError("input lock is missing required fields: " + ", ".join(missing))


def verify_lock_document(repo: Path, lock: dict[str, Any], build_missing: bool = True) -> tuple[str, ...]:
    from fixtures import xfs, xfs_dirty

    _require_lock_shape(lock)
    failures: list[str] = []
    checked: list[str] = []

    if not _verify_version(sys.version.split()[0]):
        failures.append(f"Python is below the locked minimum: {sys.version.split()[0]}")
    else:
        checked.append("python version")

    if lock["repository"].get("binding") != "run-effective-lock":
        failures.append(f"repository binding drift: {lock['repository'].get('binding')!r}")
    else:
        checked.append("repository binding")

    expected_harness = lock["harness"]["files"]
    actual_harness_paths = harness_file_paths(repo)
    if not isinstance(expected_harness, dict) or sorted(expected_harness) != sorted(actual_harness_paths):
        failures.append("harness input set drift")
    else:
        harness_failed = False
        for relative, expected_hash in sorted(expected_harness.items()):
            before = len(failures)
            _check_file_hash(repo, relative, expected_hash, f"harness input {relative}", failures, checked)
            harness_failed = harness_failed or len(failures) != before
        if not harness_failed:
            checked.append("harness inputs")

    qemu_lock = lock["qemu"]
    qemu_path = Path(qemu_lock["path"])
    if not qemu_path.exists():
        failures.append(f"qemu binary is missing: {qemu_path}")
    else:
        resolved = resolve_qemu_path(qemu_path)
        if str(resolved) != qemu_lock["resolved_path"]:
            failures.append(f"qemu resolved path drift: got {resolved} expected {qemu_lock['resolved_path']}")
        actual_hash = _sha256_file(resolved)
        if actual_hash != qemu_lock["sha256"]:
            failures.append(f"qemu binary hash drift: got {actual_hash} expected {qemu_lock['sha256']}")
        try:
            actual_version = qemu_version(qemu_path)
        except Exception as error:
            failures.append(f"qemu version probe failed: {error}")
        else:
            if actual_version != qemu_lock["version"]:
                failures.append(f"qemu version drift: got {actual_version} expected {qemu_lock['version']}")
        if not any(item.startswith("qemu ") for item in failures):
            checked.append("qemu")

    try:
        digest = _docker_image_digest()
        if digest != lock["dev_container"]["digest"]:
            failures.append(f"dev container digest drift: got {digest} expected {lock['dev_container']['digest']}")
        checked.append("dev container")
    except LockError as error:
        failures.append(str(error))

    linux = lock["linux"]
    probe = lock["probe"]
    adapter = lock["adapter"]
    asterinas_build = lock["asterinas_build"]
    for section, path_key, hash_key, label in (
        (adapter, "e2fsprogs_nix_path", "e2fsprogs_nix_sha256", "adapter e2fsprogs Nix expression"),
        (adapter, "xfsprogs_nix_path", "xfsprogs_nix_sha256", "adapter xfsprogs Nix expression"),
        (linux, "makefile_path", "makefile_sha256", "Linux makefile"),
        (linux, "nix_path", "nix_sha256", "Linux Nix expression"),
        (linux, "config_path", "config_sha256", "Linux config"),
        (probe, "source_path", "source_sha256", "probe source"),
        (probe, "nix_path", "nix_sha256", "probe Nix expression"),
        (probe, "input_path", "input_payload_sha256", "probe input payload"),
        (asterinas_build, "cargo_lock_path", "cargo_lock_sha256", "Cargo.lock"),
        (asterinas_build, "rust_toolchain_path", "rust_toolchain_sha256", "rust toolchain"),
        (asterinas_build, "flake_lock_path", "flake_lock_sha256", "flake lock"),
        (asterinas_build, "nixpkgs_path", "nixpkgs_sha256", "nixpkgs import"),
    ):
        _check_file_hash(repo, section[path_key], section[hash_key], label, failures, checked)

    if linux["cmdline"] != BASE_CMDLINE:
        failures.append(f"Linux cmdline drift in runner: {BASE_CMDLINE!r} != {linux['cmdline']!r}")
    checked.append("Linux cmdline")

    linux_path = repo / linux["bzimage_path"]
    if not linux_path.exists() and build_missing and not failures:
        build_linux(repo)
    _check_file_hash(repo, linux["bzimage_path"], linux["bzimage_sha256"], "Linux bzImage", failures, checked)

    probe_cache = repo / probe["binary_path"]
    if not probe_cache.exists() and build_missing and not failures:
        build_probe(repo)
    _check_file_hash(repo, probe["binary_path"], probe["binary_sha256"], "probe binary", failures, checked)

    initramfs_cache = repo / probe["initramfs_path"]
    if not initramfs_cache.exists() and build_missing and probe_cache.exists():
        build_initramfs(repo)
    _check_file_hash(repo, probe["initramfs_path"], probe["initramfs_sha256"], "probe initramfs", failures, checked)

    adapter_cache = repo / adapter["disk_path"]
    if not adapter_cache.exists() and build_missing and not failures:
        build_adapter_fixtures(repo)
    for path_key, hash_key, label in (
        ("disk_path", "disk_sha256", "adapter disk"),
        ("ext4_disk_path", "ext4_disk_sha256", "adapter ext4 disk"),
        ("bad_root_disk_path", "bad_root_disk_sha256", "adapter ext4 disk with invalid root"),
        ("checksummed_disk_path", "checksummed_disk_sha256", "adapter checksummed ext4 disk"),
        ("bad_root_checksum_disk_path", "bad_root_checksum_disk_sha256", "adapter ext4 disk with invalid root checksum"),
        ("recovery_disk_path", "recovery_disk_sha256", "adapter ext4 disk with pending replay"),
        ("multigroup_disk_path", "multigroup_disk_sha256", "adapter multi-group ext4 disk"),
        ("sparse_disk_path", "sparse_disk_sha256", "adapter sparse ext4 disk"),
        ("wrong_disk_path", "wrong_disk_sha256", "adapter wrong-disk fixture"),
        ("wrong_filesystem_path", "wrong_filesystem_sha256", "adapter wrong-filesystem fixture"),
    ):
        _check_file_hash(repo, adapter[path_key], adapter[hash_key], label, failures, checked)
    for name in (*xfs.NAMES, *xfs.CORRUPTIONS):
        image = adapter["xfs_images"].get(f"xfs-{name}.xfs")
        if not isinstance(image, dict) or set(image) != {"path", "sha256"}:
            failures.append(f"missing XFS image lock: {name}")
            continue
        _check_file_hash(repo, image["path"], image["sha256"], f"XFS {name} image", failures, checked)
    dirty = adapter["xfs_images"].get("xfs-dirty-cut.xfs")
    if not isinstance(dirty, dict) or dirty.get("sha256") != xfs_dirty.IMAGE_SHA256:
        failures.append("missing or changed XFS dirty image lock")
    else:
        dirty_path = repo / dirty["path"]
        clean_path = repo / xfs.FIXTURE_DIR / "clean.xfs"
        if not dirty_path.exists() and build_missing and clean_path.is_file():
            try:
                xfs_dirty.ensure(clean_path, dirty_path)
            except (OSError, ValueError) as error:
                failures.append(f"failed to reconstruct XFS dirty image: {error}")
        _check_file_hash(repo, dirty["path"], dirty["sha256"], "XFS dirty image", failures, checked)
    attr = adapter["xfs_images"].get("xfs-attr-cut.xfs")
    if not isinstance(attr, dict) or attr.get("sha256") != xfs_dirty.ATTR_IMAGE_SHA256:
        failures.append("missing or changed XFS attribute split image lock")
    else:
        attr_path = repo / attr["path"]
        clean_path = repo / xfs.FIXTURE_DIR / "clean.xfs"
        if not attr_path.exists() and build_missing and clean_path.is_file():
            try:
                xfs_dirty.ensure_attr(clean_path, attr_path)
            except (OSError, ValueError) as error:
                failures.append(f"failed to reconstruct XFS attribute split image: {error}")
        _check_file_hash(repo, attr["path"], attr["sha256"], "XFS attribute split image", failures, checked)
    unlinked = adapter["xfs_images"].get("xfs-unlinked.xfs")
    if not isinstance(unlinked, dict) or unlinked.get("sha256") != xfs_dirty.UNLINKED_IMAGE_SHA256:
        failures.append("missing or changed XFS open-unlinked image lock")
    else:
        unlinked_path = repo / unlinked["path"]
        clean_path = repo / xfs.FIXTURE_DIR / "clean.xfs"
        if not unlinked_path.exists() and build_missing and clean_path.is_file():
            try:
                xfs_dirty.ensure_unlinked(clean_path, unlinked_path)
            except (OSError, ValueError) as error:
                failures.append(f"failed to reconstruct XFS open-unlinked image: {error}")
        _check_file_hash(repo, unlinked["path"], unlinked["sha256"], "XFS open-unlinked image", failures, checked)
    efi = adapter["xfs_images"].get("xfs-efi-cut.xfs")
    if not isinstance(efi, dict) or efi.get("sha256") != xfs_dirty.EFI_IMAGE_SHA256:
        failures.append("missing or changed XFS extent-free image lock")
    else:
        efi_path = repo / efi["path"]
        clean_path = repo / xfs.FIXTURE_DIR / "clean.xfs"
        if not efi_path.exists() and build_missing and clean_path.is_file():
            try:
                xfs_dirty.ensure_efi(clean_path, efi_path)
            except (OSError, ValueError) as error:
                failures.append(f"failed to reconstruct XFS extent-free image: {error}")
        _check_file_hash(repo, efi["path"], efi["sha256"], "XFS extent-free image", failures, checked)
    rui_home = adapter["xfs_images"].get("xfs-rui-home-cut.xfs")
    if not isinstance(rui_home, dict) or rui_home.get("sha256") != xfs_dirty.RUI_HOME_CUT_IMAGE_SHA256:
        failures.append("missing or changed XFS RUI home-cut image lock")
    else:
        rui_home_path = repo / rui_home["path"]
        efi_path = repo / efi["path"] if isinstance(efi, dict) else repo / xfs.FIXTURE_DIR / "efi-cut.xfs"
        if not rui_home_path.exists() and build_missing and efi_path.is_file():
            try:
                xfs_dirty.ensure_rui_home_cut(efi_path, rui_home_path)
            except (OSError, ValueError) as error:
                failures.append(f"failed to reconstruct XFS RUI home-cut image: {error}")
        _check_file_hash(repo, rui_home["path"], rui_home["sha256"], "XFS RUI home-cut image", failures, checked)
    if adapter["serial"] != "qual-lc06-adapter":
        failures.append(f"adapter serial drift: {adapter['serial']!r}")
    else:
        checked.append("adapter serial")

    actual_source_tree = asterinas_source_tree_hash(repo)
    if actual_source_tree != asterinas_build["source_tree_sha256"]:
        failures.append(f"Asterinas source tree drift: got {actual_source_tree} expected {asterinas_build['source_tree_sha256']}")
    else:
        checked.append("Asterinas source tree")

    asterinas_kernel = repo / asterinas_build["kernel_path"]
    rw_kernel = repo / asterinas_build["rw_kernel_path"]
    if (not asterinas_kernel.exists() or not rw_kernel.exists()) and build_missing and not failures:
        build_asterinas(repo)
    _check_file_hash(repo, asterinas_build["kernel_path"], asterinas_build["kernel_sha256"], "Asterinas kernel", failures, checked)
    _check_file_hash(repo, asterinas_build["rw_kernel_path"], asterinas_build["rw_kernel_sha256"], "Asterinas experimental ext4 kernel", failures, checked)
    if asterinas_build["kernel_sha256"] == asterinas_build["rw_kernel_sha256"]:
        failures.append("default and experimental Asterinas kernels have identical hashes")

    for profile_name in ("selfcheck", "lc02-selftest", "adapter", "pilot-ext2", "pilot-fd", "s0-errors", "s0-block", "s0-persistence", "ext4-read", "ext4-policy", "ext4-recovery", "ext4-read-extra", "ext4-journal", "ext4-alloc", "ext4-dir", "ext4-ops", "ext4-orphan", "ext4-xattr", "ext4-durability", "ext4-errors", "effects", "xfs-policy", "xfs-read", "xfs-recovery", "xfs-recovery-refusal", "xfs-read-write-refusal", "corpus-smoke"):
        _verify_selection(repo, lock, profile_name, failures, checked)

    if failures:
        raise LockError("; ".join(failures))
    return tuple(checked)


def verify_lock(repo: Path, build_missing: bool = True) -> LockVerification:
    document, policy_hash = _load_lock(repo)
    checked = verify_lock_document(repo, document, build_missing)
    if _sha256_file(repo / LOCK_PATH) != policy_hash:
        raise LockError("input policy changed during verification")
    return LockVerification(
        lock_hash=policy_hash,
        checked=checked,
        repository=repository_provenance(repo),
        document=document,
    )


def verify_paired_policy(repo: Path, copied_policy: Path, report: dict[str, Any], effective: Path) -> LockVerification:
    """Bind a paired run's policy and effective lock to the current checkout.

    This read-only check does not build or replace missing inputs.
    """
    document, current_hash = _load_lock(repo)
    if _sha256_file(copied_policy) != current_hash or report["lock_hash"] != current_hash:
        raise LockError("paired policy differs from the current checkout policy")
    effective_bytes = effective.read_bytes()
    if sha256_bytes(effective_bytes) != report["effective_lock_sha256"]:
        raise LockError("paired effective lock differs from its report")
    prior = parse_json(effective_bytes)
    identity = repository_provenance(repo)
    if prior["policy_lock_sha256"] != current_hash or prior["profile"] != "xfs-recovery" or prior["repository"] != identity:
        raise LockError("paired effective lock differs from the current checkout identity")
    selection = document["selections"]["xfs-recovery"]
    if prior["selection"] != selection or (report["manifest_hash"], report["payload_hash"]) != (
        selection["manifest_hash"], selection["payload_hash"],
    ) or prior["input_hashes"] != report["input_hashes"] or prior["backend"] != report["backend_identity"]:
        raise LockError("paired effective lock disagrees with its policy or report")
    if asterinas_source_tree_hash(repo) != document["asterinas_build"]["source_tree_sha256"]:
        raise LockError("current source tree differs from the pinned kernel source")
    if _sha256_file(repo / LOCK_PATH) != current_hash:
        raise LockError("current checkout policy changed during verification")
    return LockVerification(current_hash, tuple(prior["checked_inputs"]) + (
        "current paired policy", "current checkout identity", "current source tree",
    ), identity, document)


def require_passing_paired_selection(report: dict[str, Any], document: dict[str, Any]) -> None:
    """Require a passing result for every case in the locked paired selection."""
    selected = document["selections"]["xfs-recovery"]
    case_ids = selected["case_ids"]
    snapshot = report.get("selection_snapshot", {})
    outcomes = report.get("outcomes", {})
    backends = report.get("backends", {})
    if (not case_ids or len(set(case_ids)) != len(case_ids)
        or report.get("profile") != "xfs-recovery" or report.get("candidate") != "asterinas"
        or report.get("run_errors") != [] or report.get("teardown_errors") != [] or report.get("accounting_diagnostics") != []
        or report.get("selected_count") != len(case_ids) or report.get("dispositions") != {"PASS": len(case_ids)}
        or snapshot.get("case_ids") != case_ids
        or snapshot.get("manifest_hash") != selected["manifest_hash"]
        or snapshot.get("payload_hash") != selected["payload_hash"]
        or set(outcomes) != set(case_ids)
        or any(outcomes[case_id].get("disposition") != "PASS" for case_id in case_ids)
        or set(backends) != {"reference", "candidate"}
        or any(set(backends[role]) != set(case_ids) for role in ("reference", "candidate"))
        or any(
            (evidence.get("execution_outcome"), evidence.get("exit_code"), evidence.get("teardown_state"),
             evidence.get("final_status"), evidence.get("ingestion_diagnostics"),
             evidence.get("storage_diagnostics"), evidence.get("image_failures"))
            != ("exit", 0, "verified-empty", "pass", [], [], [])
            for role in ("reference", "candidate") for evidence in backends[role].values()
        )):
        raise LockError("paired report does not pass the complete locked XFS recovery selection")


def require_current_policy(repo: Path, copied_policy: Path, verification: LockVerification) -> None:
    """Reject policy or checkout identity drift after the paired run was bound."""
    if _sha256_file(repo / LOCK_PATH) != verification.lock_hash or _sha256_file(copied_policy) != verification.lock_hash:
        raise LockError("paired policy changed after verification")
    if repository_provenance(repo) != verification.repository:
        raise LockError("checkout identity changed after verification")


def effective_lock_bytes(
    verification: LockVerification,
    selection: Selection,
    input_hashes: dict[str, str],
    backend: dict[str, str] | None = None,
) -> bytes:
    document = {
        "schema": 1,
        "policy_lock_sha256": verification.lock_hash,
        "repository": verification.repository,
        "profile": selection.profile_name,
        "selection": _selection_lock(selection),
        "checked_inputs": list(verification.checked),
        "input_hashes": input_hashes,
        "backend": backend or {},
    }
    return (json.dumps(document, sort_keys=True, indent=2) + "\n").encode("utf-8")


def write_effective_lock(
    path: Path,
    verification: LockVerification,
    selection: Selection,
    input_hashes: dict[str, str],
    backend: dict[str, str] | None = None,
) -> str:
    data = effective_lock_bytes(verification, selection, input_hashes, backend)
    atomic_write_bytes(path, data)
    return sha256_bytes(data)
