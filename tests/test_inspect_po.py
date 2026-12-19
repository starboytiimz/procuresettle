#!/usr/bin/env python3
"""Offline unit tests for scripts/inspect-po.py (issue #318)."""

from __future__ import annotations

import importlib.util
import io
import json
import subprocess
import sys
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "inspect-po.py"


def load_inspect_po_module():
    spec = importlib.util.spec_from_file_location("inspect_po", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_cli(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        capture_output=True,
        text=True,
        check=False,
    )


class _FakeHTTPResponse:
    def __init__(self, payload: dict[str, object]) -> None:
        self._raw = json.dumps(payload).encode("utf-8")

    def read(self, size: int = -1) -> bytes:
        return self._raw if size == -1 else self._raw[:size]

    def __enter__(self) -> _FakeHTTPResponse:
        return self

    def __exit__(self, exc_type, exc, tb) -> bool:
        return False


class InspectPoTests(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = load_inspect_po_module()

    def test_rejects_po_id_outside_u64_range(self) -> None:
        for bad_po_id in ("-1", str(2**64)):
            with self.subTest(po_id=bad_po_id):
                result = run_cli("--contract-id", "CTEST123", "--po-id", bad_po_id)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, "")
                self.assertIn("unsigned 64-bit integer", result.stderr)

    def test_enforces_mutual_exclusion_between_network_and_rpc_url(self) -> None:
        result = run_cli(
            "--contract-id",
            "CTEST123",
            "--po-id",
            "1",
            "--network",
            "testnet",
            "--rpc-url",
            "https://soroban-testnet.stellar.org",
        )
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("not allowed with argument", result.stderr)

    def test_rpc_passphrase_rejects_non_http_urls(self) -> None:
        for bad_url in ("ftp://example.com", "file:///etc/passwd", "ws://localhost:8000", ""):
            with self.subTest(url=bad_url):
                with self.assertRaisesRegex(ValueError, "HTTP or HTTPS"):
                    self.mod.rpc_passphrase(bad_url)

    def test_rpc_passphrase_raises_on_jsonrpc_error_response(self) -> None:
        fake_response = _FakeHTTPResponse({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601}})
        with mock.patch.object(self.mod, "urlopen", return_value=fake_response):
            with self.assertRaisesRegex(ValueError, "getNetwork failed"):
                self.mod.rpc_passphrase("https://soroban-testnet.stellar.org")

    def test_rpc_passphrase_returns_passphrase_on_valid_response(self) -> None:
        expected = "Test SDF Network ; September 2015"
        fake_response = _FakeHTTPResponse(
            {"jsonrpc": "2.0", "id": 1, "result": {"passphrase": expected}}
        )
        with mock.patch.object(self.mod, "urlopen", return_value=fake_response) as mock_urlopen:
            passphrase = self.mod.rpc_passphrase("https://soroban-testnet.stellar.org")

        self.assertEqual(passphrase, expected)
        request_arg = mock_urlopen.call_args.args[0]
        self.assertEqual(request_arg.full_url, "https://soroban-testnet.stellar.org")
        self.assertEqual(request_arg.get_header("Content-type"), "application/json")
        self.assertEqual(json.loads(request_arg.data.decode("utf-8"))["method"], "getNetwork")

    def test_main_happy_path_queries_header_and_all_lines(self) -> None:
        header = {"po_id": 42, "status": "Open", "line_ids": [1, 2]}
        line_1 = {"line_id": 1, "ordered_quantity": 10}
        line_2 = {"line_id": 2, "ordered_quantity": 5}

        responses = [
            subprocess.CompletedProcess([], 0, stdout=json.dumps(header)),
            subprocess.CompletedProcess([], 0, stdout=json.dumps(line_1)),
            subprocess.CompletedProcess([], 0, stdout=json.dumps(line_2)),
        ]
        stdout_buf = io.StringIO()
        stderr_buf = io.StringIO()

        argv = ["inspect-po.py", "--contract-id", "CTESTCONTRACT", "--po-id", "42"]
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.object(self.mod.subprocess, "run", side_effect=responses) as mock_run,
            redirect_stdout(stdout_buf),
            redirect_stderr(stderr_buf),
        ):
            rc = self.mod.main()

        self.assertEqual(rc, 0)
        self.assertEqual(stderr_buf.getvalue(), "")
        self.assertEqual(
            json.loads(stdout_buf.getvalue()),
            {"header": header, "lines": [line_1, line_2]},
        )
        self.assertEqual(mock_run.call_count, 3)
        cmds = [call.args[0] for call in mock_run.call_args_list]
        self.assertIn("get_po", cmds[0])
        self.assertIn("--network", cmds[0])
        self.assertIn("local", cmds[0])
        self.assertEqual(cmds[1][-5:], ["get_line", "--po_id", "42", "--line_id", "1"])
        self.assertEqual(cmds[2][-5:], ["get_line", "--po_id", "42", "--line_id", "2"])

    def test_main_happy_path_with_rpc_url_passes_resolved_passphrase(self) -> None:
        header = {"po_id": 0, "line_ids": []}
        stdout_buf = io.StringIO()
        argv = [
            "inspect-po.py",
            "--contract-id",
            "CTESTCONTRACT",
            "--po-id",
            "0",
            "--rpc-url",
            "http://127.0.0.1:8000/soroban/rpc",
        ]
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.object(self.mod, "rpc_passphrase", return_value="Standalone Network"),
            mock.patch.object(
                self.mod.subprocess,
                "run",
                return_value=subprocess.CompletedProcess([], 0, stdout=json.dumps(header)),
            ) as mock_run,
            redirect_stdout(stdout_buf),
        ):
            rc = self.mod.main()

        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(stdout_buf.getvalue()), {"header": header, "lines": []})
        cmd = mock_run.call_args.args[0]
        self.assertIn("--rpc-url", cmd)
        self.assertIn("http://127.0.0.1:8000/soroban/rpc", cmd)
        self.assertIn("--network-passphrase", cmd)
        self.assertIn("Standalone Network", cmd)

    def test_main_returns_one_on_called_process_error(self) -> None:
        argv = ["inspect-po.py", "--contract-id", "CTESTCONTRACT", "--po-id", "7"]
        stdout_buf = io.StringIO()
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.object(
                self.mod.subprocess,
                "run",
                side_effect=subprocess.CalledProcessError(1, ["stellar"]),
            ),
            redirect_stdout(stdout_buf),
        ):
            rc = self.mod.main()

        self.assertEqual(rc, 1)
        self.assertEqual(stdout_buf.getvalue(), "")

    def test_main_returns_one_on_malformed_json_output(self) -> None:
        argv = ["inspect-po.py", "--contract-id", "CTESTCONTRACT", "--po-id", "7"]
        stdout_buf = io.StringIO()
        stderr_buf = io.StringIO()
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.object(
                self.mod.subprocess,
                "run",
                return_value=subprocess.CompletedProcess([], 0, stdout="{not-valid-json"),
            ),
            redirect_stdout(stdout_buf),
            redirect_stderr(stderr_buf),
        ):
            rc = self.mod.main()

        self.assertEqual(rc, 1)
        self.assertEqual(stdout_buf.getvalue(), "")
        self.assertIn("Cannot inspect PO 7:", stderr_buf.getvalue())

    def test_main_returns_one_when_rpc_passphrase_fails(self) -> None:
        argv = [
            "inspect-po.py",
            "--contract-id",
            "CTESTCONTRACT",
            "--po-id",
            "9",
            "--rpc-url",
            "ftp://invalid.example",
        ]
        stderr_buf = io.StringIO()
        with mock.patch.object(sys, "argv", argv), redirect_stderr(stderr_buf):
            rc = self.mod.main()

        self.assertEqual(rc, 1)
        self.assertIn("Cannot inspect PO 9:", stderr_buf.getvalue())


if __name__ == "__main__":
    unittest.main()
