"""Run memory status scenarios once and keep per-criterion JUnit results; check app install."""
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class MemoryStatus(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        proc = subprocess.run(
            ["cargo", "test", "--locked", "--lib", "--no-default-features", "memory::tests::"],
            capture_output=True, text=True, cwd=ROOT,
        )
        cls.output = proc.stdout + proc.stderr

    def scenario(self, name):
        self.assertIn(f"test memory::tests::{name} ... ok", self.output, self.output[-4000:])

    def test_summary(self):
        """[task:memory-status:T-01] store location, remote, branch and missing-store guidance"""
        self.scenario("memory_summary_and_missing")

    def test_counts(self):
        """[task:memory-status:T-02] last sync time and device, uncommitted and unpushed counts"""
        self.scenario("memory_counts")

    def test_keys(self):
        """[task:memory-status:T-03] per-key file count and linked project count"""
        self.scenario("memory_keys_table")

    def test_conflicts(self):
        """[task:memory-status:T-04] conflict copies grouped per key as warnings"""
        self.scenario("memory_conflict_files")

    def test_rebase(self):
        """[task:memory-status:T-05] warn while rebase or merge is in progress"""
        self.scenario("memory_rebase_warning")

    def test_sync(self):
        """[task:memory-status:T-06] run installed memory_sync.py session-end and report its message"""
        self.scenario("memory_sync_runs_script")


@unittest.skipUnless(platform.system() == "Darwin", "macOS app bundle")
class Install(unittest.TestCase):
    def test_install(self):
        """[task:memory-status:T-07] make install replaces the app in the target Applications folder and passes the public check"""
        with tempfile.TemporaryDirectory() as tmp:
            apps = Path(tmp)
            stale = apps / "Boorstar.app" / "Contents" / "stale.txt"
            stale.parent.mkdir(parents=True)
            stale.write_text("old")
            proc = subprocess.run(["make", "install", f"INSTALL_DIR={apps}"], cwd=ROOT, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stdout[-2000:] + proc.stderr[-2000:])
            app = apps / "Boorstar.app"
            self.assertTrue((app / "Contents" / "MacOS" / "Boorstar").is_file())
            self.assertFalse(stale.exists())
            check = subprocess.run([sys.executable, "tools/check-public.py", str(app)], cwd=ROOT, capture_output=True, text=True)
            self.assertEqual(check.returncode, 0, check.stdout)


if __name__ == "__main__":
    unittest.main()
