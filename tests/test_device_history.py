"""Run Rust acceptance scenarios once and retain the individual JUnit results."""
from pathlib import Path
import os
import subprocess
import sys
import unittest
import xml.etree.ElementTree as ET

class History(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        proc = subprocess.run(
            ["cargo", "test", "--locked", "--lib", "--no-default-features", "sync::tests::"],
            capture_output=True, text=True,
        )
        cls.output = proc.stdout + proc.stderr
    def scenario(self, name):
        self.assertIn(f"test sync::tests::{name} ... ok", self.output, self.output[-4000:])
    def test_preview(self):
        """[task:device-history-sync:T-01] bounded preview and subsequent tail"""
        self.scenario("history_preview_and_tail")
    def test_destination(self):
        """[task:device-history-sync:T-02] private pinned repository only"""
        self.scenario("history_private_destination")
    def test_encryption(self):
        """[task:device-history-sync:T-03] encrypted Git history and compatible key"""
        self.scenario("history_ciphertext_only")
    def test_retry(self):
        """[task:device-history-sync:T-04] simultaneous writers and idempotent retry"""
        self.scenario("history_concurrent_retry")
    def test_totals(self):
        """[task:device-history-sync:T-05] cross-device totals and safe project attribution"""
        self.scenario("history_scoped_totals")
    def test_tokens(self):
        """[task:device-history-sync:T-06] replace whole-session totals and flag missing"""
        self.scenario("history_usage_replacement")
    def test_reopen(self):
        """[task:device-history-sync:T-07] offline queue survives application restarts"""
        self.scenario("history_offline_reopen")

if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(History)
    names = [t._testMethodName for t in suite]
    result = unittest.TextTestRunner(verbosity=1).run(suite)
    failures = {t._testMethodName: msg for t,msg in result.failures+result.errors}
    root = ET.Element("testsuite", tests=str(len(names)), failures=str(len(failures)))
    for name in names:
        case = ET.SubElement(root, "testcase", classname="test_device_history.History", name=name)
        if name in failures:
            ET.SubElement(case, "failure").text = failures[name]
    output = Path(os.environ.get("HISTORY_JUNIT_PATH", "/tmp/boorstar-history-junit.xml"))
    output.parent.mkdir(parents=True, exist_ok=True)
    ET.ElementTree(root).write(output, encoding="utf-8", xml_declaration=True)
    sys.exit(not result.wasSuccessful())
