import re
from collections import Counter
from collections.abc import Collection
from dataclasses import dataclass, field


@dataclass(frozen=True)
class TapCase:
    """One observed result; an interrupted parent has outcome `not_run` and ok=None."""

    number: int
    name: str
    outcome: str
    reason: str = ''
    children: tuple['TapCase', ...] = ()
    identifier: str = ''
    ok: bool | None = None
    directive: str | None = None


@dataclass
class TapReport:
    """Counts cover leaves; failures also includes failing parents without failing descendants."""

    tests: int = 0
    skipped: int = 0
    failures: int = 0
    cases: dict[tuple[str, ...], TapCase] = field(default_factory=dict)
    numbered_cases: dict[tuple[int, ...], TapCase] = field(default_factory=dict)
    diagnostics: list[str] = field(default_factory=list)
    bailout: str | None = None
    skipped_plan: bool = False
    parent_failures: int = 0

    @property
    def zero_execution(self) -> bool:
        return self.tests == 0

    @property
    def all_skipped(self) -> bool:
        return self.skipped_plan or (self.tests > 0 and self.skipped == self.tests)


@dataclass
class _Frame:
    indent: int
    version: str | None = None
    plan: int | None = None
    skipped_plan: bool = False
    plan_at_end: bool = False
    cases: list[TapCase] = field(default_factory=list)
    names: set[str] = field(default_factory=set)
    announced: str | None = None
    child: '_Frame | None' = None


_VERSION = re.compile(r'^(KTAP version 1|TAP version (?:13|14))$')
_PLAN = re.compile(r'^1\.\.(\d+)(?:\s*#\s*(.*))?\s*$')
_POINT = re.compile(r'^(not ok|ok)(?=$|\s)(?:\s+(\d+)(?=$|\s))?(?:\s+(.*))?$')
_DIRECTIVE = re.compile(r'^(SKIP\S*|TODO\S*|XFAIL|XPASS|TIMEOUT|ERROR)(?:\s+(.*))?$', re.IGNORECASE)
_SUBTEST = re.compile(r'^#\s*Subtest:\s*(.*?)\s*$', re.IGNORECASE)


def _finish(frame: _Frame) -> None:
    if frame.announced is not None or frame.child is not None:
        raise ValueError('missing parent result for subtest')
    if frame.plan is None:
        raise ValueError('missing plan')
    if frame.plan != len(frame.cases):
        raise ValueError(f'plan expects {frame.plan} tests, observed {len(frame.cases)}')


def _case(frame: _Frame, match: re.Match[str]) -> None:
    if frame.plan_at_end:
        raise ValueError('test after trailing plan')
    if frame.version == 'KTAP version 1' and match.group(2) is None:
        raise ValueError('KTAP test is missing a number')
    number = int(match.group(2)) if match.group(2) else len(frame.cases) + 1
    if number != len(frame.cases) + 1:
        raise ValueError(f'expected test {len(frame.cases) + 1}, got {number}')
    text = (match.group(3) or '').strip()
    name, separator, diagnostic = text.partition('#')
    name = name.strip()
    if name.startswith('- '):
        name = name[2:].strip()
    elif name == '-':
        name = ''
    identifier = name or f'#{number}'
    if identifier in frame.names:
        identifier = f'#{number}'
    directive = _DIRECTIVE.fullmatch(diagnostic.strip()) if separator else None
    kind = directive.group(1).upper() if directive else ''
    if kind.startswith('SKIP'):
        kind = 'SKIP'
    elif kind.startswith('TODO'):
        kind = 'TODO'
    reason = (directive.group(2) or '').strip() if directive else diagnostic.strip()
    passed = match.group(1) == 'ok'
    if kind == 'SKIP':
        outcome = 'skipped'
    elif kind == 'TODO':
        outcome = 'xpass' if passed else 'xfail'
    elif kind == 'XFAIL':
        outcome = 'xfail'
    elif kind == 'XPASS':
        outcome = 'xpass'
    elif kind in {'TIMEOUT', 'ERROR'}:
        if passed:
            raise ValueError(f'{kind} on a passing test')
        outcome = kind.lower()
    else:
        outcome = 'passed' if passed else 'failed'
    children: tuple[TapCase, ...] = ()
    if frame.child is not None:
        child = frame.child
        if frame.announced is not None and frame.announced != name:
            raise ValueError('subtest name does not match parent result')
        if not name:
            raise ValueError('subtest parent has no name')
        children = tuple(child.cases)
        if not children and not (child.skipped_plan and outcome == 'skipped'):
            raise ValueError('empty subtest without skipped parent')
        if outcome in {'passed', 'xpass'} and any(_actual_failure(item) for item in children):
            raise ValueError('contradiction: passing parent has a failed child')
        if outcome == 'skipped' and any(not _all_skipped(item) for item in children):
            raise ValueError('contradiction: skipped parent has an executed child')
        frame.child = None
        frame.announced = None
    elif frame.announced is not None:
        raise ValueError('subtest has no child report')
    frame.names.add(identifier)
    frame.cases.append(TapCase(number, name, outcome, reason, children, identifier, passed, kind or None))


