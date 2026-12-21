"""Verify selection against small isolated evidence bundles."""

import hashlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "verify-evidence-checksums.py"


class BundleTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.script = root / "scripts" / SCRIPT.name
        self.script.parent.mkdir()
        self.script.write_bytes(SCRIPT.read_bytes())
        for name in ("one", "two"):
            folder = root / "evidence" / name
            folder.mkdir(parents=True)
            (folder / "item.txt").write_bytes(b"example")
            digest = hashlib.sha256(b"example").hexdigest()
            (folder / "SHA256SUMS").write_text(f"{digest}  item.txt\n", encoding="utf-8")

    def verify(self, *args):
        return subprocess.run(
            [sys.executable, str(self.script), *args], capture_output=True, text=True
        )

    def test_selection(self):
        result = self.verify("--bundle", "one", "-v")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(hashlib.sha256(b"example").hexdigest(), result.stdout)
        self.assertIn("Verified 1 evidence files", result.stdout)
        for args in ((), ("--bundle", "one", "--bundle", "two", "--bundle", "one")):
            result = self.verify(*args)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Verified 2 evidence files across 2 bundles", result.stdout)

    def test_invalid_names_fail_before_any_output(self):
        for name in ("missing", "../one", "one/../two", "..", ""):
            with self.subTest(name=name):
                result = self.verify("--bundle", "one", "--bundle", name)
                self.assertEqual(result.returncode, 1)
                self.assertIn("invalid evidence bundle", result.stderr)
                self.assertEqual(result.stdout, "")
