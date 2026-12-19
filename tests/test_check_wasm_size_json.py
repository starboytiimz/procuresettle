#!/usr/bin/env python3
"""Offline unit tests for --json output in scripts/check-wasm-size.py (issue #315)."""

from __future__ import annotations

import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-wasm-size.py"


def run_checker(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        capture_output=True,
        text=True,
        check=False,
    )


class CheckWasmSizeJsonTests(unittest.TestCase):
    def test_json_within_limit_exits_zero_with_expected_schema(self) -> None:
        payload = b"\x00asm\x01\x00\x00\x00" + b"a" * 24
        expected_sha256 = hashlib.sha256(payload).hexdigest()
        with tempfile.TemporaryDirectory() as tmpdir:
            wasm = Path(tmpdir) / "sample.wasm"
            wasm.write_bytes(payload)

            result = run_checker(str(wasm), "--max-size-bytes", str(len(payload)), "--json")

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, "")
            report = json.loads(result.stdout)
            self.assertEqual(
                report,
                {
                    "wasm": str(wasm.resolve()),
                    "size_bytes": len(payload),
                    "max_size_bytes": len(payload),
                    "sha256": expected_sha256,
                    "within_limit": True,
                },
            )
            self.assertEqual(len(report["sha256"]), 64)
            self.assertEqual(report["sha256"], report["sha256"].lower())

    def test_json_exceeds_limit_exits_one_with_within_limit_false(self) -> None:
        payload = b"b" * 40
        expected_sha256 = hashlib.sha256(payload).hexdigest()
        with tempfile.TemporaryDirectory() as tmpdir:
            wasm = Path(tmpdir) / "oversized.wasm"
            wasm.write_bytes(payload)

            result = run_checker(str(wasm), "--max-size-bytes", "32", "--json")

            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stderr, "")
            report = json.loads(result.stdout)
            self.assertEqual(
                report,
                {
                    "wasm": str(wasm.resolve()),
                    "size_bytes": 40,
                    "max_size_bytes": 32,
                    "sha256": expected_sha256,
                    "within_limit": False,
                },
            )

    def test_json_preserves_exit_two_for_missing_file_and_negative_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            missing = Path(tmpdir) / "does-not-exist.wasm"
            missing_res = run_checker(str(missing), "--json")
            self.assertEqual(missing_res.returncode, 2)
            self.assertEqual(missing_res.stdout, "")
            self.assertIn("ERROR: WASM file not found", missing_res.stderr)

            wasm = Path(tmpdir) / "ok.wasm"
            wasm.write_bytes(b"1234")
            neg_res = run_checker(str(wasm), "--max-size-bytes", "-1", "--json")
            self.assertEqual(neg_res.returncode, 2)
            self.assertEqual(neg_res.stdout, "")
            self.assertIn("ERROR: maximum size must not be negative", neg_res.stderr)

    def test_default_plain_text_output_remains_unchanged(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            wasm = Path(tmpdir) / "plain.wasm"
            wasm.write_bytes(b"12345678")

            result = run_checker(str(wasm), "--max-size-bytes", "16")

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("WASM:", result.stdout)
            self.assertIn("Size: 8 bytes", result.stdout)
            self.assertIn("SHA256:", result.stdout)
            self.assertIn("Maximum: 16 bytes", result.stdout)
            self.assertIn("PASS: WASM is within the configured size limit", result.stdout)


if __name__ == "__main__":
    unittest.main()
