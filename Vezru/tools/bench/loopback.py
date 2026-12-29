"""Compare Windows release builds against the same deterministic HTTP payload."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--repetitions", type=int, default=5)
    args = parser.parse_args()
    if args.mib < 1 or args.repetitions < 1:
        parser.error("size and repetitions must be positive")
    exe = args.exe.resolve(strict=True)
    block = bytes(range(256)) * 4096
    size = len(block) * args.mib
    expected = hashlib.sha256()
    for _ in range(args.mib):
        expected.update(block)
    digest = expected.hexdigest()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Length", str(size))
            self.send_header("ETag", '"vezru-loopback-v1"')
            self.send_header("Content-Type", "application/octet-stream")
            self.end_headers()
            for _ in range(args.mib):
                self.wfile.write(block)

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            source = f"http://127.0.0.1:{server.server_port}/fixture.bin"
            for attempt in range(args.repetitions):
                with tempfile.TemporaryDirectory(prefix="vezru-bench-") as temporary:
                    root = Path(temporary)
                    output, state = root / "files", root / "queue"
                    common = [str(exe), "queue", f"--state-dir={state}"]
                    subprocess.run(
                        common + ["add", source, f"--dir={output}", f"--sha256={digest}"],
                        capture_output=True, check=True, timeout=30,
                    )
                    started = time.perf_counter()
                    result = subprocess.run(
                        common + ["run", "--once"], capture_output=True, check=True, timeout=180,
                    )
                    seconds = time.perf_counter() - started
                    with (output / "fixture.bin").open("rb") as saved:
                        if hashlib.file_digest(saved, "sha256").hexdigest() != digest:
                            raise RuntimeError("independent checksum failed")
                    if b"Checksum matched" not in result.stdout:
                        raise RuntimeError("queue did not confirm the checksum")
                    print(json.dumps({
                        "run": attempt + 1, "payload_bytes": size, "run_seconds": seconds,
                        "end_to_end_mib_per_second": args.mib / seconds,
                        "exe_bytes": exe.stat().st_size,
                    }), flush=True)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
