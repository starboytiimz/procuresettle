#!/usr/bin/env python3
"""Tests for scripts/verify-evidence-checksums.py."""

from __future__ import annotations

import hashlib
import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "verify-evidence-checksums.py"

SPEC = importlib.util.spec_from_file_location("verify_evidence_checksums", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError(f"cannot load {SCRIPT}")
verifier = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = verifier
SPEC.loader.exec_module(verifier)


class VerifyEvidenceChecksumsTests(unittest.TestCase):
    def test_live_repository(self) -> None:
        # running against the live repository exits 0
        result = subprocess.run(
            [sys.executable, str(SCRIPT)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified", result.stdout)

    def _run_with_bundle(self, files: dict[str, str], checksums_content: str, args: list[str] | None = None) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as tmpdir:
            tmp_path = Path(tmpdir)
            evidence_dir = tmp_path / "evidence"
            bundle_dir = evidence_dir / "bundle1"
            bundle_dir.mkdir(parents=True)

            for rel_path, content in files.items():
                target = bundle_dir / rel_path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")

            checksums_file = bundle_dir / "SHA256SUMS"
            checksums_file.write_text(checksums_content, encoding="utf-8")

            # Monkeypatch ROOT and EVIDENCE in the loaded module
            orig_root = verifier.ROOT
            orig_evidence = verifier.EVIDENCE
            verifier.ROOT = tmp_path
            verifier.EVIDENCE = evidence_dir
            try:
                # Capture sys.argv and stdout/stderr
                old_argv = sys.argv
                sys.argv = [str(SCRIPT)] + (args or [])
                try:
                    returncode = verifier.main()
                    return subprocess.CompletedProcess(
                        args=[sys.executable, str(SCRIPT)] + (args or []),
                        returncode=returncode,
                        stdout="",
                        stderr="",
                    )
                finally:
                    sys.argv = old_argv
            finally:
                verifier.ROOT = orig_root
                verifier.EVIDENCE = orig_evidence

    def test_valid_bundle_default_and_verbose(self) -> None:
        content = "hello evidence\n"
        digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
        files = {"file.txt": content}
        checksums = f"{digest} file.txt\n"

        # Default
        res = self._run_with_bundle(files, checksums)
        self.assertEqual(res.returncode, 0)

        # Verbose
        res_v = self._run_with_bundle(files, checksums, args=["--verbose"])
        self.assertEqual(res_v.returncode, 0)

    def test_modified_file_content(self) -> None:
        content = "original content\n"
        files = {"file.txt": content}
        # Put a wrong digest in SHA256SUMS
        wrong_digest = "0" * 64
        checksums = f"{wrong_digest} file.txt\n"

        with tempfile.TemporaryDirectory() as tmpdir:
            tmp_path = Path(tmpdir)
            evidence_dir = tmp_path / "evidence"
            bundle_dir = evidence_dir / "bundle1"
            bundle_dir.mkdir(parents=True)

            target = bundle_dir / "file.txt"
            target.write_text(content, encoding="utf-8")

            checksums_file = bundle_dir / "SHA256SUMS"
            checksums_file.write_text(checksums, encoding="utf-8")

            orig_root = verifier.ROOT
            orig_evidence = verifier.EVIDENCE
            verifier.ROOT = tmp_path
            verifier.EVIDENCE = evidence_dir
            try:
                old_argv = sys.argv
                sys.argv = [str(SCRIPT), "--verbose"]
                try:
                    returncode = verifier.main()
                    self.assertEqual(returncode, 1)
                finally:
                    sys.argv = old_argv
            finally:
                verifier.ROOT = orig_root
                verifier.EVIDENCE = orig_evidence

    def test_malformed_checksum_line(self) -> None:
        content = "content\n"
        files = {"file.txt": content}
        checksums = "not-a-valid-sha256 file.txt\n"

        res = self._run_with_bundle(files, checksums)
        self.assertEqual(res.returncode, 1)

    def test_missing_target_file(self) -> None:
        digest = hashlib.sha256(b"content").hexdigest()
        files: dict[str, str] = {}
        checksums = f"{digest} missing.txt\n"

        res = self._run_with_bundle(files, checksums)
        self.assertEqual(res.returncode, 1)

    def test_empty_checksums(self) -> None:
        files: dict[str, str] = {}
        checksums = "\n"

        res = self._run_with_bundle(files, checksums)
        self.assertEqual(res.returncode, 1)

    def test_unlisted_extra_file(self) -> None:
        content = "content\n"
        digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
        files = {"file1.txt": content, "extra.txt": "extra\n"}
        checksums = f"{digest} file1.txt\n"

        res = self._run_with_bundle(files, checksums)
        self.assertEqual(res.returncode, 1)


if __name__ == "__main__":
    unittest.main()
