# SPDX-License-Identifier: MPL-2.0
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

from qualcore import bench, runner
from qualcore.evidence import EvidenceBundle
from qualcore.linux_cgroup import RunCgroup
from qualcore.qemu import QemuExecution, qemu_command
from qualcore.results import make_result_line
from qualcore.supervisor import SupervisedResult
from qualcore.util import sha256_bytes


class BenchTest(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[3]
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        (self.repo / "test").symlink_to(root / "test")
        self.case = runner.load_selection(root, "perf-xsh").cases[0]
        cache = self.repo / bench.lock.CACHE_DIR
        cache.mkdir(parents=True)
        artifacts = {}
        for name in bench.FILES.values():
            (cache / name).write_bytes(name.encode())
            artifacts[name] = sha256_bytes(name.encode())
        config = root / bench.Q / "linux/config"
        self.record = {"source": {"config_sha256": sha256_bytes(config.read_bytes())}, "artifacts": artifacts}
        self.calls = []
        self.fault = None
        for module, name, value in [
            (bench, "quiet", None), (bench, "source", self.record["source"]),
            (runner, "assert_backend_snapshot", None),
            (runner, "reference_kernel_config", config.read_text() + "\nCONFIG_PROC_FS=y\n"),
            (bench, "reference_kernel_config", config.read_text() + "\nCONFIG_PROC_FS=y\n"),
        ]:
            self.enterContext(patch.object(module, name, return_value=value))
        self.enterContext(patch.object(runner, "run_qemu", side_effect=self.vm))

    def vm(self, **args):
        label = args["label"]
        self.calls.append((label, args["deadline"]))
        folder = args["work_dir"] / label
        folder.mkdir()
        log = folder / "qual.log"
        console = folder / "console.log"
        console.touch()
        result = SupervisedResult((), 0, "exit", b"", b"", 0, 0, False, "verified-empty", "linux-cgroup2", 7)
        if self.fault != "cpu" or args["kernel_kind"] != "asterinas":
            result.usage = {"vm-cpu-us": 200, "vm-memory-peak-bytes": None}
        records = [{"kind": "start"}]
        for subtest in self.case.expected_subtests:
            records.append({"kind": "subtest", "status": "pass", "subtest": subtest.subtest_id,
                            "assertions": [{"id": "value", "value": len(self.calls)}]})
        records.append({"kind": "final", "status": "pass", "subtests_completed": 12,
                        "assertions_completed": 12, "artifacts": []})
        fault = self.fault if args["kernel_kind"] == "asterinas" else None
        if fault == "partial":
            records.pop()
        if fault == "timeout":
            result.outcome = "timeout"
        if fault == "leak":
            result.killed_descendant_pids.append(42)
        if fault == "cleanup":
            result.teardown_state = "unknown"
        if fault == "zero":
            records[1]["assertions"][0]["value"] = 0
        lines = []
        for seq, record in enumerate(records, 1):
            record.update(case_id=self.case.case_id, sequence=seq, manifest_hash=args["manifest_hash"],
                          payload_hash=args["payload_hash"], emitted_at=int(time.time()))
            lines.append(make_result_line(args["run_id"], "wrong" if fault == "nonce" else args["nonce"], record))
        log.write_text("".join(lines) if fault != "overflow" else "x" * (self.case.budget_bytes + 1))
        return QemuExecution(label, (), result, log, console, 7 if self.fault == "slow" else 5)

    def pairs(self):
        bundle = EvidenceBundle.create(self.repo / "results")
        report = bench.run_pairs(self.repo, bundle, self.record, 10)
        bundle.publish_report(report)
        return report

    def test_order_calibration_tail_and_shared_inputs(self):
        report = self.pairs()
        self.assertEqual(report["summary"]["linux"]["vm-cpu-us"]["median"], 200)
        self.assertNotIn("vm-memory-peak-bytes", report["summary"]["asterinas"])
        self.assertEqual(len(self.calls), 21)
        self.assertEqual(self.calls[:5], [("calibration", 60), ("000-linux", 60), ("000-asterinas", 60),
                                         ("001-asterinas", 60), ("001-linux", 60)])
        self.assertEqual(report["summary"]["linux"]["startup-first-ns"],
                         {"min": 2, "median": 11.5, "p90": 18, "max": 21})
        for kind in ("linux", "asterinas"):
            command = qemu_command(Path("qemu"), Path(kind), Path("archive"), Path("log"),
                                   "id", "nonce", "hash", "payload", case_id="perf.xsh", kernel_kind=kind)
            self.assertEqual(command[1:11], ("-accel", "kvm", "-machine", "q35", "-cpu", "host", "-smp", "2", "-m", "1024"))
            self.assertIn("-nic", command)

    def test_prepare_without_vm_access(self):
        xsh = self.repo / "xsh"
        xsh.write_bytes(b"test")
        self.enterContext(patch.object(bench, "sha256_bytes", return_value=self.case.payload["xsh_sha256"]))
        prepare = self.enterContext(patch.object(bench, "prepare"))
        delegated = self.enterContext(patch.object(bench, "delegated_cgroup"))
        self.enterContext(patch.object(bench.os, "access", return_value=False))
        self.assertEqual(bench.bench(self.repo, xsh, 10, True), 0)
        prepare.assert_called_once()
        delegated.assert_not_called()

    def test_cgroup_usage(self):
        group = RunCgroup(self.repo, "/")
        (self.repo / "cpu.stat").write_text("user_usec 7\nusage_usec 11\nsystem_usec 4\n")
        self.assertEqual(group.usage(), {"vm-cpu-us": 11, "vm-memory-peak-bytes": None})
        (self.repo / "memory.peak").write_text("12345\n")
        self.assertEqual(group.usage()["vm-memory-peak-bytes"], 12345)
        (self.repo / "cpu.stat").write_text("usage_usec 0\n")
        with self.assertRaises(ValueError):
            group.usage()

    def test_incomplete_pair_never_ranked(self):
        for fault in ("cpu", "nonce", "partial", "overflow", "timeout", "leak", "cleanup", "zero"):
            with self.subTest(fault=fault):
                self.fault = fault
                self.calls.clear()
                with self.assertRaises((ValueError, runner.RunFailure)):
                    self.pairs()
                self.assertEqual(len(self.calls), 3)

    def test_calibration_cannot_extend_deadline(self):
        self.fault = "slow"
        with self.assertRaisesRegex(ValueError, "frozen deadline"):
            self.pairs()
        self.assertEqual(self.calls, [("calibration", 60)])

    def test_drift_prevents_launch(self):
        (self.repo / bench.lock.CACHE_DIR / "xsh.cpio").write_bytes(b"stale")
        with self.assertRaisesRegex(ValueError, "input drift"):
            self.pairs()
        self.assertFalse(self.calls)