def _all_skipped(case: TapCase) -> bool:
    return case.outcome == 'skipped' or bool(case.children) and all(_all_skipped(child) for child in case.children)


def _actual_failure(case: TapCase) -> bool:
    if case.outcome in {'xfail', 'skipped'}:
        return False
    return case.outcome in {'failed', 'timeout', 'error'} or any(_actual_failure(child) for child in case.children)


def _report(nodes: list[TapCase], diagnostics: list[str], bailout: str | None, skipped_plan: bool,
            expected: Collection[tuple[str, ...]] | None, expected_numbers: Collection[tuple[int, ...]] | None) -> TapReport:
    report = TapReport(diagnostics=diagnostics, bailout=bailout, skipped_plan=skipped_plan)
    leaves: dict[tuple[str, ...], TapCase] = {}
    numbered_leaves: dict[tuple[int, ...], TapCase] = {}
    ambiguous: set[tuple[str, ...]] = set()

    def visit(case: TapCase, parent: tuple[str, ...], numbers: tuple[int, ...], expected_failure: bool = False) -> bool:
        path = parent + (case.identifier or case.name or f'#{case.number}',)
        number_path = numbers + (case.number,)
        report.cases[path] = case
        report.numbered_cases[number_path] = case
        failed = case.outcome == 'xpass' or (not expected_failure and case.outcome in {'failed', 'timeout', 'error'})
        if case.children:
            if failed:
                report.parent_failures += 1
            child_failed = False
            names = Counter(child.name for child in case.children if child.name)
            ambiguous.update(path + (name,) for name, count in names.items() if count > 1)
            for child in case.children:
                child_failed |= visit(child, path, number_path, expected_failure or case.outcome == 'xfail')
            if failed and not child_failed:
                report.failures += 1
            return failed or child_failed
        leaves[path] = case
        numbered_leaves[number_path] = case
        report.failures += int(failed)
        return failed

    names = Counter(node.name for node in nodes if node.name)
    ambiguous.update((name,) for name, count in names.items() if count > 1)
    for node in nodes:
        visit(node, (), ())
    report.tests = len(leaves)
    report.skipped = sum(case.outcome == 'skipped' for case in leaves.values())
    if report.zero_execution:
        report.diagnostics.append('zero-tap-tests')
    if report.all_skipped:
        report.diagnostics.append('all-tap-tests-skipped')
    if expected is not None:
        wanted = set(expected)
        if len(wanted) != len(expected):
            report.diagnostics.append('duplicate-expected-tap-case')
        prefixes = {item[:length] for item in wanted for length in range(1, len(item) + 1)}
        for path in sorted(ambiguous & prefixes):
            report.diagnostics.append(f'ambiguous-tap-case: {path!r}')
        for path in sorted(wanted - leaves.keys()):
            report.diagnostics.append(f'missing-tap-case: {path!r}')
        for path in sorted(leaves.keys() - wanted):
            report.diagnostics.append(f'unexpected-tap-case: {path!r}')
    if expected_numbers is not None:
        wanted_numbers = set(expected_numbers)
        if len(wanted_numbers) != len(expected_numbers):
            report.diagnostics.append('duplicate-expected-tap-number')
        for path in sorted(wanted_numbers - numbered_leaves.keys()):
            report.diagnostics.append(f'missing-tap-number: {path!r}')
        for path in sorted(numbered_leaves.keys() - wanted_numbers):
            report.diagnostics.append(f'unexpected-tap-number: {path!r}')
    return report


