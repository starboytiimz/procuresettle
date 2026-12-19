import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


class CleanShTests(unittest.TestCase):
    def setUp(self):
        self.repo_root = Path(__file__).resolve().parents[1]
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        (self.root / "contracts" / "po-settlement").mkdir(parents=True)
        (self.root / "scripts").mkdir()
        (self.root / "Cargo.toml").write_text("[package]\n", encoding="utf-8")
        (
            self.root / "contracts" / "po-settlement" / "Cargo.toml"
        ).write_text("[package]\n", encoding="utf-8")
        shutil.copy2(self.repo_root / "scripts" / "clean.sh", self.root / "scripts")
        (self.root / "src").mkdir()
        (self.root / "src" / "lib.rs").write_text("pub fn kept() {}\n", encoding="utf-8")
        (self.root / "target").mkdir()
        (self.root / "target" / "artifact").write_text("target", encoding="utf-8")
        (self.root / "__pycache__").mkdir()
        (self.root / "__pycache__" / "a.pyc").write_text("cache", encoding="utf-8")
        (self.root / ".tmp-scratch").write_text("temp", encoding="utf-8")
        (self.root / "artifact.wasm").write_text("wasm", encoding="utf-8")

    def tearDown(self):
        self.temp.cleanup()

    def run_clean(self, *args):
        return subprocess.run(
            ["bash", "scripts/clean.sh", *args],
            cwd=self.root,
            capture_output=True,
            text=True,
        )

    def test_help_and_unknown_flag(self):
        help_result = self.run_clean("--help")
        self.assertEqual(help_result.returncode, 0)
        self.assertIn("Usage:", help_result.stdout)

        unknown_result = self.run_clean("--unknown-flag")
        self.assertEqual(unknown_result.returncode, 2)
        self.assertIn("unknown option", unknown_result.stderr)

    def test_dry_run_is_non_destructive(self):
        result = self.run_clean("--dry-run")
        self.assertEqual(result.returncode, 0)
        for target in ("target", "__pycache__", ".tmp-scratch", "artifact.wasm"):
            self.assertIn(target, result.stdout)
        self.assertTrue((self.root / "target").exists())
        self.assertTrue((self.root / "__pycache__" / "a.pyc").exists())
        self.assertTrue((self.root / ".tmp-scratch").exists())
        self.assertTrue((self.root / "artifact.wasm").exists())

    def test_yes_removes_only_matching_artifacts(self):
        result = self.run_clean("--yes")
        self.assertEqual(result.returncode, 0)
        self.assertFalse((self.root / "target").exists())
        self.assertFalse((self.root / "__pycache__").exists())
        self.assertFalse((self.root / ".tmp-scratch").exists())
        self.assertFalse((self.root / "artifact.wasm").exists())
        self.assertTrue((self.root / "Cargo.toml").exists())
        self.assertTrue((self.root / "contracts" / "po-settlement" / "Cargo.toml").exists())
        self.assertTrue((self.root / "src" / "lib.rs").exists())


if __name__ == "__main__":
    unittest.main()
