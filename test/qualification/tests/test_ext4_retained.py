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
