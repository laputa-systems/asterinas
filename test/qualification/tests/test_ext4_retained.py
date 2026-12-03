import unittest

from qualcore.ext_image import retained_directory_failures


def stat(inode: int, kind: str, mode: str, links: int) -> bytes:
    return f"Inode: {inode}   Type: {kind}    Mode:  {mode}   Flags: 0x0\nLinks: {links}   Blockcount: 2\n".encode()


class Ext4RetainedTest(unittest.TestCase):
    def test_requires_retained_directory_and_same_inode_alias_with_data(self) -> None:
        directory = stat(12, "directory", "0750", 2)
        original = stat(13, "regular", "0640", 2)
        self.assertEqual(retained_directory_failures(directory, original, original, b"lc21-dir\n"), [])
        for bad_directory, bad_original, bad_alias, bad_contents in (
            (stat(12, "directory", "0700", 2), original, original, b"lc21-dir\n"),
            (directory, original, stat(14, "regular", "0640", 2), b"lc21-dir\n"),
            (directory, original, stat(13, "regular", "0640", 1), b"lc21-dir\n"),
            (directory, original, b"", b"lc21-dir\n"),
            (directory, original, original, b"other"),
        ):
            with self.subTest(values=(bad_directory, bad_original, bad_alias, bad_contents)):
                self.assertTrue(retained_directory_failures(bad_directory, bad_original, bad_alias, bad_contents))

    def test_inspection_uses_one_read_only_clone_and_one_fsck(self) -> None:
        from pathlib import Path
        from subprocess import CompletedProcess
        from unittest.mock import Mock, patch

        from qualcore.ext_image import inspect_ext_directory

        bundle = Mock()
        bundle.work_dir = Path("/repo/work")
        bundle.register_file.return_value = {"sha256": "producer-hash"}
        completed = [CompletedProcess([], 0, stdout, b"") for stdout in (
            b"geometry", b"clean", b"marker", b"directory", b"original", b"alias", b"contents",
        )]
        with patch.object(Path, "mkdir"), patch("qualcore.ext_image.shutil.rmtree"), \
             patch("qualcore.ext_image.copy_file") as copy, \
             patch("qualcore.ext_image.subprocess.run", side_effect=completed) as run:
            status, outputs = inspect_ext_directory(Path("/repo"), bundle, "check", Path("/repo/source.img"))
        self.assertEqual(status, 0)
        self.assertEqual(outputs, [b"marker", b"directory", b"original", b"alias", b"contents"])
        copy.assert_called_once_with(Path("/repo/source.img"), Path("/repo/work/check/inspection.img"))
        commands = [call.args[0] for call in run.call_args_list]
        self.assertEqual(sum("e2fsck" in command for command in commands), 1)
        for command in commands:
            self.assertIn("/repo/work/check/inspection.img:/inspection.img:ro", command)
        for command in commands[2:]:
            self.assertIn("head -c 4097", command[command.index("-ceu") + 1])

    def test_inspection_rejects_oversized_readback(self) -> None:
        from pathlib import Path
        from subprocess import CompletedProcess
        from unittest.mock import Mock, patch

        from qualcore.ext_image import inspect_ext_directory

        bundle = Mock()
        bundle.work_dir = Path("/repo/work")
        bundle.register_file.return_value = {"sha256": "producer-hash"}
        completed = [CompletedProcess([], 0, b"x" * (4097 if index == 2 else 1), b"") for index in range(7)]
        with patch.object(Path, "mkdir"), patch("qualcore.ext_image.shutil.rmtree"), \
             patch("qualcore.ext_image.copy_file"), \
             patch("qualcore.ext_image.subprocess.run", side_effect=completed):
            with self.assertRaisesRegex(ValueError, "exceeds 4096"):
                inspect_ext_directory(Path("/repo"), bundle, "check", Path("/repo/source.img"))

    def test_timeout_removes_container_before_scratch(self) -> None:
        from pathlib import Path
        from subprocess import CompletedProcess, TimeoutExpired
        from unittest.mock import Mock, patch

        from qualcore.ext_image import inspect_ext_directory

        bundle = Mock()
        bundle.work_dir = Path("/repo/work")
        bundle.register_file.return_value = {"sha256": "producer-hash"}
        events = []

        def run(command: list[str], **kwargs: object) -> CompletedProcess[bytes]:
            if command[1] == "run":
                events.append(("run", command[command.index("--name") + 1]))
                raise TimeoutExpired(command, 120)
            events.append(("remove", command[-1]))
            return CompletedProcess(command, 0, b"", b"")

        with patch.object(Path, "mkdir"), patch("qualcore.ext_image.copy_file"), \
             patch("qualcore.ext_image.subprocess.run", side_effect=run), \
             patch("qualcore.ext_image.shutil.rmtree", side_effect=lambda path: events.append(("scratch", str(path)))):
            with self.assertRaises(TimeoutExpired):
                inspect_ext_directory(Path("/repo"), bundle, "check", Path("/repo/source.img"))
        self.assertEqual(events[0][0], "run")
        self.assertEqual(events[1], ("remove", events[0][1]))
        self.assertEqual(events[2], ("scratch", "/repo/work/check/output"))

    def test_cleanup_failure_preserves_timeout_and_live_scratch(self) -> None:
        from pathlib import Path
        from subprocess import CompletedProcess, TimeoutExpired
        from unittest.mock import Mock, patch

        from qualcore.ext_image import inspect_ext_directory

        bundle = Mock()
        bundle.work_dir = Path("/repo/work")
        bundle.register_file.return_value = {"sha256": "producer-hash"}
        timeout = TimeoutExpired(["docker", "run"], 120)
        failure = CompletedProcess(["docker", "rm"], 1, b"", b"daemon unavailable")
        with patch.object(Path, "mkdir"), patch("qualcore.ext_image.copy_file"), \
             patch("qualcore.ext_image.subprocess.run", side_effect=[timeout, failure]), \
             patch("qualcore.ext_image.shutil.rmtree") as remove_scratch:
            with self.assertRaises(TimeoutExpired) as caught:
                inspect_ext_directory(Path("/repo"), bundle, "check", Path("/repo/source.img"))
        self.assertIs(caught.exception, timeout)
        self.assertTrue(any("daemon unavailable" in note for note in timeout.__notes__))
        remove_scratch.assert_not_called()

    def test_image_inspection_removes_timed_out_container(self) -> None:
        from pathlib import Path
        from subprocess import CompletedProcess, TimeoutExpired
        from unittest.mock import Mock, patch

        from qualcore.ext_image import inspect_ext_image
        from qualcore.xfs_image import inspect_xfs_image

        bundle = Mock()
        bundle.work_dir = Path("/repo/work")
        bundle.register_file.return_value = {"sha256": "producer-hash"}

        def run(command: list[str], **kwargs: object) -> CompletedProcess[bytes]:
            if command[1] == "run":
                raise TimeoutExpired(command, kwargs["timeout"])
            return CompletedProcess(command, 0, b"", b"")

        for inspect, module, timeout in (
            (inspect_ext_image, "ext_image", 120),
            (inspect_xfs_image, "xfs_image", 180),
        ):
            with self.subTest(module=module), patch.object(Path, "mkdir"), \
                 patch(f"qualcore.{module}.copy_file"), \
                 patch("qualcore.inspection_container.subprocess.run", side_effect=run) as execute:
                with self.assertRaises(TimeoutExpired) as raised:
                    inspect(Path("/repo"), bundle, "check", Path("/repo/source.img"))
                self.assertEqual(raised.exception.timeout, timeout)
                launched, removed = execute.call_args_list
                command = launched.args[0]
                self.assertEqual(removed.args[0], ["docker", "rm", "-f", command[command.index("--name") + 1]])

    def test_cancellation_removes_owned_container(self) -> None:
        from pathlib import Path
        from subprocess import CompletedProcess
        from unittest.mock import Mock, patch

        from qualcore.ext_image import inspect_ext_directory

        bundle = Mock()
        bundle.work_dir = Path("/repo/work")
        bundle.register_file.return_value = {"sha256": "producer-hash"}
        stopped = CompletedProcess(["docker", "rm"], 0, b"", b"")
        with patch.object(Path, "mkdir"), patch("qualcore.ext_image.copy_file"), \
             patch("qualcore.ext_image.subprocess.run", side_effect=[KeyboardInterrupt(), stopped]) as run, \
             patch("qualcore.ext_image.shutil.rmtree") as remove_scratch:
            with self.assertRaises(KeyboardInterrupt):
                inspect_ext_directory(Path("/repo"), bundle, "check", Path("/repo/source.img"))
        command = run.call_args_list[0].args[0]
        self.assertEqual(run.call_args_list[1].args[0][-1], command[command.index("--name") + 1])
        remove_scratch.assert_called_once_with(Path("/repo/work/check/output"))
