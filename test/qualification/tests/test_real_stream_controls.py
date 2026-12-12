import time
from dataclasses import replace
import unittest
from pathlib import Path

from qualcore.manifest import AssertionSpec, Selection, SubtestSpec
from qualcore.results import make_result_line
from qualcore.runner import BackendEvidence, load_selection, real_stream_controls


class RealStreamControlsTest(unittest.TestCase):
    def setUp(self):
        self.repo = Path(__file__).resolve().parents[3]

    def evidence_for(self, profile_name, stream_case_id=None):
        selection = profile_name if isinstance(profile_name, Selection) else load_selection(self.repo, profile_name)
        stream_cases = tuple(case for case in selection.cases
                             if stream_case_id is None or case.case_id == stream_case_id)
        run_id = "control-run"
        nonce = "control-nonce"
        sequence = 0
        lines = []
        now = int(time.time())

        def emit(case, kind, **fields):
            nonlocal sequence
            sequence += 1
            record = {
                "case_id": case.case_id,
                "sequence": sequence,
                "manifest_hash": selection.manifest_hash,
                "payload_hash": selection.payload_hash,
                "emitted_at": now,
                "kind": kind,
                **fields,
            }
            lines.append(make_result_line(run_id, nonce, record))

        for case in stream_cases:
            emit(case, "start")
            assertion_count = 0
            for subtest in case.expected_subtests:
                assertions = [{"id": assertion.assertion_id, "value": assertion.expected}
                              for assertion in subtest.assertions]
                assertion_count += len(assertions)
                emit(case, "subtest", subtest=subtest.subtest_id, status="pass", assertions=assertions)
            emit(case, "final", status="pass", subtests_completed=len(case.expected_subtests),
                 assertions_completed=assertion_count, artifacts=[])

        return selection, BackendEvidence(
            label="control-base",
            stream_run_id=run_id,
            nonce=nonce,
            execution_outcome="exit",
            exit_code=0,
            teardown_state="verified-empty",
            teardown_backend="linux-cgroup2",
            killed_descendant_pids=(),
            duration_seconds=0.0,
            ingestion_diagnostics=(),
            observed={},
            final_status="pass",
            stream_text="".join(lines),
            console_text="",
        )

    def test_ext4_ops_does_not_claim_missing_typed_live_mutations(self):
        template = load_selection(self.repo, "selfcheck").cases[0]
        case = replace(
            template,
            case_id="ext4.ops-copy-fault",
            expected_subtests=(
                SubtestSpec("setup-disk-identity", (AssertionSpec("serial", "text", "qual-lc06-adapter", "exact", ()),)),
                SubtestSpec("partial-write", (AssertionSpec("value", "integer", 4096, "exact", ()),)),
            ),
        )
        selection = Selection("ext4-ops", (case,), "ext4-manifest", "ext4-payload", ())
        selection, evidence = self.evidence_for(selection)
        controls = real_stream_controls(evidence, selection)
        self.assertNotIn("real-wrong-errno", controls)
        self.assertNotIn("real-wrong-bytes", controls)
        self.assertNotIn("real-wrong-permission", controls)

    def test_selfcheck_mutates_live_assertions_of_each_typed_contract(self):
        selection, evidence = self.evidence_for("selfcheck")
        controls = real_stream_controls(evidence, selection)
        for name in ("real-wrong-errno", "real-wrong-bytes", "real-wrong-permission"):
            with self.subTest(name=name):
                self.assertTrue(controls[name]["detected"], controls[name]["detail"])

    def test_pilot_fd_controls_epoll_readiness_transition(self):
        selection, evidence = self.evidence_for("pilot-fd", "fd.epoll")
        controls = real_stream_controls(evidence, selection)
        self.assertTrue(controls["real-epoll-readiness"]["detected"], controls["real-epoll-readiness"]["detail"])
        self.assertTrue(controls["real-missing-final"]["detected"], controls["real-missing-final"]["detail"])


if __name__ == "__main__":
    unittest.main()
