import json
import re

MODULES = {"unix", "regex", "system", "fs", "process", "sqlite", "json", "time", "io", "env", "text", "bytes"}
LITERALS = {"true", "false", "null"}
UNPORTABLE = {
    "test.run_xsht_trace(": "needs the xsht trace tool",
    "test.run_xsh(": "needs xsht's run_xsh option forwarding",
    "test.mock(": "needs xsht host-call mocks",
    "test.calls(": "needs xsht host-call mocks",
    "test.linux_fake(": "needs xsht Linux fakes",
    "test.unix_fake(": "needs xsht Unix fakes",
    "test.timeout(": "needs the xsht case timeout",
    "ctx.core_dir": "needs the xsht source checkout",
    "ctx.file": "needs the xsht source checkout",
    ", env: {": "passes a child environment overlay through xsht",
}
TEST_HEAD = re.compile(r"^test (\w+)((?: \[[^\]]*\])?) \{(?: \|(\w+)\|)?\s*$")
DECL_HEAD = re.compile(r"^(?:export )?(?:proc|pure|stream) (\w+)")
TRIPLE = re.compile(r'r?"""[\s\S]*?"""')


def call_args(text, start):
    depth, i, args, cur, in_str = 0, start, [], start, False
    while i < len(text):
        c = text[i]
        if in_str:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c in "([{":
            depth += 1
        elif c in ")]}":
            if depth == 0:
                args.append(text[cur:i].strip())
                return args, i + 1
            depth -= 1
        elif c == "," and depth == 0:
            args.append(text[cur:i].strip())
            cur = i + 1
        i += 1
    raise ValueError("unbalanced call")


def literal_only(expr):
    stripped = re.sub(r'[bpr]?"(?:\\.|[^"\\])*"', '""', expr)
    stripped = re.sub(r"\b\d[\w.]*", "0", stripped)
    stripped = re.sub(r"\b\w+:", "", stripped)
    return all(name in MODULES or name in LITERALS for name in re.findall(r"(?<![.\w])([A-Za-z_]\w*)", stripped))


def port(body):
    reasons = []
    for marker, reason in UNPORTABLE.items():
        if marker in body:
            reasons.append(reason)
    strings = TRIPLE.findall(body)
    if any(re.search(r"\btest\.\w+\(", s) for s in strings):
        reasons.append("its child script calls xsht test functions the plain xsh child lacks")
    masked = TRIPLE.sub(lambda m: "\0" * len(m.group(0)), body)
    out, i = [], 0
    while True:
        j = masked.find("test.error_kind(", i)
        if j < 0:
            out.append(body[i:])
            break
        out.append(body[i:j])
        args, end = call_args(body, j + len("test.error_kind("))
        if len(args) != 2 or not literal_only(args[0]):
            reasons.append("asserts an error kind on a runtime value the plain xsh runner cannot inspect")
            out.append(body[j:end])
        else:
            out.append(f'qt.error_kind(ctx, {args[1]}, "let _ = " + {json.dumps(args[0])} + "?\\n")')
        i = end
    text = "".join(out)
    text = re.sub(r"(?m)^(\s*)test\.expect\(", r"\1qt.check(", text)
    for old, new in (("test.expect(", "qt.expect("), ("test.run_script(", "qt.run_script("),
                     ("test.temp_dir(", "qt.temp_dir("), ("test.temp_file(", "qt.temp_file("),
                     ("test.temp_path(", "qt.temp_path("), ("test.fail(", "qt.failed("),
                     ("test.skip(", "qt.skip(ctx, "), ("ctx.xsh_bin", "ctx.exe"), ("TestContext", "qt.Ctx")):
        text = text.replace(old, new)
    left = set(re.findall(r"\btest\.\w+", TRIPLE.sub("", text)))
    if left:
        reasons.append("uses another xsht test call: " + ",".join(sorted(left)))
    return text, sorted(set(reasons))


def blocks(lines):
    i = 0
    while i < len(lines):
        line = lines[i]
        if TEST_HEAD.match(line) or (DECL_HEAD.match(line) and line.rstrip().endswith("{")):
            j, in_triple = i + 1, False
            while in_triple or lines[j] != "}":
                if lines[j].count('"""') % 2:
                    in_triple = not in_triple
                j += 1
            yield lines[i:j + 1]
            i = j + 1
        else:
            yield [line]
            i += 1


def port_file(source):
    prelude, tests, dropped = [], [], {}
    for block in blocks(source.split("\n")):
        head = TEST_HEAD.match(block[0])
        if head:
            name, effects = head.group(1), head.group(2)
            body, reasons = port("\n".join(block[1:-1]))
            tests.append({"name": name, "header": f"proc {name}(ctx: qt.Ctx){effects} {{", "body": body, "reasons": reasons})
            continue
        text, reasons = port("\n".join(block))
        decl = DECL_HEAD.match(block[0])
        if reasons and decl:
            dropped[decl.group(1)] = reasons
        else:
            prelude.append(text)
    for t in tests:
        for helper, reasons in dropped.items():
            if re.search(rf"\b{helper}\(", t["body"]):
                t["reasons"] = sorted(set(t["reasons"] + [f"helper {helper}: {r}" for r in reasons]))
    ported = [t for t in tests if not t["reasons"]]
    text = ["use qt", ""] + prelude + [""]
    for t in ported:
        text += [t["header"], t["body"], "}", ""]
    text += ["cli main(name: Str, exe: Path, tmp: Path) {", "  let ctx = qt.Ctx(exe: exe, tmp: tmp, name: name)"]
    for k, t in enumerate(ported):
        text.append(("  if" if k == 0 else "  } else if") + f' name == "{t["name"]}" {{')
        text.append(f"    {t['name']}(ctx)")
    text += ["  } else {", '    fail f"unknown test {name}"', "  }", '  print f"PASS {name}"', "}", ""]
    return "\n".join(text), {t["name"]: t["reasons"] for t in tests}
