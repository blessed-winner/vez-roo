"""Measure recovery after terminating a synthetic transfer during a server stall."""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import sqlite3
import shutil
import subprocess
import tempfile
import threading
import time
import uuid


@contextmanager
def owned_temporary(prefix):
    base = Path(os.environ.get("VEZRU_BENCH_TEMP", tempfile.gettempdir())).resolve(strict=True)
    if not base.is_dir() or base.is_symlink():
        raise RuntimeError("benchmark temporary base is not a normal directory")
    root = Path(tempfile.mkdtemp(prefix=prefix, dir=base)).resolve(strict=True)
    marker = root / "owner.json"
    marker.write_text(json.dumps({"tool": "VezruBenchmarkToolkit", "schema": 1,
                                  "run": uuid.uuid4().hex}), encoding="utf-8")
    try:
        yield root
    finally:
        try:
            ownership = json.loads(marker.read_text(encoding="utf-8"))
            if ownership.get("tool") != "VezruBenchmarkToolkit" or ownership.get("schema") != 1:
                raise RuntimeError("temporary ownership marker changed; retaining the directory")
            if root.parent != base or root.is_symlink():
                raise RuntimeError("temporary directory moved or became a reparse point")
            if any(item.is_symlink() for item in root.rglob("*")):
                raise RuntimeError("temporary directory contains a reparse point; retaining it")
            shutil.rmtree(root)
        except (OSError, RuntimeError, ValueError) as error:
            print(json.dumps({"temporary_cleanup": "retained", "reason": str(error)}), flush=True)


