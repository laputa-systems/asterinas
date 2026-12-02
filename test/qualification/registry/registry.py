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
    source_kind: str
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
    unresolved_scripts: list[str]
    cases: list[Case]


def shell_references(text: str) -> list[tuple[str, str]]:
    functions = {}
    body = []
    current = None
    for line in text.splitlines():
        match = re.match(r"^\s*([A-Za-z_]\w*)\(\)\s*\{\s*$", line)
        if match and current is None:
            current = match.group(1)
            functions[current] = []
        elif line.strip() == "}" and current is not None:
            current = None
        elif current is None:
            body.append(line)
        else:
            functions[current].append(line)

    def visit(lines: list[str], inherited: bool, stack: set[str]) -> list[tuple[str, str]]:
        result = []
        depth = 0
        for line in lines:
            line = line.split("#", 1)[0]
            stripped = line.strip()
            if re.match(r"^(fi|esac|done)\b", stripped):
                depth = max(0, depth - 1)
            for match in REFERENCE.finditer(line):
                prefix = line[:match.start()].strip()
                assignments = re.fullmatch(r"(?:[A-Za-z_]\w*=[^\s]+\s*)*", prefix)
                conditional = inherited or depth > 0 or assignments is None
                result.append((match.group(1), "conditional" if conditional else "selected"))
            call = re.match(r"^([A-Za-z_]\w*)(?:\s|$)", stripped)
            if call and call.group(1) in functions and call.group(1) not in stack:
                name = call.group(1)
                result.extend(visit(functions[name], inherited or depth > 0, stack | {name}))
            if re.match(r"^(if|case|for|while|until)\b", stripped):
                depth += 1
        return result

    return visit(body, False, set())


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


def make_variables(directory: Path, platform: str) -> tuple[dict[str, list[str]], dict[str, list[str]]]:
    result = subprocess.run(
        ["make", "-rR", "-qp", f"HOST_PLATFORM={platform}", "TEST_PLATFORM=asterinas", "OUTPUT_DIR=/registry-output"],
        cwd=directory, text=True, capture_output=True, timeout=30, check=False,
    )
    if result.returncode not in (0, 1):
        raise ValueError(f"cannot inspect {directory}: {result.stderr.strip()}")
    values = {}
    rules = {}
    for line in result.stdout.splitlines():
        match = re.match(r"^(C_OBJS|ASM_OBJS|SCRIPTS|SUBDIRS)\s*:=\s*(.*)$", line)
        if match:
            values[match.group(1)] = match.group(2).split()
        rule = re.match(r"^(all|/registry-output/[^:]*):\s*(.*)$", line)
        if rule:
            rules[rule.group(1)] = rule.group(2).split("|", 1)[0].split()
    return values, rules


def build_registry(repo_root: Path, platform: str = "x86_64-linux") -> Registry:
    root = Path(repo_root).resolve()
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
        values, rules = make_variables(directory, platform)
        if not {"C_OBJS", "ASM_OBJS", "SCRIPTS"} <= values.keys():
            targets = [target for target in rules.get("all", [])
                       if target.startswith("/registry-output/") and rules.get(target)]
            if not targets:
                unresolved_makefiles.append(str((directory / "Makefile").relative_to(root)))
                continue
            for target in targets:
                case = target[len("/registry-output/"):]
                local = [Path(path) for path in rules[target] if Path(path).is_file()]
                packaged[case] = local[0] if len(local) == 1 else directory / "Makefile"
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
    unresolved_scripts = []
    scripts = []
    for name in package_dirs(root, platform):
        runner = source_root / name / "run_test.sh"
        if runner.is_file() and runner.stat().st_mode & 0o111:
            scripts.append((runner, Path(name), "selected"))
    visited_scripts = set()
    while scripts:
        runner, cwd, parent_status = scripts.pop(0)
        key = (runner, cwd, parent_status)
        if key in visited_scripts:
            continue
        visited_scripts.add(key)
        for reference, local_status in shell_references(runner.read_text()):
            status = "conditional" if "conditional" in (parent_status, local_status) else "selected"
            case = str(cwd / reference)
            if case not in packaged:
                unresolved_references.append({"id": case, "runner": str(runner.relative_to(root)), "selection": status})
                continue
            if selected.get(case) != "selected":
                selected[case] = status
            selection_sources.setdefault(case, []).append(str(runner.relative_to(root)))
            source = packaged[case]
            if source.suffix != ".sh":
                continue
            text = source.read_text()
            nested_cwd = cwd
            changes = re.findall(r'^\s*cd\s+([^\n]+)', text, re.M)
            if changes:
                if changes == ['"$test_dir"'] and 'test_dir=$(dirname "$0")' in text:
                    nested_cwd = Path(case).parent
                else:
                    match = re.fullmatch(r'\$\{([A-Za-z_]\w*)\}', changes[0]) if len(changes) == 1 else None
                    value = re.search(r'^' + re.escape(match.group(1)) + r'=(/test/[^\s]+)\s*$', text, re.M) if match else None
                    if value is None:
                        unresolved_scripts.append(str(source.relative_to(root)))
                        continue
                    nested_cwd = Path(value.group(1).removeprefix("/test/"))
            scripts.append((source, nested_cwd, status))

    sources = {str(path.relative_to(source_root).with_suffix("")): path
               for path in source_root.rglob("*.c")}
    sources.update(packaged)
    cases: list[Case] = []
    for case, source in sorted(sources.items()):
        status = selected.get(case, "packaged_only" if case in packaged else "source_only")
        cases.append({"id": case, "source": str(source.relative_to(root)),
                      "source_kind": "build_rule" if source.name == "Makefile" else "source", "selection": status,
                      "selection_sources": sorted(set(selection_sources.get(case, []))),
                      "subtests": subtests(source.read_text()) if source.suffix == ".c" else []})
    return {"schema": 1, "platform": platform, "meaning": "source declarations and script selection, not execution",
            "selection_scope": "literal calls and resolved shell functions; unsupported dynamic commands and working directories are not resolved",
            "unresolved_makefiles": sorted(unresolved_makefiles),
            "unresolved_scripts": sorted(set(unresolved_scripts)),
            "unresolved_references": sorted(unresolved_references, key=lambda item: (item["runner"], item["id"])),
            "cases": cases}
