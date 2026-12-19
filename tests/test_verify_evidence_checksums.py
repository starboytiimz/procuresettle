import hashlib
import importlib.util
import tempfile
import unittest
from contextlib import redirect_stdout, redirect_stderr
from io import StringIO
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "verify-evidence-checksums.py"
SPEC = importlib.util.spec_from_file_location("verify_evidence_checksums", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class VerifyEvidenceChecksumsTests(unittest.TestCase):
    def run_module(self, root, argv=None):
        MODULE.ROOT = root
        MODULE.EVIDENCE = (root / "evidence").resolve()
        stdout = StringIO()
        stderr = StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            status = MODULE.main(argv)
        return status, stdout.getvalue(), stderr.getvalue()

    def make_bundle(self, root, content=b"evidence"):
        evidence = root / "evidence" / "bundle"
        evidence.mkdir(parents=True)
        target = evidence / "file.txt"
        target.write_bytes(content)
        digest = hashlib.sha256(content).hexdigest()
        (evidence / "SHA256SUMS").write_text(
            f"{digest}  file.txt\n", encoding="utf-8"
        )
        return target

    def test_live_repository(self):
        status, _, _ = self.run_module(ROOT)
        self.assertEqual(status, 0)

    def test_valid_default_and_verbose(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_bundle(root)
            self.assertEqual(self.run_module(root)[0], 0)
            self.assertEqual(self.run_module(root, ["--verbose"])[0], 0)

    def test_modified_file_verbose_diagnostics(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = self.make_bundle(root)
            target.write_bytes(b"tampered")
            status, _, stderr = self.run_module(root, ["--verbose"])
            self.assertEqual(status, 1)
            self.assertIn("Expected SHA256:", stderr)
            self.assertIn("Computed SHA256:", stderr)

    def test_malformed_missing_empty_and_unlisted(self):
        cases = ("malformed", "missing", "empty", "unlisted")
        for case in cases:
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                evidence = root / "evidence" / "bundle"
                evidence.mkdir(parents=True)
                target = evidence / "file.txt"
                target.write_bytes(b"data")
                manifest = evidence / "SHA256SUMS"
                if case == "malformed":
                    manifest.write_text("not-a-checksum file.txt\n", encoding="utf-8")
                elif case == "missing":
                    manifest.write_text(
                        f"{hashlib.sha256(b'data').hexdigest()}  missing.txt\n",
                        encoding="utf-8",
                    )
                elif case == "empty":
                    manifest.write_text("", encoding="utf-8")
                else:
                    manifest.write_text(
                        f"{hashlib.sha256(b'data').hexdigest()}  file.txt\n",
                        encoding="utf-8",
                    )
                    (evidence / "extra.txt").write_text("extra", encoding="utf-8")
                status, _, _ = self.run_module(root)
                self.assertEqual(status, 1)


if __name__ == "__main__":
    unittest.main()
