"""Exercise the opt-in Internet wrapper with loopback-only HTTP fixtures."""
from __future__ import annotations

import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tools" / "bench" / "public-internet.ps1"
CANDIDATE = Path(os.environ.get("VEZRU_CANDIDATE", ROOT / "target" / "release" / "vezru.exe"))
SIZE = 1024 * 1024
SECRET = "fixture-signed-token-must-not-be-logged"


class BudgetFixture(BaseHTTPRequestHandler):
    requests: list[str] = []
    body = bytes(range(256)) * (SIZE // 256)

    def do_GET(self):  # noqa: N802 - stdlib HTTP handler API
        type(self).requests.append(self.path)
        self.send_response(200)
        self.send_header("Content-Length", str(len(self.body)))
        self.end_headers()
        try:
            self.wfile.write(self.body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def log_message(self, *_args):
        pass


class PublicInternetBudgetTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.name != "nt":
            raise unittest.SkipTest("the production opt-in wrapper is PowerShell on Windows")
        cls.powershell = shutil.which("powershell.exe") or shutil.which("powershell")
        if not cls.powershell:
            raise unittest.SkipTest("Windows PowerShell is unavailable")
        if not CANDIDATE.is_file():
            raise AssertionError("preserved exact candidate is missing")
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), BudgetFixture)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.case_results: list[dict] = []

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "server"):
            cls.server.shutdown()
            cls.thread.join(timeout=5)
            cls.server.server_close()
        output = os.environ.get("VEZRU_BUDGET_RESULTS")
        if output and hasattr(cls, "case_results"):
            Path(output).write_text(json.dumps({
                "candidate_sha256": hashlib.sha256(CANDIDATE.read_bytes()).hexdigest(),
                "fixture_scope": "127.0.0.1 loopback", "cases": cls.case_results,
            }, indent=2) + "\n", encoding="utf-8")

    @classmethod
    def record(cls, case_id: str, assertions: list[str], observed: dict):
        cls.case_results.append({"case_id": case_id, "status": "PASS",
                                 "assertions": assertions, "observed": observed})

    def invoke(self, url: str | None, budget: int | str | None, result: Path, confirm: bool):
        args = [self.powershell, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                "-File", str(SCRIPT)]
        if url is not None:
            args += ["-Url", url]
        if budget is not None:
            args += ["-MaxBytes", str(budget)]
        args += ["-TransferMode", "Serial", "-VezruPath", str(CANDIDATE), "-ResultPath", str(result)]
        if confirm:
            args.append("-ConfirmDataUse")
        return subprocess.run(args, capture_output=True, text=True, timeout=90)

    def test_missing_confirmation_makes_no_loopback_request(self):
        BudgetFixture.requests.clear()
        with tempfile.TemporaryDirectory() as directory:
            result = Path(directory) / "records.jsonl"
            url = f"http://127.0.0.1:{self.server.server_port}/payload.bin?token={SECRET}"
            completed = self.invoke(url, SIZE, result, confirm=False)
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(BudgetFixture.requests, [])
            self.assertNotIn(SECRET, completed.stdout + completed.stderr)
            self.assertFalse(result.exists())
            self.record("B01", ["confirmation refused", "no loopback request", "no result record", "secret redacted"],
                        {"exit_code": completed.returncode, "request_count": len(BudgetFixture.requests),
                         "record_created": result.exists(), "secret_redacted": SECRET not in completed.stdout + completed.stderr})

    def test_exact_loopback_budget_completes_and_signed_query_is_redacted(self):
        BudgetFixture.requests.clear()
        with tempfile.TemporaryDirectory() as directory:
            result = Path(directory) / "records.jsonl"
            url = f"http://127.0.0.1:{self.server.server_port}/payload.bin?token={SECRET}"
            completed = self.invoke(url, SIZE, result, confirm=True)
            self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
            self.assertEqual(len(BudgetFixture.requests), 1)
            record = json.loads(result.read_text(encoding="utf-8").splitlines()[0])
            self.assertEqual(record["payloadBytes"], SIZE)
            self.assertEqual(record["budgetBytes"], SIZE)
            self.assertEqual(record["independentlyVerifiedSha256"], hashlib.sha256(BudgetFixture.body).hexdigest())
            self.assertFalse(record["urlRecorded"])
            self.assertNotIn(SECRET, completed.stdout + completed.stderr + result.read_text(encoding="utf-8"))
            self.record("B08", ["exact payload accepted", "payload SHA-256 independently matches", "payload equals budget"],
                        {"payload_bytes": record["payloadBytes"], "budget_bytes": record["budgetBytes"],
                         "sha256": record["independentlyVerifiedSha256"]})
            self.record("B30", ["signed query absent from stdout, stderr and record"],
                        {"secret_redacted": SECRET not in completed.stdout + completed.stderr + result.read_text(encoding="utf-8")})

    def test_oversized_known_response_is_rejected_without_a_result_record(self):
        BudgetFixture.requests.clear()
        with tempfile.TemporaryDirectory() as directory:
            result = Path(directory) / "records.jsonl"
            url = f"http://127.0.0.1:{self.server.server_port}/payload.bin?token={SECRET}"
            completed = self.invoke(url, SIZE - 1, result, confirm=True)
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(len(BudgetFixture.requests), 1)
            self.assertFalse(result.exists())
            self.assertNotIn(SECRET, completed.stdout + completed.stderr)
            match = re.search(r"isolated queue was retained for review at (.+?); inspect it", completed.stdout + completed.stderr)
            if match:
                owned = Path(match.group(1).strip())
                marker = owned / "owner.json"
                if marker.is_file() and not owned.is_symlink():
                    metadata = json.loads(marker.read_text(encoding="utf-8"))
                    if metadata.get("tool") == "VezruPublicBenchmark" and metadata.get("schema") == 1:
                        self.assertFalse(any(item.is_symlink() for item in owned.rglob("*")))
                        shutil.rmtree(owned)
            self.record("B09", ["known oversized response rejected", "no success record", "secret redacted"],
                        {"exit_code": completed.returncode, "request_count": len(BudgetFixture.requests),
                         "record_created": result.exists(), "secret_redacted": SECRET not in completed.stdout + completed.stderr})

    def test_missing_url_budget_zero_negative_and_overflow_are_rejected_before_network(self):
        BudgetFixture.requests.clear()
        valid = f"http://127.0.0.1:{self.server.server_port}/payload.bin"
        cases = [(None, SIZE), (valid, None), (valid, 0), (valid, -1),
                 (valid, "9223372036854775808"), ("file:///not-a-network-payload", SIZE)]
        with tempfile.TemporaryDirectory() as directory:
            for index, (url, budget) in enumerate(cases):
                result = Path(directory) / f"case-{index}.jsonl"
                completed = self.invoke(url, budget, result, confirm=True)
                self.assertNotEqual(completed.returncode, 0, (url, budget, completed.stdout, completed.stderr))
                self.assertFalse(result.exists())
                self.record(f"B{index + 2:02}", ["invalid input rejected before download", "no success record"],
                            {"exit_code": completed.returncode, "request_count": len(BudgetFixture.requests),
                             "record_created": result.exists()})
            self.assertEqual(BudgetFixture.requests, [])


if __name__ == "__main__":
    unittest.main()
