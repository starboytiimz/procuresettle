"""Check the error decoder against the contract and its public CLI."""

import importlib.util
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "explain-error.py"
CONTRACT = ROOT / "contracts" / "po-settlement" / "src" / "lib.rs"

SPEC = importlib.util.spec_from_file_location("explain_error", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError(f"cannot load {SCRIPT}")
decoder = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = decoder
SPEC.loader.exec_module(decoder)


def run_script(*args):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args], capture_output=True, text=True
    )


class ExplainErrorTests(unittest.TestCase):
    def test_contract_matches_decoder(self):
        source = CONTRACT.read_text(encoding="utf-8")
        enum = re.search(r"\benum\s+PoError\s*\{([^}]*)\}", source)
        self.assertIsNotNone(enum)
        variants = re.findall(r"^\s*(\w+)\s*=\s*(\d+)", enum.group(1), re.MULTILINE)
        expected = {int(code): name for name, code in variants}
        self.assertEqual(set(expected), set(range(1, 18)))
        self.assertEqual({k: v.name for k, v in decoder.PO_ERRORS.items()}, expected)

    def test_supported_inputs(self):
        for raw, code in [("5", 5), ("#14", 14), ("HostError: Error(Contract, #17)", 17)]:
            with self.subTest(raw=raw):
                self.assertEqual(decoder.parse_error_code(raw), code)
                result = run_script(raw)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"#{code}: {decoder.PO_ERRORS[code].name}", result.stdout)

    def test_list_includes_each_variant_once(self):
        result = run_script("--list")
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = re.findall(r"^\s*#(\d+)\s+(\w+)", result.stdout, re.MULTILINE)
        self.assertCountEqual(rows, [(str(k), v.name) for k, v in decoder.PO_ERRORS.items()])

    def test_invalid_inputs(self):
        for args, message in [
            (["0"], "unknown PoError code #0"),
            (["18"], "unknown PoError code #18"),
            (["not a code"], "could not parse"),
            ([], "provide an error code"),
        ]:
            with self.subTest(args=args):
                result = run_script(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
