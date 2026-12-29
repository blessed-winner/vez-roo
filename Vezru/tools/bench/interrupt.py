"""Measure recovery after terminating a synthetic transfer during a server stall."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time


def measure(exe, mib, deadline, settle, pause=False):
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
            tempfile.TemporaryDirectory(prefix="vezru-interrupt-") as temporary:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            root = Path(temporary)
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
            if pause:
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
                        if process.poll() is not None or time.monotonic() >= end:
                            raise RuntimeError("fixture did not reach its stall offset")
                        time.sleep(0.02)
                    if any(output.iterdir()):
                        raise RuntimeError("unfinished download populated the destination")
                    time.sleep(settle)
                    if pause:
                        started = time.perf_counter()
                        process.stdin.write(b"pause 1\n")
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
                              "pause_seconds": pause_seconds}), flush=True)
        finally:
            release.set()
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--pause", action="store_true")
    args = parser.parse_args()
    for _ in range(args.repetitions):
        choices = [(1, None, .2), (8, 1000, .2)] if args.pause else [
            (1, None, .2), (4, None, .2), (8, None, .2), (8, 1000, .2), (8, 1000, 1.2)]
        for settings in choices:
            measure(args.exe.resolve(strict=True), *settings, pause=args.pause)
