import unittest

from qualcore.tap import parse_tap_report


class TapReportTests(unittest.TestCase):
    def test_pjdfstest_number_is_stable_when_failure_adds_description(self):
        passed = parse_tap_report(b"1..1\nok 1\n", expected_numbers={(1,)})
        failed = parse_tap_report(b"1..1\nnot ok 1 - tried mkdir, expected 0, got EIO\n", expected_numbers={(1,)})
        self.assertEqual(passed.diagnostics, [])
        self.assertEqual(failed.diagnostics, [])
        self.assertEqual(passed.numbered_cases[(1,)].outcome, 'passed')
        self.assertEqual(failed.numbered_cases[(1,)].outcome, 'failed')
        self.assertIn('tried mkdir', failed.numbered_cases[(1,)].name)

    def test_kselftest_explicit_xfail_and_xpass_directives(self):
        report = parse_tap_report(b"TAP version 13\n1..3\nok 1 # XFAIL expected failure\nok 2 # XPASS unexpected success\nnot ok 3 # error bad input\n")
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.numbered_cases[(1,)].outcome, 'xfail')
        self.assertEqual(report.numbered_cases[(2,)].outcome, 'xpass')
        self.assertEqual(report.numbered_cases[(3,)].outcome, 'error')
        self.assertEqual(report.failures, 2)

    def test_directive_suffixes_and_duplicate_expected_ids(self):
        report = parse_tap_report(b"1..1\nok 1 # SKIP: unavailable\n", expected_numbers=[(1,), (1,)])
        self.assertTrue(report.all_skipped)
        self.assertEqual(report.numbered_cases[(1,)].reason, 'unavailable')
        self.assertTrue(any('duplicate-expected' in message for message in report.diagnostics))
        unknown = parse_tap_report(b"1..1\nok 1 example # ERRORRATE metric\n")
        self.assertEqual(unknown.diagnostics, [])
        self.assertEqual(unknown.cases[('example',)].outcome, 'passed')

    def test_tap_trailing_plan_implicit_numbers_and_directives(self):
        report = parse_tap_report(b'''TAP version 13
ok - pass
not ok 2 - known # TODO later
ok - fixed # TODO repaired
ok 4 - unavailable # SKIP dependency
1..4
''')
        self.assertEqual(report.diagnostics, [])
        self.assertEqual((report.tests, report.skipped, report.failures), (4, 1, 1))
        self.assertEqual({key: case.outcome for key, case in report.cases.items()}, {
            ('pass',): 'passed', ('known',): 'xfail', ('fixed',): 'xpass', ('unavailable',): 'skipped',
        })
        self.assertEqual(report.cases[('known',)].reason, 'later')

    def test_ktap_nested_names_and_kernel_noise(self):
        report = parse_tap_report(b'''KTAP version 1
1..2
  KTAP version 1
  1..2
  ok 1 one
  not ok 2 two # TIMEOUT 30s
not ok 1 first
[  1.234] unrelated kernel message
  KTAP version 1
  1..1
  ok 1 one # SKIP prerequisite
ok 2 second
''')
        self.assertEqual(report.diagnostics, [])
        self.assertEqual((report.tests, report.skipped, report.failures), (3, 1, 1))
        self.assertEqual(report.cases[('first', 'two')].outcome, 'timeout')
        self.assertEqual(report.cases[('second', 'one')].outcome, 'skipped')
        self.assertEqual(report.cases[('first',)].outcome, 'failed')

    def test_tap_subtest_yaml_and_unnamed_result(self):
        report = parse_tap_report(b'''TAP version 13
1..2
# Subtest: child
    1..1
    not ok 1 - nested
      ---
      message: "ok 99 is not a test"
      ...
not ok 1 - child
ok 2
''')
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.cases[('child', 'nested')].outcome, 'failed')
        self.assertEqual(report.cases[('#2',)].number, 2)

    def test_nested_tap_subtests_can_start_with_another_header(self):
        report = parse_tap_report(b"TAP version 13\n1..1\n# Subtest: outer\n    # Subtest: inner\n        1..1\n        ok 1 leaf\n    ok 1 inner\n    1..1\nok 1 outer\n")
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.cases[('outer', 'inner', 'leaf')].outcome, 'passed')

    def test_kernel_log_noise_and_parent_only_failures(self):
        report = parse_tap_report(b"TAP version 13\n1..1\n[ 1.0] kernel notice\n  KTAP version 1\n  1..1\n  ok 1 child\nnot ok 1 parent # ERROR failed cleanup\n")
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.failures, 1)
        self.assertEqual(report.parent_failures, 1)
        self.assertEqual(report.cases[('parent',)].outcome, 'error')

    def test_bailout_inside_subtest_stops_the_report(self):
        report = parse_tap_report(b"KTAP version 1\n1..2\nok 1 done\n  KTAP version 1\n  1..2\n  ok 1 child\n  Bail out! unsafe\nok 2 ignored\n")
        self.assertEqual(report.bailout, 'unsafe')
        self.assertEqual(report.cases[('done',)].outcome, 'passed')
        self.assertEqual(report.cases[('#2',)].outcome, 'not_run')
        self.assertEqual(report.cases[('#2', 'child')].outcome, 'passed')
        self.assertIn('tap-bailout: unsafe', report.diagnostics)

    def test_unindented_kernel_noise_does_not_close_a_subtest(self):
        report = parse_tap_report(b"KTAP version 1\n1..1\n  KTAP version 1\n  1..2\n  ok 1 first\n[ 1.0] unrelated kernel log\n  ok 2 second\nok 1 parent\n")
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.tests, 2)

    def test_expected_failure_on_a_parent_does_not_turn_children_into_hard_failures(self):
        report = parse_tap_report(b"1..1\n# Subtest: expected\n  1..1\n  not ok 1 child\nnot ok 1 expected # TODO future\n")
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.cases[('expected',)].outcome, 'xfail')
        self.assertEqual(report.cases[('expected', 'child')].outcome, 'failed')
        self.assertEqual(report.failures, 0)

    def test_named_subtest_is_preserved_when_bailout_interrupts_it(self):
        report = parse_tap_report(b"1..1\n# Subtest: pending\n  1..2\n  ok 1 child\n  Bail out! fatal\n")
        self.assertEqual(report.cases[('pending',)].outcome, 'not_run')
        self.assertEqual(report.cases[('pending', 'child')].outcome, 'passed')
        self.assertEqual(report.bailout, 'fatal')

    def test_unexpected_success_inside_todo_parent_remains_visible(self):
        report = parse_tap_report(b"1..1\n# Subtest: future\n  1..1\n  ok 1 fixed # TODO expected\nnot ok 1 future # TODO expected\n")
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.failures, 1)
        self.assertEqual(report.cases[('future', 'fixed')].outcome, 'xpass')

    def test_skipped_parent_cannot_hide_executed_child(self):
        report = parse_tap_report(b"1..1\n# Subtest: parent\n  1..1\n  ok 1 child\nok 1 parent # SKIP unavailable\n")
        self.assertTrue(any('contradiction' in message for message in report.diagnostics))

    def test_missing_duplicate_and_unexpected_selected_cases(self):
        expected = {('one',), ('missing',)}
        report = parse_tap_report(b'TAP version 13\n1..2\nok 1 one\nok 2 extra\n', expected=expected)
        self.assertTrue(any('missing-tap-case' in message for message in report.diagnostics))
        self.assertTrue(any('unexpected-tap-case' in message for message in report.diagnostics))
        duplicate = parse_tap_report(b'1..2\nok 1 same\nok 1 other\n')
        self.assertTrue(any('expected test 2' in message for message in duplicate.diagnostics))
        repeated_names = parse_tap_report(b'1..2\nnot ok 1 same\nnot ok 2 same\n')
        self.assertEqual(repeated_names.diagnostics, [])
        self.assertEqual(len(repeated_names.numbered_cases), 2)
        ambiguous = parse_tap_report(b'1..2\nnot ok 1 same\nnot ok 2 same\n', expected={('same',)})
        self.assertTrue(any('ambiguous-tap-case' in message for message in ambiguous.diagnostics))

    def test_repeated_subtest_names_preserve_numbered_paths(self):
        data = b"KTAP version 1\n1..2\n  KTAP version 1\n  1..1\n  ok 1 leaf\nok 1 suite\n  KTAP version 1\n  1..1\n  not ok 1 leaf\nnot ok 2 suite\n"
        report = parse_tap_report(data, expected_numbers={(1, 1), (2, 1)})
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.numbered_cases[(1, 1)].outcome, 'passed')
        self.assertEqual(report.numbered_cases[(2, 1)].outcome, 'failed')
        named = parse_tap_report(data, expected={('suite', 'leaf')})
        self.assertTrue(any('ambiguous-tap-case' in message for message in named.diagnostics))

    def test_invalid_plan_and_child_numbering_fail_closed(self):
        samples = [b'1..2\nok 1 one\n', b'1..2\nok 1 one\nok 1 two\n',
                   b'1..1\nok 2 bad\n', b'ok 1 one\n1..2\nok 2 two\n',
                   b'KTAP version 1\n1..1\n  KTAP version 1\n  1..2\n  ok 2 missing\nok 1 parent\n',
                   b'1..1\nok 1 one\n1..1\n', b'ok 1 no-plan\n',
                   b'KTAP version 1\n1..1\n2..4\nok 1 one\n',
                   b'1..1 # SKIP impossible\nok 1 one\n']
        for sample in samples:
            with self.subTest(sample=sample):
                self.assertTrue(parse_tap_report(sample).diagnostics)

    def test_unicode_separator_does_not_create_a_phantom_test_line(self):
        data = "1..1\nok 1 description\u0085not ok 2 phantom\n".encode()
        report = parse_tap_report(data)
        self.assertEqual(report.diagnostics, [])
        self.assertEqual(report.tests, 1)
        self.assertEqual(report.numbered_cases[(1,)].name, "description\u0085not ok 2 phantom")

    def test_zero_execution_and_all_skipped_are_distinct_controls(self):
        zero = parse_tap_report(b'TAP version 13\n1..0\n')
        self.assertTrue(zero.zero_execution)
        self.assertIn('zero-tap-tests', zero.diagnostics)
        all_skip = parse_tap_report(b'1..2\nok 1 a # SKIP a\nnot ok 2 b # skip b\n')
        self.assertTrue(all_skip.all_skipped)
        self.assertIn('all-tap-tests-skipped', all_skip.diagnostics)
        skip_plan = parse_tap_report(b'1..0 # SKIP unavailable\n')
        self.assertTrue(skip_plan.zero_execution)
        self.assertTrue(skip_plan.all_skipped)

    def test_all_skipped_nested_tests_ignore_passing_parent_summary(self):
        report = parse_tap_report(b"KTAP version 1\n1..1\n  KTAP version 1\n  1..2\n  ok 1 a # SKIP unavailable\n  ok 2 b # SKIP unavailable\nok 1 suite\n")
        self.assertTrue(report.all_skipped)
        self.assertEqual((report.tests, report.skipped), (2, 2))
        self.assertIn('all-tap-tests-skipped', report.diagnostics)

    def test_ktap_requires_numbers_and_allows_nested_unnamed_headers_only_when_announced(self):
        self.assertTrue(parse_tap_report(b"KTAP version 1\n1..1\nok missing number\n").diagnostics)
        self.assertTrue(parse_tap_report(b"1..1\n  1..1\n  ok 1 child\nok 1 parent\n").diagnostics)

    def test_bailout_is_reported_and_never_a_pass(self):
        report = parse_tap_report(b'1..2\nok 1 done\nBail out! unavailable\n')
        self.assertEqual(report.bailout, 'unavailable')
        self.assertIn('tap-bailout: unavailable', report.diagnostics)
        self.assertEqual(report.cases[('done',)].outcome, 'passed')

    def test_failed_child_cannot_have_a_passing_parent(self):
        report = parse_tap_report(b'KTAP version 1\n1..1\n  KTAP version 1\n  1..1\n  not ok 1 broken\nok 1 parent\n')
        self.assertTrue(any('contradiction' in message for message in report.diagnostics))


if __name__ == '__main__':
    unittest.main()
