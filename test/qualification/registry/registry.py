# SPDX-License-Identifier: MPL-2.0

"""List regression selection and source declarations, not execution results."""

import re
import subprocess
from pathlib import Path
from typing import TypedDict

ROOT = Path("test/initramfs/src/regression")
NIX = Path("test/initramfs/nix/regression/default.nix")
REFERENCE = re.compile(r"(?<![\w./-])\./([\w./-]+)")


class Case(TypedDict):
    id: str
    source: str
    selection: str
    selection_sources: list[str]
    subtests: list[str]


class UnresolvedReference(TypedDict):
    id: str
    runner: str
    selection: str


class Registry(TypedDict):
    schema: int
    platform: str
    meaning: str
    selection_scope: str
    unresolved_makefiles: list[str]
    unresolved_references: list[UnresolvedReference]
    cases: list[Case]


def shell_references(text: str) -> list[tuple[str, str]]:
    result = []
    depth = 0
    for line in text.splitlines():
        line = line.split("#", 1)[0]
        stripped = line.strip()
        if re.match(r"^(fi|esac|done|})\b", stripped) or stripped == "}":
            depth = max(0, depth - 1)
        for match in REFERENCE.finditer(line):
            prefix = line[:match.start()].strip()
            status = "selected" if depth == 0 and not prefix else "conditional"
            result.append((match.group(1), status))
        if (re.match(r"^(if|case|for|while|until)\b", stripped)
                or re.match(r"^[\w]+\(\)\s*\{", stripped)):
            depth += 1
    return result


def subtests(text: str) -> list[str]:
    text = re.sub(r"/\*.*?\*/|//[^\n]*", "", text, flags=re.S)
    return sorted(set(re.findall(r"\bFN_TEST\s*\(\s*([A-Za-z_]\w*)\s*\)", text)))


def package_dirs(root: Path, platform: str) -> list[str]:
    text = (root / NIX).read_text()
    match = re.search(r"\bsubDirs\s*=\s*\[(.*?)\];", text, re.S)
    if match is None:
        raise ValueError("cannot identify regression Nix package directories")
    names = re.findall(r'"([\w-]+)"', match.group(1))
    if re.sub(r'"[\w-]+"|\s+', "", match.group(1)):
        raise ValueError("unsupported regression Nix directory expression")
    if not names or not all(re.search(r"\b" + name + r"\s*=\s*callPackage", text) for name in ("device", "network", "intel_tdx")):
        raise ValueError("cannot identify explicit regression Nix packages")
    names += ["device", "network"]
    if platform == "x86_64-linux":
        names.append("intel_tdx")
    return sorted(set(names))


def make_variables(directory: Path, platform: str) -> dict[str, list[str]]:
    result = subprocess.run(
        ["make", "-rR", "-qp", f"HOST_PLATFORM={platform}", "TEST_PLATFORM=asterinas", "OUTPUT_DIR=/registry-output"],
        cwd=directory, text=True, capture_output=True, timeout=30, check=False,
    )
    if result.returncode not in (0, 1):
        raise ValueError(f"cannot inspect {directory}: {result.stderr.strip()}")
    values = {}
    for line in result.stdout.splitlines():
        match = re.match(r"^(C_OBJS|ASM_OBJS|SCRIPTS|SUBDIRS)\s*:=\s*(.*)$", line)
        if match:
            values[match.group(1)] = match.group(2).split()
    return values


def build_registry(repo_root: Path, platform: str = "x86_64-linux") -> Registry:
    root = Path(repo_root)
    source_root = root / ROOT
    packaged = {}
    queue = list(package_dirs(root, platform))
    visited = set()
    unresolved_makefiles = []
    while queue:
        name = queue.pop(0)
        if name in visited:
            raise ValueError(f"duplicate Make directory: {name}")
        visited.add(name)
        directory = source_root / name
        values = make_variables(directory, platform)
        if not {"C_OBJS", "ASM_OBJS", "SCRIPTS"} <= values.keys():
            unresolved_makefiles.append(str((directory / "Makefile").relative_to(root)))
            continue
        for subdir in values.get("SUBDIRS", []):
            queue.append(f"{name}/{subdir}")
        for variable, suffix in (("C_OBJS", ".c"), ("ASM_OBJS", ".S"), ("SCRIPTS", "")):
            for target in values[variable]:
                prefix = "/registry-output/"
                if not target.startswith(prefix):
                    raise ValueError(f"unexpected Make target: {target}")
                case = target[len(prefix):]
                source = source_root / (case + suffix)
                if not source.is_file():
                    raise ValueError(f"missing source for {case}")
                packaged[case] = source

    selected = {}
    selection_sources = {}
    unresolved_references: list[UnresolvedReference] = []
    for name in package_dirs(root, platform):
        runner = source_root / name / "run_test.sh"
        if not runner.is_file() or not runner.stat().st_mode & 0o111:
            continue
        for reference, status in shell_references(runner.read_text()):
            case = str(Path(name) / reference)
            if case not in packaged:
                unresolved_references.append({"id": case, "runner": str(runner.relative_to(root)), "selection": status})
                continue
            if selected.get(case) != "selected":
                selected[case] = status
            selection_sources.setdefault(case, []).append(str(runner.relative_to(root)))

    sources = {str(path.relative_to(source_root).with_suffix("")): path
               for path in source_root.rglob("*.c")}
    sources.update(packaged)
    cases: list[Case] = []
    for case, source in sorted(sources.items()):
        status = selected.get(case, "packaged_only" if case in packaged else "source_only")
        cases.append({"id": case, "source": str(source.relative_to(root)), "selection": status,
                      "selection_sources": sorted(set(selection_sources.get(case, []))),
                      "subtests": subtests(source.read_text()) if source.suffix == ".c" else []})
    return {"schema": 1, "platform": platform, "meaning": "source declarations and script selection, not execution",
            "selection_scope": "literal references in packaged top-level run_test.sh; indirect and dynamic commands are not resolved",
            "unresolved_makefiles": sorted(unresolved_makefiles),
            "unresolved_references": sorted(unresolved_references, key=lambda item: (item["runner"], item["id"])),
            "cases": cases}