def measure(exe, mib, deadline, settle, pause=False, cancel=False):
    unit = 1024 * 1024
    payload = bytes(range(256)) * (10 * unit // 256)
    cut = 7 * unit
    release = threading.Event()
    requests = []

    class Fixture(BaseHTTPRequestHandler):
        def do_GET(self):
            value = self.headers.get("Range")
            offset = int(value.removeprefix("bytes=").removesuffix("-")) if value else 0
            first = not requests
            requests.append(offset)
            self.send_response(206 if offset else 200)
            self.send_header("ETag", '"interrupt-fixture"')
            self.send_header("Content-Length", str(len(payload) - offset))
            if offset:
                self.send_header("Content-Range", f"bytes {offset}-{len(payload)-1}/{len(payload)}")
            self.end_headers()
            self.wfile.write(payload[offset:cut] if first else payload[offset:])
            if first:
                release.wait(20)

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server, \
        owned_temporary("vezru-interrupt-") as root:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            source = f"http://127.0.0.1:{server.server_port}/kill.bin"
            state = root / "state"
            output = root / "files"
            common = [str(exe), f"--state-dir={state}"]
            digest = hashlib.sha256(payload).hexdigest()
            subprocess.run(common + ["add", source, f"--dir={output}", f"--sha256={digest}"],
                           check=True, capture_output=True, timeout=30)
            options = [f"--checkpoint-mib={mib}"]
            if deadline:
                options.append(f"--checkpoint-max-ms={deadline}")
            if pause or cancel:
                options.append("--interactive")
            pause_seconds = None
            drained = False
            with subprocess.Popen(common + ["run", "--once"] + options,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE) as process:
                try:
                    end = time.monotonic() + 15
                    while True:
                        staged = list((state / "staging").glob("*/payload.part"))
                        if any(path.stat().st_size == cut for path in staged):
                            break
                        if process.poll() is not None:
                            stdout, stderr = process.communicate(timeout=5)
                            raise RuntimeError("fixture process exited before its stall offset: " +
                                               stderr.decode(errors="replace")[-800:])
                        if time.monotonic() >= end:
                            sizes = [path.stat().st_size for path in staged if path.exists()]
                            raise RuntimeError(f"fixture did not reach its stall offset; requests={requests}, staged_sizes={sizes}")
                        time.sleep(0.02)
                    if any(output.iterdir()):
                        raise RuntimeError("unfinished download populated the destination")
                    time.sleep(settle)
                    if pause or cancel:
                        started = time.perf_counter()
                        process.stdin.write(b"cancel 1\n" if cancel else b"pause 1\n")
                        process.stdin.flush()
                        process.communicate(timeout=15)
                        drained = True
                        pause_seconds = time.perf_counter() - started
                finally:
                    if process.poll() is None:
                        process.kill()
                    if not drained:
                        process.communicate(timeout=15)
            release.set()
            if cancel:
                report = subprocess.check_output(common + ["status", "1"], timeout=30, text=True)
                if "Canceled" not in report or (output.exists() and any(output.iterdir())):
                    raise RuntimeError("canceled transfer published a final file or did not persist canceled state")
                staged = list((state / "staging").glob("*/payload.part"))
                if not staged or staged[0].stat().st_size <= 0:
                    raise RuntimeError("canceled transfer did not retain its owned partial payload")
                received_bytes = staged[0].stat().st_size
                subprocess.run(common + ["discard", "1"], check=True, capture_output=True, timeout=30)
                if any((state / "staging").glob("*/payload.part")):
                    raise RuntimeError("discard did not remove the canceled job's owned staging")
                print(json.dumps({"scenario":"cancel-and-explicit-discard","received_bytes":received_bytes,
                                  "destination_empty":True,"staging_discarded":True,"pause_seconds":pause_seconds}), flush=True)
                return
            report = subprocess.check_output(common + ["status", "1"], timeout=30, text=True)
            durable = int(re.search(r"Durable: (\d+)", report)[1])
            if pause:
                if "Paused" not in report:
                    raise RuntimeError("pause intent did not persist")
                subprocess.check_call(common + ["resume", "1"], timeout=30, stdout=subprocess.DEVNULL)
            result = subprocess.check_output(common + ["run", "--once"], timeout=90, text=True)
            if "Checksum matched" not in result or requests != [0, durable]:
                raise RuntimeError("range recovery did not match the durable prefix")
            with (output / "kill.bin").open("rb") as file:
                if hashlib.file_digest(file, "sha256").hexdigest() != digest:
                    raise RuntimeError("independent checksum failed")
            print(json.dumps({"batch_mib": mib, "max_ms": deadline, "settle_s": settle,
                              "written": cut, "reused": durable, "refetched": cut - durable,
                              "fetched_after_restart": len(payload) - durable,
                              "pause_seconds": pause_seconds,
                              "final_sha256_matched": True}), flush=True)
        finally:
            release.set()
            server.shutdown()
            worker.join()


def measure_adaptive(exe, mib, percent, output_path=None):
    unit = 1024 * 1024
    payload = bytes(range(256)) * (mib * unit // 256)
    expected = hashlib.sha256(payload).hexdigest()
    fast = threading.Event()
    gate = threading.Event()
    release_gate = threading.Event()
    abort_initial = threading.Event()
    requests = []
    served = [0]
    served_lock = threading.Lock()

    class Fixture(BaseHTTPRequestHandler):
        def do_GET(self):
            span = self.headers.get("Range")
            if span:
                first, last = span.removeprefix("bytes=").split("-", 1)
                start = int(first)
                end = min(int(last), len(payload) - 1) if last else len(payload) - 1
            else:
                start, end = 0, len(payload) - 1
            requests.append((start, end, span))
            self.send_response(206 if span else 200)
            self.send_header("ETag", '"adaptive-kill-fixture"')
            self.send_header("Content-Length", str(end - start + 1))
            if span:
                self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            self.end_headers()
            position = start
            try:
                while position <= end:
                    amount = min(64 * 1024, end - position + 1)
                    self.wfile.write(payload[position:position + amount])
                    with served_lock:
                        served[0] += amount
                    self.wfile.flush()
                    position += amount
                    if served[0] >= gate_target:
                        gate.set()
                    if gate.is_set() and not fast.is_set():
                        release_gate.wait(20)
                        if abort_initial.is_set():
                            return
                    if not fast.is_set():
                        time.sleep(0.025)
            except OSError:
                pass

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server, \
        owned_temporary("vezru-adaptive-kill-") as root:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            source = f"http://127.0.0.1:{server.server_port}/adaptive-kill.bin"
            state, output = root / "state", root / "files"
            common = [str(exe), f"--state-dir={state}"]
            subprocess.run(common + ["add", source, f"--dir={output}", f"--sha256={expected}"],
                           check=True, capture_output=True, timeout=30)
            target = (len(payload) * percent + 99) // 100
            gate_target = target
            database = state / "queue.sqlite3"

            def durable_bytes():
                connection = None
                try:
                    uri = database.resolve().as_uri() + "?mode=ro"
                    connection = sqlite3.connect(uri, uri=True, timeout=0.1)
                    return connection.execute(
                        "SELECT COALESCE(SUM(size), 0) FROM blocks WHERE job=1"
                    ).fetchone()[0]
                except sqlite3.Error:
                    return 0
                finally:
                    if connection is not None:
                        connection.close()

            with subprocess.Popen(common + ["run", "--once", "--transfer-mode=adaptive"],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE) as process:
                # Large recovery fixtures are intentionally throttled so the
                # process can be stopped at a deterministic durable boundary.
                # A 30 second gate deadline is too short for 512 MiB runs.
                end = time.monotonic() + 180
                try:
                    end = time.monotonic() + 180
                    while not gate.wait(0.05):
                        if process.poll() is not None or time.monotonic() >= end:
                            stderr = process.stderr.read().decode(errors="replace") if process.poll() is not None else "timeout"
                            raise RuntimeError(f"adaptive transfer did not reach the gated {percent}% payload point: {stderr}")
                    time.sleep(0.5)
                    durable_before_kill = durable_bytes()
                    # Multiple already-dispatched ranges can cross the fixture
                    # gate before the coordinator observes a checkpoint. Accept
                    # at most four durable blocks of lead-in for a 1 MiB block
                    # writer; larger gaps still indicate that the intended
                    # recovery boundary was not exercised.
                    if durable_before_kill + 4 * unit < target:
                        with served_lock:
                            sent = served[0]
                        raise RuntimeError(f"gated data was not close to a durable checkpoint (durable={durable_before_kill}, target={target}, sent={sent})")
                    with served_lock:
                        sent_before_kill = served[0]
                    if output.exists() and any(output.iterdir()):
                        raise RuntimeError("unfinished adaptive transfer populated the final destination")
                finally:
                    if process.poll() is None:
                        process.kill()
                    process.communicate(timeout=15)
                    abort_initial.set()
                    release_gate.set()

            fast.set()
            recovered = subprocess.run(common + ["run", "--once", "--transfer-mode=adaptive"],
                                       capture_output=True, text=True, timeout=120)
            if recovered.returncode or "Checksum matched" not in recovered.stdout:
                raise RuntimeError("adaptive restart failed: " + recovered.stderr)
            saved = output / "adaptive-kill.bin"
            if hashlib.file_digest(saved.open("rb"), "sha256").hexdigest() != expected:
                raise RuntimeError("adaptive recovered file failed independent SHA-256")
            status = subprocess.check_output(common + ["status", "1"], timeout=30, text=True)
            durable = int(re.search(r"Durable: (\d+)", status)[1])
            with served_lock:
                total_server_bytes = served[0]
            sample = {
                "scenario": "adaptive-process-termination-and-recovery",
                "target_percent": percent,
                "payload_bytes": len(payload),
                "durable_at_termination_bytes": durable_before_kill,
                "sent_at_termination_bytes": sent_before_kill,
                "durable_after_recovery_bytes": durable,
                "server_payload_bytes_total": total_server_bytes,
                "duplicate_server_payload_bytes": max(0, total_server_bytes - len(payload)),
                "range_requests": sum(item[2] is not None for item in requests),
                "final_sha256_matched": True,
            }
            print(json.dumps(sample), flush=True)
            if output_path:
                output_path.parent.mkdir(parents=True, exist_ok=True)
                with output_path.open("a", encoding="utf-8") as raw:
                    raw.write(json.dumps(sample) + "\n")
            return sample
        finally:
            fast.set()
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--pause", action="store_true")
    parser.add_argument("--cancel", action="store_true",
                        help="cancel an isolated stalled transfer, assert no publication, then explicitly discard it")
    parser.add_argument("--adaptive", action="store_true",
                        help="forcefully stop and recover adaptive ranges at selected durable percentages")
    parser.add_argument("--mib", type=int, default=16)
    parser.add_argument("--percent", type=int, action="append", choices=(10, 25, 50, 70, 90, 95),
                        help="adaptive durable stop point; defaults to 10, 50, 70 and 95")
    parser.add_argument("--raw-jsonl", type=Path,
                        help="append each successful adaptive recovery sample")
    args = parser.parse_args()
    if args.pause and args.cancel:
        parser.error("--pause and --cancel are separate scenarios")
    if args.adaptive:
        points = args.percent or [10, 50, 70, 95]
        if args.mib < 9 or args.repetitions < 1:
            parser.error("adaptive recovery needs a file of at least 9 MiB and positive repetitions")
        for repetition in range(args.repetitions):
            for percent in points:
                measure_adaptive(args.exe.resolve(strict=True), args.mib, percent, args.raw_jsonl)
        raise SystemExit(0)
    for _ in range(args.repetitions):
        if args.cancel:
            measure(args.exe.resolve(strict=True), 1, None, .2, cancel=True)
            continue
        choices = [(1, None, .2), (8, 1000, .2)] if args.pause else [
            (1, None, .2), (4, None, .2), (8, None, .2), (8, 1000, .2), (8, 1000, 1.2)]
        for settings in choices:
            measure(args.exe.resolve(strict=True), *settings, pause=args.pause)
