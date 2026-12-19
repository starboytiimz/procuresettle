#!/usr/bin/env python3
"""Offline CLI parsing and validation tests for scripts/fund-testnet-account.sh (issue #319)."""

from __future__ import annotations

import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "fund-testnet-account.sh"
VALID_PUBLIC_KEY = "G" + "A" * 55


def run_script(*args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(SCRIPT), *args],
        capture_output=True,
        text=True,
        check=False,
        env=env,
    )


class FundTestnetAccountCliTests(unittest.TestCase):
    def test_help_flags_exit_zero_and_document_options(self) -> None:
        for flag in ("--help", "-h"):
            with self.subTest(flag=flag):
                result = run_script(flag)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("--timeout", result.stdout)
                self.assertIn("--interval", result.stdout)
                self.assertIn("--curl-timeout", result.stdout)
                self.assertIn("<G...PUBLIC_KEY>", result.stdout)

    def test_missing_public_key_exits_two(self) -> None:
        result = run_script()
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("missing required <G...PUBLIC_KEY> argument", result.stderr)

    def test_malformed_public_keys_exit_two_without_invoking_curl(self) -> None:
        invalid_keys = (
            ("wrong_prefix", "S" + "A" * 55),
            ("too_short", "G" + "A" * 54),
            ("too_long", "G" + "A" * 56),
            ("invalid_base32_zero", "G" + "0" + "A" * 54),
            ("invalid_base32_one", "G" + "1" + "A" * 54),
            ("invalid_base32_eight", "G" + "8" + "A" * 54),
            ("lowercase_chars", "G" + "a" * 55),
        )
        with tempfile.TemporaryDirectory() as tmpdir:
            tmp_path = Path(tmpdir)
            sentinel = tmp_path / "curl_called"
            fake_curl = tmp_path / "curl"
            fake_curl.write_text(
                f"#!/usr/bin/env bash\ntouch '{sentinel}'\nexit 99\n",
                encoding="utf-8",
            )
            fake_curl.chmod(fake_curl.stat().st_mode | stat.S_IXUSR)

            env = os.environ.copy()
            env["PATH"] = f"{tmp_path}:{env.get('PATH', '')}"

            for label, key in invalid_keys:
                with self.subTest(case=label, key=key):
                    result = run_script(key, env=env)
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(result.stdout, "")
                    self.assertIn("invalid Stellar public key", result.stderr)
                    self.assertFalse(sentinel.exists(), "curl must not be invoked on invalid keys")

    def test_invalid_numeric_option_values_exit_two(self) -> None:
        for flag in ("--timeout", "--interval", "--curl-timeout"):
            for bad_value in ("0", "-5", "abc", "1.5"):
                with self.subTest(flag=flag, value=bad_value):
                    result = run_script(flag, bad_value, VALID_PUBLIC_KEY)
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(result.stdout, "")
                    self.assertIn(f"{flag} requires a positive integer", result.stderr)

    def test_missing_numeric_option_value_exits_two(self) -> None:
        for flag in ("--timeout", "--interval", "--curl-timeout"):
            with self.subTest(flag=flag):
                result = run_script(flag)
                self.assertEqual(result.returncode, 2)
                self.assertIn(f"{flag} requires a positive integer", result.stderr)

    def test_unknown_flag_exits_two(self) -> None:
        result = run_script("--bogus", VALID_PUBLIC_KEY)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("unknown option: --bogus", result.stderr)

    def test_unexpected_extra_positional_argument_exits_two(self) -> None:
        result = run_script(VALID_PUBLIC_KEY, VALID_PUBLIC_KEY)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("unexpected extra argument", result.stderr)


if __name__ == "__main__":
    unittest.main()
