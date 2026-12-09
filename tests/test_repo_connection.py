"""Map the native repository-picker scenarios to harness acceptance criteria."""
import os
from pathlib import Path
import subprocess
import sys
import unittest
import xml.etree.ElementTree as ET


class Connection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        run = subprocess.run(
            ["cargo", "test", "--locked", "--no-fail-fast", "--lib", "--bin", "boorstar", "connection_"],
            text=True, capture_output=True,
        )
        cls.output = run.stdout + run.stderr

    def passed(self, scenario):
        self.assertIn(f"::{scenario} ... ok", self.output, self.output[-4500:])

    def test_orca(self):
        """[task:easy-repo-connection:T-01] Show only eligible Orca worktrees."""
        self.passed("connection_orca_candidates")

    def test_drop(self):
        """[task:easy-repo-connection:T-02] Finder drops register unique local Git roots."""
        self.passed("connection_finder_drop")

    def test_archives(self):
        """[task:easy-repo-connection:T-03] List validated private archives on every page."""
        self.passed("connection_archive_listing")

    def test_join(self):
        """[task:easy-repo-connection:T-04] Recheck the selection before importing a key."""
        self.passed("connection_selected_archive")


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(Connection)
    names = [t._testMethodName for t in suite]
    result = unittest.TextTestRunner().run(suite)
    failures = {t._testMethodName: msg for t, msg in result.failures + result.errors}
    root = ET.Element("testsuite", tests=str(len(names)), failures=str(len(failures)))
    for name in names:
        case = ET.SubElement(root, "testcase", classname="test_repo_connection.Connection", name=name)
        if name in failures:
            ET.SubElement(case, "failure").text = failures[name]
    path = Path(os.environ.get("CONNECTION_JUNIT_PATH", "/tmp/boorstar-connection-junit.xml"))
    path.parent.mkdir(parents=True, exist_ok=True)
    ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)
    sys.exit(not result.wasSuccessful())