def parse_tap_report(data: bytes, *, expected: Collection[tuple[str, ...]] | None = None,
                     expected_numbers: Collection[tuple[int, ...]] | None = None) -> TapReport:
    """Parse one native report and compare any expected leaf paths with observed leaves.

    Name paths use `#N` for unnamed or repeated sibling descriptions. Number paths
    remain stable when a producer changes a description on failure. Diagnostics
    always invalidate completeness, including bailout, zero tests and all skips.
    """
    root = _Frame(0)
    stack = [root]
    bailout: str | None = None
    diagnostics: list[str] = []
    yaml_indent: int | None = None
    try:
        text = data.decode('utf-8')
        for line_number, line in enumerate(text.split('\n'), 1):
            indent = len(line) - len(line.lstrip(' '))
            content = line[indent:].rstrip()
            if yaml_indent is not None:
                if content == '...' and indent == yaml_indent:
                    yaml_indent = None
                continue
            if not content:
                continue
            if content.startswith('Bail out!'):
                bailout = content[len('Bail out!'):].strip()
                diagnostics.append(f'tap-bailout: {bailout}')
                break
            frame = stack[-1]
            if content == '---' and indent > frame.indent and frame.cases:
                yaml_indent = indent
                continue
            version = _VERSION.fullmatch(content)
            plan = _PLAN.fullmatch(content)
            point = _POINT.fullmatch(content)
            subtest = _SUBTEST.fullmatch(content)
            if not (version or plan or point or subtest):
                if content.startswith(('TAP version ', 'KTAP version ')):
                    raise ValueError('unsupported version')
                if re.match(r'^(?:\d+\.\.|(?:not\s+)?ok(?:\s|$)|(?:K?TAP)\s+version\b)', content):
                    raise ValueError(f'malformed protocol line {line_number}')
                continue
            while indent < stack[-1].indent:
                _finish(stack[-1])
                child = stack.pop()
                parent = stack[-1]
                if parent.child is not None:
                    raise ValueError('missing parent result between subtests')
                parent.child = child
            frame = stack[-1]
            if indent > frame.indent and (version or (frame.announced is not None and (plan or point or subtest))):
                if frame.child is not None:
                    raise ValueError('missing parent result between subtests')
                if len(stack) >= 128:
                    raise ValueError('subtest nesting exceeds limit')
                frame = _Frame(indent)
                stack.append(frame)
            elif indent != frame.indent and (version or plan or point):
                raise ValueError('invalid subtest indentation')
            if version:
                if frame.version is not None or frame.plan is not None or frame.cases:
                    raise ValueError('misplaced or duplicate version')
                frame.version = content
            elif plan:
                if frame.plan is not None or frame.child is not None or frame.announced is not None:
                    raise ValueError('misplaced or duplicate plan')
                frame.plan = int(plan.group(1))
                frame.plan_at_end = bool(frame.cases)
                suffix = (plan.group(2) or '').strip()
                skip = suffix.upper().startswith('SKIP')
                if skip and frame.plan != 0:
                    raise ValueError('nonempty plan cannot be skipped')
                frame.skipped_plan = skip
            elif point:
                _case(frame, point)
            elif subtest:
                if indent != frame.indent or frame.child is not None or frame.announced is not None or not subtest.group(1):
                    raise ValueError('invalid subtest header')
                frame.announced = subtest.group(1)
        if bailout is None:
            if yaml_indent is not None:
                raise ValueError('unterminated YAML diagnostic')
            if len(stack) != 1:
                raise ValueError('missing parent result for subtest')
            _finish(root)
    except (UnicodeDecodeError, ValueError) as error:
        diagnostics.append(f'malformed-tap-report: {error}')
    if bailout is not None or diagnostics:
        def retain_partial(parent: _Frame, child: _Frame) -> None:
            if not child.cases:
                return
            number = len(parent.cases) + 1
            name = parent.announced or ''
            identifier = name if name and name not in parent.names else f'#{number}'
            parent.names.add(identifier)
            parent.cases.append(TapCase(number, name, 'not_run', children=tuple(child.cases), identifier=identifier))

        for index in range(len(stack) - 1, -1, -1):
            frame = stack[index]
            if frame.child is not None:
                retain_partial(frame, frame.child)
            if index:
                retain_partial(stack[index - 1], frame)
    return _report(root.cases, diagnostics, bailout, root.skipped_plan, expected, expected_numbers)
