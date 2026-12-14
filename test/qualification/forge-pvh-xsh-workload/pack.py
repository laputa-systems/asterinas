import hashlib
import json
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
from io import BytesIO
from pathlib import Path, PurePosixPath

from qualcore.initramfs import CpioEntry, newc_archive, probe_entries

HERE = Path(__file__).resolve().parent
CORE_TOOLS = ("true", "false", "sleep", "cat", "pwd", "printenv", "echo", "printf")
CORE_CASES = ("core-wc-small", "core-sort-small", "core-awk-small", "core-traversal-small", "core-json-small")
PORTED = {
    "stdlib/numeric": "tests/xsh/stdlib/numeric.xsh",
    "stdlib/regex": "tests/xsh/stdlib/regex.xsh",
    "stdlib/sqlite": "tests/xsh/stdlib/sqlite.xsh",
    "stdlib/process": "tests/xsh/stdlib/process.xsh",
    "stdlib/fs": "tests/xsh/stdlib/fs.xsh",
    "stdlib/unix_process": "tests/xsh/stdlib/unix_process.xsh",
    "stdlib/unix_poll": "tests/xsh/stdlib/unix_poll.xsh",
    "par-map-work-list": "tests/xsh/par-map-work-list.xsh",
}
UNPORTED = {"stdlib/net_redirects": "tests/xsh/stdlib/net_redirects.xsh"}
GUEST_FILES = ("driver.xsh", "qt.xsh", "lifecycle.xsh", "orphan.xsh")


def fail(message):
    raise SystemExit(f"pack.py: {message}")


def table(path):
    rows = {}
    for line in path.read_text().splitlines():
        key, _, value = line.partition("\t")
        if key in rows:
            fail(f"duplicate case {key} in {path.name}")
        rows[key] = value
    return rows


class Tree:
    def __init__(self):
        self.entries = {}

    def add(self, name, mode, data=b""):
        name = str(PurePosixPath(name))
        for parent in PurePosixPath(name).parents:
            if str(parent) != "." and str(parent) not in self.entries:
                self.entries[str(parent)] = CpioEntry(str(parent), stat.S_IFDIR | 0o755)
        if name in self.entries and not stat.S_ISDIR(mode):
            fail(f"duplicate entry {name}")
        self.entries[name] = CpioEntry(name, mode, data)

    def file(self, name, data, mode=0o644):
        self.add(name, stat.S_IFREG | mode, data)

    def link(self, name, target):
        self.add(name, stat.S_IFLNK | 0o777, target.encode())

    def copy(self, source, name):
        for path in sorted(source.rglob("*")):
            relative = path.relative_to(source).as_posix()
            if path.is_symlink():
                self.link(f"{name}/{relative}", str(path.readlink()))
            elif path.is_dir():
                self.add(f"{name}/{relative}", stat.S_IFDIR | 0o755)
            else:
                self.file(f"{name}/{relative}", path.read_bytes(), 0o755 if path.stat().st_mode & 0o111 else 0o644)


