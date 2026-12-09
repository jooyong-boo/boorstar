"""Installer acceptance evidence; fake CLIs only, no private downloads."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
ROOT = Path(__file__).resolve().parents[1]
class Install(unittest.TestCase):
    def rust(self, name):
        p = subprocess.run(['cargo','test','--locked','--no-default-features','--test','install',name,'--','--exact','--test-threads=1'],cwd=ROOT,capture_output=True,text=True)
        self.assertEqual(p.returncode,0,p.stdout+p.stderr)
        self.assertIn('1 passed',p.stdout)
    def test_install(self):
        """[task:private-install:T-01] Authenticated fixture installs pinned engine."""
        self.rust('authenticated_install_update_and_failure')
    def test_auth_failure(self):
        """[task:private-install:T-02] Invalid source and failed authentication preserve state."""
        self.rust('rejects_unsafe_sources')
        self.rust('authenticated_install_update_and_failure')
    def test_connect(self):
        """[task:private-install:T-03] CLI connections and existing settings preservation."""
        self.rust('authenticated_install_update_and_failure')
        self.rust('preserves_conflicting_links')
        self.rust('codex_settings_survive_repeated_connection')
    def test_repeat(self):
        """[task:private-install:T-04] Repeated installs and connections are idempotent."""
        self.rust('authenticated_install_update_and_failure')
    def test_rollback(self):
        """[task:private-install:T-05] Update failures preserve active release and rollback works."""
        self.rust('authenticated_install_update_and_failure')
        self.rust('failed_rollback_keeps_active_installation')
    def test_public(self):
        """[task:private-install:T-06] Public files pass scanner and seeded credentials fail without values."""
        p=subprocess.run([sys.executable,'tools/check-public.py'],cwd=ROOT,capture_output=True,text=True)
        self.assertEqual(p.returncode,0,p.stdout+p.stderr)
        with tempfile.TemporaryDirectory() as d:
            secret='ghp_'+'Z'*32
            Path(d,'sample').write_text(secret)
            p=subprocess.run([sys.executable,str(ROOT/'tools/check-public.py'),d],capture_output=True,text=True)
            self.assertNotEqual(p.returncode,0)
            self.assertNotIn(secret,p.stdout+p.stderr)
    def test_compatibility(self):
        """[task:private-install:T-07] Existing manual connections and model dispatch remain valid."""
        p=subprocess.run([sys.executable,'tests/test_acceptance.py'],cwd=ROOT,capture_output=True,text=True)
        self.assertEqual(p.returncode,0,p.stdout+p.stderr)
if __name__=='__main__':
    suite=unittest.defaultTestLoader.loadTestsFromTestCase(Install)
    names=[t.id() for t in suite]
    result=unittest.TextTestRunner(verbosity=2).run(suite)
    failures={t.id():text for t,text in result.failures+result.errors}
    root=ET.Element('testsuite',tests=str(len(names)),failures=str(len(failures)))
    for name in names:
        case=ET.SubElement(root,'testcase',classname='test_install.Install',name=name.rsplit('.',1)[-1])
        if name in failures: ET.SubElement(case,'failure').text=failures[name]
    ET.ElementTree(root).write('/tmp/boorstar-install-junit.xml',encoding='utf-8',xml_declaration=True)
    sys.exit(not result.wasSuccessful())
