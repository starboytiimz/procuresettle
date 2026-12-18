import importlib.util
import pathlib
import re
import subprocess
import sys
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "explain-error.py"
LIB_RS_PATH = REPO_ROOT / "contracts" / "po-settlement" / "src" / "lib.rs"


def load_script_module():
    spec = importlib.util.spec_from_file_location("explain_error", SCRIPT_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules["explain_error"] = module
    spec.loader.exec_module(module)
    return module


def parse_rust_po_errors() -> dict[int, str]:
    content = LIB_RS_PATH.read_text(encoding="utf-8")
    match = re.search(r"pub enum PoError\s*\{(.*?)\n\}", content, re.DOTALL)
    assert match, "Could not locate PoError enum in lib.rs"
    body = match.group(1)
    variants: dict[int, str] = {}
    current_name: str | None = None
    for line in body.splitlines():
        stripped = line.strip()
        name_match = re.match(r"^([A-Za-z0-9_]+)\s*(?:=|//|$)", stripped)
        if name_match and not stripped.startswith("//"):
            current_name = name_match.group(1)
        disc_match = re.search(r"=\s*(\d+)", stripped)
        if disc_match and current_name:
            variants[int(disc_match.group(1))] = current_name
            current_name = None
    return variants


class ExplainErrorCliTests(unittest.TestCase):
    def run_cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPT_PATH), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_parses_bare_hash_and_host_error_formats(self) -> None:
        for arg, code in [("5", "5"), ("#14", "14"), ("HostError: Error(Contract, #17)", "17")]:
            with self.subTest(arg=arg):
                res = self.run_cli(arg)
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertIn(code, res.stdout)

    def test_list_contains_all_17_variants(self) -> None:
        res = self.run_cli("--list")
        self.assertEqual(res.returncode, 0, res.stderr)
        rust_errors = parse_rust_po_errors()
        self.assertEqual(len(rust_errors), 17)
        for code, name in rust_errors.items():
            with self.subTest(code=code, name=name):
                self.assertRegex(res.stdout, rf"\b{code}\b")
                self.assertIn(name, res.stdout)

    def test_invalid_inputs_exit_nonzero_with_stderr(self) -> None:
        for args in [(), ("0",), ("18",), ("not-a-code",)]:
            with self.subTest(args=args):
                res = self.run_cli(*args)
                self.assertNotEqual(res.returncode, 0)
                self.assertTrue(res.stderr.strip(), f"Expected stderr for {args!r}")

    def test_po_errors_map_matches_rust_enum(self) -> None:
        mod = load_script_module()
        rust_errors = parse_rust_po_errors()
        mapping = getattr(mod, "PO_ERRORS", None)
        self.assertIsInstance(mapping, dict)
        self.assertEqual(set(mapping.keys()), set(rust_errors.keys()))
        for code, expected_name in rust_errors.items():
            entry = mapping[code]
            rendered = entry if isinstance(entry, str) else repr(entry)
            self.assertIn(expected_name, rendered)


if __name__ == "__main__":
    unittest.main()