def main():
    if len(sys.argv) != 6:
        fail("usage: XSH XSH_SHA256 XSH_REPOSITORY XSH_COMMIT OUT.cpio")
    xsh, xsh_sha, repository, commit, out = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]), sys.argv[4], Path(sys.argv[5])
    binary = xsh.read_bytes()
    if hashlib.sha256(binary).hexdigest() != xsh_sha:
        fail("xsh digest mismatch")
    if subprocess.run(["git", "-C", str(repository), "rev-parse", f"{commit}^{{commit}}"], capture_output=True, text=True, check=True).stdout.strip() != commit:
        fail("XSH_COMMIT must be a full commit id")
    selected = [line for line in (HERE / "cases.txt").read_text().splitlines()]
    not_run = table(HERE / "not-run.tsv")
    with tempfile.TemporaryDirectory(prefix="xsh-workload-") as scratch:
        source = Path(scratch) / "xsh"
        source.mkdir()
        archive = subprocess.run(["git", "-C", str(repository), "archive", "--format=tar", commit], capture_output=True, check=True).stdout
        with tarfile.open(fileobj=BytesIO(archive)) as tar:
            tar.extractall(source, filter="tar")
        sys.path[:0] = [str(source)]
        from dev.performance import core_cases
        from bench.consolidation import fixtures as consolidation

        tree = Tree()
        for entry in probe_entries(binary, b""):
            if not entry.name.startswith("qual"):
                tree.entries[entry.name] = entry
        tree.add("tmp", stat.S_IFDIR | 0o1777)
        tree.link("bin/xsh", "/init")
        tree.link("bin/lib", "/core/lib")
        tree.link("usr/bin/lib", "/core/lib")
        for tool in CORE_TOOLS:
            tree.file(f"bin/{tool}", (source / f"core/{tool}.xsh").read_bytes(), 0o755)
        tree.link("usr/bin/printf", "/bin/printf")
        tree.copy(source / "core/lib", "core/lib")
        for tool in ("wc", "sort", "awk"):
            tree.file(f"core/{tool}.xsh", (source / f"core/{tool}.xsh").read_bytes())
        for name in GUEST_FILES:
            tree.file(f"w/{name}", (HERE / name).read_bytes())

        cases, known = {}, set()

        def exact(case_id, script, args, expected):
            tree.file(f"fx/expected/{case_id.replace('::', '.')}", expected)
            cases[case_id] = {"id": case_id, "kind": "exact", "script": script, "args": list(args),
                              "expected": f"/fx/expected/{case_id.replace('::', '.')}"}

        tree.file("w/startup.xsh", (source / "bench/consolidation/xsh/startup.xsh").read_bytes())
        exact("exact::startup", "/w/startup.xsh", [], b"ready\n")
        tree.file("w/sqlite-settings.xsh", (source / "examples/sqlite-settings.xsh").read_bytes())
        exact("exact::sqlite-settings", "/w/sqlite-settings.xsh", ["--database", "settings.sqlite"], b"1 rows updated\nfeature = enabled\n")

        host_fixtures = Path(scratch) / "core-fixtures"
        host_fixtures.mkdir()
        for script in ("json", "traversal"):
            tree.file(f"w/perf/{script}.xsh", (source / f"dev/performance/fixtures/core-cases/{script}.xsh").read_bytes())
        for name in CORE_CASES:
            workload = core_cases.prepare_case(name, fixtures=host_fixtures, source_root=source)
            tree.copy(host_fixtures / name, f"fx/core/{name}")
            guest = lambda text: text.replace(str(host_fixtures), "/fx/core").replace(str(source / "core"), "/core").replace(str(source / "dev/performance/fixtures/core-cases"), "/w/perf")
            exact(f"core::{name}", guest(str(workload.script)), [guest(arg) for arg in workload.arguments],
                  workload.expected_stdout.replace(str(host_fixtures).encode(), b"/fx/core"))

        bench = Path(scratch) / "consolidation"
        consolidation.generate(bench)
        tree.file("fx/consolidation/capability.h", (bench / "capability.h").read_bytes())
        for workload in ("spawn", "pipeline"):
            tree.file(f"w/bench/{workload}.xsh", (source / f"bench/consolidation/xsh/{workload}.xsh").read_bytes())
            exact(f"consolidation::{workload}", f"/w/bench/{workload}.xsh", ["/fx/consolidation"], (bench / "expected" / workload).read_bytes())

        port = __import__("port")
        for prefix, relative in PORTED.items():
            module = prefix.split("/")[-1].replace("-", "_")
            text, reasons = port.port_file((source / relative).read_text())
            tree.file(f"w/{module}.xsh", text.encode())
            for name, why in reasons.items():
                case_id = f"{prefix}::{name}"
                known.add(case_id)
                if why:
                    if not_run.get(case_id) != "; ".join(why):
                        fail(f"{case_id} is unportable ({'; '.join(why)}) but not-run.tsv says {not_run.get(case_id)!r}")
                    continue
                cases[case_id] = {"id": case_id, "kind": "test", "script": f"/w/{module}.xsh", "args": [name], "expected": ""}
        for name in ("test_spawn_wait_exit_statuses", "test_signals_terminate_children", "test_pipeline_reaches_eof", "test_files_and_directories"):
            cases[f"guest/lifecycle::{name}"] = {"id": f"guest/lifecycle::{name}", "kind": "test", "script": "/w/lifecycle.xsh", "args": [name], "expected": ""}
        for prefix, relative in UNPORTED.items():
            for name in re.findall(r"^test (\w+)", (source / relative).read_text(), re.M):
                known.add(f"{prefix}::{name}")
        cases["pid1::orphan"] = {"id": "pid1::orphan", "kind": "pid1-orphan", "script": "/w/orphan.xsh", "args": [], "expected": ""}

        for case_id in selected:
            if case_id not in cases:
                fail(f"selected case {case_id} cannot be built")
            if case_id in not_run:
                fail(f"{case_id} is both selected and not run")
        for case_id in not_run:
            if case_id not in cases and case_id not in known:
                fail(f"not-run.tsv names an unknown case: {case_id}")
        for case_id in sorted(set(cases) | known):
            if case_id not in selected and case_id not in not_run:
                fail(f"{case_id} is neither selected nor recorded as not run")
        tree.file("w/cases.json", (json.dumps([cases[case_id] for case_id in selected], indent=1) + "\n").encode())
        data = newc_archive(list(tree.entries.values()))
    with out.open("xb") as handle:
        handle.write(data)
    print(hashlib.sha256(data).hexdigest(), len(selected))


if __name__ == "__main__":
    sys.path.insert(0, str(HERE))
    main()