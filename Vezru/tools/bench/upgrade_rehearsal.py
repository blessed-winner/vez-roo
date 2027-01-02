"""Offline, isolated 0.4.0 -> 0.4.1 queue upgrade and snapshot rollback."""
from __future__ import annotations

from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
OLD = ROOT / "artifacts" / "milestone4.6" / "package" / "native" / "vezru.exe"
NEW = Path(__import__("os").environ.get("VEZRU_UPGRADE_CANDIDATE", ROOT / "target" / "release" / "vezru.exe"))
BODY = bytes(range(256)) * 4096


def run(args: list[str], expected: int = 0) -> str:
    completed = subprocess.run(args, capture_output=True, text=True, timeout=60)
    if completed.returncode != expected:
        raise RuntimeError(f"local rehearsal command failed ({completed.returncode}); expected {expected}")
    return completed.stdout


def main() -> dict:
    if not OLD.is_file() or not NEW.is_file():
        raise FileNotFoundError("preserved 0.4.0 and exact 0.4.1 candidates are required")
    old_hash = sha256(OLD.read_bytes()).hexdigest()
    new_hash = sha256(NEW.read_bytes()).hexdigest()
    version_old = run([str(OLD), "--version"]).strip()
    version_new = run([str(NEW), "--version"]).strip()
    if version_old != "vezru 0.4.0" or version_new != "vezru 0.4.1":
        raise RuntimeError("preserved package versions did not match the rehearsal")

    class Fixture(BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802 - stdlib HTTP handler API
            self.send_response(200)
            self.send_header("Content-Length", str(len(BODY)))
            self.send_header("Content-Disposition", 'attachment; filename="upgrade.bin"')
            self.end_headers()
            self.wfile.write(BODY)

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vezru-upgrade-rehearsal-") as temporary:
            root = Path(temporary)
            old_state, destination = root / "old-state", root / "files"
            url = f"http://127.0.0.1:{server.server_port}/upgrade.bin?token={uuid.uuid4().hex}"
            digest = sha256(BODY).hexdigest()
            run([str(OLD), "queue", "get", "--state-dir", str(old_state), "--dir", str(destination),
                 "--sha256", digest, "--once", url])
            output = destination / "upgrade.bin"
            if not output.is_file() or sha256(output.read_bytes()).hexdigest() != digest:
                raise RuntimeError("0.4.0 completion was not independently verified")
            waiting_url = f"http://127.0.0.1:{server.server_port}/queued.bin?token={uuid.uuid4().hex}"
            run([str(OLD), "queue", "add", "--state-dir", str(old_state), "--dir", str(destination), waiting_url])
            old_rows = run([str(OLD), "queue", "list", "--state-dir", str(old_state)])
            if "Complete" not in old_rows or "Queued" not in old_rows:
                raise RuntimeError("0.4.0 isolated state did not contain completed and queued rows")

            snapshot = root / "rollback-snapshot"
            shutil.copytree(old_state, snapshot)
            upgraded = root / "upgraded-state"
            shutil.copytree(snapshot, upgraded)
            new_rows = run([str(NEW), "queue", "list", "--state-dir", str(upgraded)])
            if "Complete" not in new_rows or "Queued" not in new_rows:
                raise RuntimeError("0.4.1 did not preserve completed and queued history on upgrade")
            if sha256(output.read_bytes()).hexdigest() != digest:
                raise RuntimeError("upgrade altered the completed destination")

            rollback_state = root / "rollback-state"
            shutil.copytree(snapshot, rollback_state)
            rollback_rows = run([str(OLD), "queue", "list", "--state-dir", str(rollback_state)])
            if "Complete" not in rollback_rows or "Queued" not in rollback_rows:
                raise RuntimeError("restored pre-upgrade snapshot did not reopen under 0.4.0")
            if sha256(output.read_bytes()).hexdigest() != digest:
                raise RuntimeError("rollback altered the completed destination")
            upgraded_again = root / "re-upgraded-state"
            shutil.copytree(snapshot, upgraded_again)
            rerun_rows = run([str(NEW), "queue", "list", "--state-dir", str(upgraded_again)])
            if "Complete" not in rerun_rows or "Queued" not in rerun_rows:
                raise RuntimeError("restored snapshot did not support a second isolated upgrade")
            return {
                "scenario": "isolated-0.4.0-upgrade-snapshot-rollback-reupgrade",
                "offline_loopback_only": True,
                "old_version": version_old,
                "old_sha256": old_hash,
                "candidate_version": version_new,
                "candidate_sha256": new_hash,
                "payload_bytes": len(BODY),
                "payload_sha256": digest,
                "completed_file_preserved": True,
                "queued_row_preserved": True,
                "upgrade_opened": True,
                "rollback_method": "restore isolated pre-upgrade state snapshot; no downgrade-open attempted",
                "rollback_opened": True,
                "reupgrade_opened": True,
                "live_installation_or_registration_touched": False,
                "urls_or_tokens_recorded": False,
            }
    finally:
        server.shutdown()
        worker.join(timeout=5)
        server.server_close()


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
