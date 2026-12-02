# SPDX-License-Identifier: MPL-2.0

import unittest
from pathlib import Path

import registry


class RegistryTest(unittest.TestCase):
    def test_shell_selection_keeps_guards_and_ignores_comments(self):
        script = '''\n./one\nif condition; then\n    ./two\nfi\n[ "$x" = y ] && ./three\n# ./four\nhelper() {\n    ./five\n}\n'''
        selected = registry.shell_references(script)
        self.assertEqual(selected, [("one", "selected"), ("two", "conditional"),
                                    ("three", "conditional"), ("five", "conditional")])

    def test_source_subtests_are_declarations(self):
        source = '''FN_TEST(first)\nFN_TEST(second)\n// FN_TEST(commented)\n'''
        self.assertEqual(registry.subtests(source), ["first", "second"])

    def test_real_inventory_classifies_packaged_and_unselected(self):
        root = Path(__file__).resolve().parents[3]
        result = registry.build_registry(root, "x86_64-linux")
        entries = {row["id"]: row for row in result["cases"]}
        chosen = entries["fs/ext2/unix_datagram_bind"]
        self.assertEqual(chosen["selection"], "selected")
        self.assertIn("bind_creates_socket_files_whose_inode_pages_need_io", chosen["subtests"])
        self.assertEqual(entries["process/cpu_affinity/cpu_affinity_inherit"]["selection"], "packaged_only")
        self.assertEqual(entries["process/fork/fork"]["selection"], "conditional")
        self.assertIn("test/initramfs/src/regression/intel_tdx/gen_quote/Makefile",
                      result["unresolved_makefiles"])
        self.assertEqual(result, registry.build_registry(root, "x86_64-linux"))


if __name__ == "__main__":
    unittest.main()
