#!/usr/bin/env python3
"""Offline CLI tests for the identity setup helper."""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "setup-identities.sh"


class SetupIdentitiesTests(unittest.TestCase):
    def setUp(self) -> None:
        self._temp = tempfile.TemporaryDirectory()
        self.addCleanup(self._temp.cleanup)
        self.temp = Path(self._temp.name)
        self.bin_dir = self.temp / "bin"
        self.bin_dir.mkdir()

    def run_script(
        self, *args: str, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        bash = shutil.which("bash")
        if sys.platform == "win32":
            git_bash = (
                Path(os.environ.get("ProgramFiles", "")) / "Git" / "bin" / "bash.exe"
            )
            if git_bash.is_file():
                bash = str(git_bash)
        self.assertIsNotNone(bash, "bash is required to run the shell script tests")
        return subprocess.run(
            [bash, str(SCRIPT), *args],
            capture_output=True,
            text=True,
            check=False,
            env=env or os.environ.copy(),
        )

    def test_help_prints_usage(self) -> None:
        for flag in ("--help", "-h"):
            with self.subTest(flag=flag):
                result = self.run_script(flag)

                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("Usage:", result.stdout)
                self.assertIn("--network", result.stdout)
                self.assertIn("--config-dir", result.stdout)
                self.assertIn("--output", result.stdout)

    def test_unknown_option_and_missing_values_exit_one(self) -> None:
        cases = (
            ("--unknown",),
            ("--network",),
            ("--config-dir",),
            ("--output",),
            ("--network", "--config-dir", "unused"),
            ("--config-dir", "--output", "unused"),
            ("--output", "--network", "testnet"),
        )
        for args in cases:
            with self.subTest(args=args):
                result = self.run_script(*args)

                self.assertEqual(result.returncode, 1)

    def test_missing_stellar_cli_exits_one(self) -> None:
        env = os.environ.copy()
        env["PATH"] = str(self.bin_dir)
        result = self.run_script(env=env)

        self.assertEqual(result.returncode, 1)
        self.assertIn("stellar CLI is not installed", result.stderr)

    def test_mocked_stellar_writes_mode_0600_output(self) -> None:
        stellar = self.bin_dir / "stellar"
        stellar.write_text(
            """#!/usr/bin/env bash
set -e
if [[ "$1" == "--config-dir" ]]; then
  shift 2
fi
[[ "$1" == "keys" ]] || exit 1
case "$2" in
  public-key)
    case "$3" in
      buyer) printf 'GBUYER\\n' ;;
      supplier) printf 'GSUPPLIER\\n' ;;
      issuer) printf 'GISSUER\\n' ;;
      *) exit 1 ;;
    esac
    ;;
  generate)
    exit 0
    ;;
  fund)
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
""",
            encoding="utf-8",
        )
        stellar.chmod(0o755)

        env = os.environ.copy()
        env["PATH"] = f"{self.bin_dir}{os.pathsep}{env.get('PATH', '')}"
        config_dir = self.temp / "stellar-config"
        output_file = self.temp / "identity-output.env"
        result = self.run_script(
            "--network",
            "testnet",
            "--config-dir",
            str(config_dir),
            "--output",
            str(output_file),
            env=env,
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(output_file.is_file())
        if sys.platform == "win32":
            # Windows NTFS/MSYS ACLs do not expose POSIX mode 0600 reliably.
            pass
        else:
            self.assertEqual(stat.S_IMODE(output_file.stat().st_mode), 0o600)
        content = output_file.read_text(encoding="utf-8")
        self.assertIn("NETWORK=testnet\n", content)
        self.assertIn("BUYER_ADDRESS=GBUYER\n", content)
        self.assertIn("SUPPLIER_ADDRESS=GSUPPLIER\n", content)
        self.assertIn("ISSUER_ADDRESS=GISSUER\n", content)


if __name__ == "__main__":
    unittest.main()
