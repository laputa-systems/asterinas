import os
import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2] / "initramfs/src/conformance"
SCRATCH = Path(__file__).resolve().parents[3] / ".work/tmp"


def executable(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)


class CaptureTest(unittest.TestCase):
    def setUp(self):
        SCRATCH.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.report = self.root / "reports"
        self.env = dict(os.environ, CONFORMANCE_REPORT_DIR=str(self.report))

    def run_script(self, path: Path, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["/bin/sh", str(path), *args], env=self.env, text=True, capture_output=True)

    def wrapper(self, source: str, suite: str, replacements: tuple[tuple[str, str], ...] = ()) -> Path:
        path = self.root / suite / Path(source).name
        text = (ROOT / source).read_text()
        for old, new in replacements:
            self.assertIn(old, text)
            text = text.replace(old, new)
        executable(path, text)
        return path

    def test_ext4_suite_disks_follow_virtio_serials(self):
        block = self.root / "block"
        for name, attr, serial in (("vdd", "serial", "vrootfs"),
                                   ("vde", "device/serial", "vxfstest"),
                                   ("vdf", "serial", "vxfsscratch")):
            path = block / name / attr
            path.parent.mkdir(parents=True)
            path.write_text(serial + "\n")
        suite = self.root / "xfstests"
        executable(suite / "run_xfstests.sh",
                   '#!/bin/sh\nprintf "%s %s\n" "$XFSTESTS_TEST_DEV" "$XFSTESTS_SCRATCH_DEV"\n')
        runner = self.wrapper("run_conformance_test.sh", "opt",
                              (("sys=/sys/block", f"sys={shlex.quote(str(block))}"),
                               ("XFSTESTS_DIR=/opt/xfstests", f"XFSTESTS_DIR={shlex.quote(str(suite))}")))
        self.env.update(CONFORMANCE_TEST_SUITE="xfstests", XFSTESTS_FS_TYPE="ext4",
                        XFSTESTS_TEST_DEV="", XFSTESTS_SCRATCH_DEV="")
        result = self.run_script(runner)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/dev/vde /dev/vdf", result.stdout)
        (block / "vde/device/serial").unlink()
        result = self.run_script(runner)
        self.assertEqual(result.returncode, 5)
        self.assertIn("Missing block device with serial vxfstest", result.stderr)
        self.env["XFSTESTS_TEST_DEV"] = "/dev/vdg"
        result = self.run_script(runner)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/dev/vdg /dev/vdf", result.stdout)

    def test_kselftest_captures_exact_stream_and_preserves_failure(self):
        wrapper = self.wrapper("kselftest/run_kselftest.sh", "kselftest")
        (wrapper.parent / "kselftest-list.txt").write_text("group:case.sh\n")
        executable(wrapper.parent / "group/case.sh", "#!/bin/sh\nprintf 'TAP version 13\\n1..1\\nnot ok 1 - broken\\n'\nexit 1\n")
        (self.root / "work/kselftest").mkdir(parents=True)
        self.env.update(CONFORMANCE_TEST_SELECTOR="group:case.sh", CONFORMANCE_TEST_WORKDIR=str(self.root / "work"))
        run = self.run_script(wrapper)
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertEqual((self.report / "index.tsv").read_text(), "1\tgroup:case.sh\n")
        self.assertEqual((self.report / "1.tap").read_text(), "TAP version 13\n1..1\nnot ok 1 - broken\n")
        self.assertIn("not ok 1 - broken", run.stdout)
        self.assertNotEqual(self.run_script(wrapper).returncode, 0)

    def test_gvisor_requests_a_distinct_json_file(self):
        wrapper = self.wrapper("gvisor/run_gvisor_test.sh", "gvisor", (("ulimit -Hn 1048576 || exit 1", ":"), ("ulimit -Sn 1048576 || exit 1", ":")))
        executable(wrapper.parent / "tests/a_test", "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARG_LOG\"\nfor arg do case $arg in --gtest_output=json:*) printf '{}' > \"${arg#--gtest_output=json:}\" ;; esac; done\nexit 1\n")
        (self.root / "work").mkdir()
        self.env.update(CONFORMANCE_TEST_SELECTOR="a_test", CONFORMANCE_TEST_GVISOR_FILTER="Suite.One", CONFORMANCE_TEST_WORKDIR=str(self.root / "work"), ARG_LOG=str(self.root / "args"))
        run = self.run_script(wrapper)
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertEqual((self.report / "a_test.json").read_text(), "{}")
        self.assertIn("--gtest_filter=Suite.One", (self.root / "args").read_text())

    def test_ltp_captures_kirk_json(self):
        wrapper = self.wrapper("ltp/run_ltp_test.sh", "ltp")
        executable(wrapper.parent / "kirk", "#!/bin/sh\nwhile [ $# -gt 0 ]; do if [ \"$1\" = --json-report ]; then shift; printf '{\\n\"stats\": {\n\"failed\": 0,\n\"broken\": 0,\n\"warnings\": 0\n}\n}' > \"$1\"; fi; shift; done\n")
        (self.root / "work").mkdir()
        self.env.update(CONFORMANCE_TEST_WORKDIR=str(self.root / "work"), KIRK_VERBOSE="0")
        run = self.run_script(wrapper)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn('"stats"', (self.report / "result.json").read_text())

    def test_xfstests_capture_is_opt_in(self):
        suite = self.root / "xfstests"
        wrapper = self.wrapper("xfstests/run_xfstests.sh", "xfstests", (("__RUNTIME_PATH__", shlex.quote(os.environ["PATH"])), ("/opt/xfstests", str(suite))))
        (suite / "ext2/config").mkdir(parents=True)
        (suite / "ext2/config/xfstests.config").write_text("")
        (suite / "ext2/prepare.sh").write_text("")
        executable(suite / "check", "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARG_LOG\"\n[ -z \"${RESULT_BASE:-}\" ] || printf '<testsuite/>' > \"$RESULT_BASE/result.xml\"\nexit 7\n")
        self.env["ARG_LOG"] = str(self.root / "args")
        run = self.run_script(wrapper, "generic/001")
        self.assertEqual(run.returncode, 7, run.stderr)
        self.assertEqual((self.root / "args").read_text().splitlines(), ["-R", "xunit-quiet", "generic/001"])
        self.assertTrue((self.report / "result.xml").exists())
        del self.env["CONFORMANCE_REPORT_DIR"]
        run = self.run_script(wrapper, "generic/001")
        self.assertEqual(run.returncode, 7, run.stderr)
        self.assertEqual((self.root / "args").read_text().splitlines(), ["generic/001"])

    def test_pjdfstest_captures_per_case_raw_tap(self):
        suite = self.root / "pjdfstest"
        executable(self.root / "bin/id", "#!/bin/sh\nprintf '0\\n'\n")
        runtime_path = shlex.quote(f"{self.root / 'bin'}:{os.environ['PATH']}")
        wrapper = self.wrapper("pjdfstest/run_pjdfstest_test.sh", "pjdfstest", (("__RUNTIME_PATH__", runtime_path),))
        helper = (ROOT / "pjdfstest/capture-tap.sh").read_text()
        executable(suite / "capture-tap.sh", helper)
        executable(suite / "pjdfstest", "#!/bin/sh\nexit 0\n")
        (suite / "tests").mkdir()
        (self.root / "work/pjdfstest").mkdir(parents=True)
        (suite / "tests/conf").write_text(f'fs=ext2\nPJDFSTEST_WORKDIR="{self.root / "work"}"\n')
        executable(suite / "tests/chmod/00.t", "#!/bin/sh\nprintf '1..1\\nok 1 - hello\\n'\n")
        (suite / "runlists").mkdir()
        (suite / "runlists/ext2.list").write_text("chmod/00.t\n")
        run = self.run_script(wrapper)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual((self.report / "chmod/00.t.tap").read_text(), "1..1\nok 1 - hello\n")
        executable(suite / "tests/chmod/00.t", "#!/bin/sh\nprintf '1..1\\nnot ok 1 - broken\\n'\nexit 1\n")
        failed_report = self.root / "failed-reports"
        self.env["CONFORMANCE_REPORT_DIR"] = str(failed_report)
        failed = self.run_script(wrapper)
        self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
        self.assertEqual((failed_report / "chmod/00.t.tap").read_text(), "1..1\nnot ok 1 - broken\n")


if __name__ == "__main__":
    unittest.main()
