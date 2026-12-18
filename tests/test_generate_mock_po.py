#!/usr/bin/env python3
"""Tests for the deterministic mock purchase-order generator."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "generate-mock-po.py"


def run_generator(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        capture_output=True,
        text=True,
        check=False,
    )


class GenerateMockPoTests(unittest.TestCase):
    def test_default_invocation_emits_three_line_fixture(self) -> None:
        result = run_generator()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads(result.stdout),
            [
                {"line_id": 1, "ordered_quantity": 10, "unit_price": "100"},
                {"line_id": 2, "ordered_quantity": 10, "unit_price": "100"},
                {"line_id": 3, "ordered_quantity": 10, "unit_price": "100"},
            ],
        )

    def test_line_boundaries_and_custom_values(self) -> None:
        for line_count in (1, 8):
            with self.subTest(line_count=line_count):
                result = run_generator(
                    "--lines",
                    str(line_count),
                    "--qty",
                    "4",
                    "--price",
                    "25",
                )

                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(
                    json.loads(result.stdout),
                    [
                        {
                            "line_id": line_id,
                            "ordered_quantity": 4,
                            "unit_price": "25",
                        }
                        for line_id in range(1, line_count + 1)
                    ],
                )

    def test_output_path_writes_formatted_json_and_leaves_stdout_empty(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "mock-po.json"
            result = run_generator("--output", str(output))

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, "")
            self.assertEqual(len(json.loads(output.read_text(encoding="utf-8"))), 3)
            self.assertTrue(output.read_text(encoding="utf-8").endswith("\n"))

    def test_invalid_arguments_exit_two_with_an_error(self) -> None:
        invalid_args = (
            ("--lines", "0"),
            ("--lines", "9"),
            ("--lines", "not-an-integer"),
            ("--qty", "0"),
            ("--price", "-5"),
            ("--price", "not-an-integer"),
        )
        for args in invalid_args:
            with self.subTest(args=args):
                result = run_generator(*args)

                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, "")
                self.assertIn("error:", result.stderr)


if __name__ == "__main__":
    unittest.main()
