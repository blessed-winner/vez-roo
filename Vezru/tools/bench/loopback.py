"""Compare Windows release builds against the same deterministic HTTP payload."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import time


class MemoryCounters(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
        (field, ctypes.c_size_t) for field in (
            "peak_working_set", "working_set", "quota_peak_paged", "quota_paged",
            "quota_peak_nonpaged", "quota_nonpaged", "pagefile", "peak_pagefile",
        )
    ]


class IoCounters(ctypes.Structure):
    _fields_ = [(field, ctypes.c_uint64) for field in (
        "read_ops", "write_ops", "other_ops", "read_bytes", "write_bytes", "other_bytes",
    )]


def process_metrics(process, live=False):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    memory = MemoryCounters()
    memory.size = ctypes.sizeof(memory)
    io = IoCounters()
    handle = wintypes.HANDLE(int(process._handle))
    metrics = {}
    if kernel.K32GetProcessMemoryInfo(handle, ctypes.byref(memory), memory.size):
        metrics["peak_working_set_bytes"] = memory.peak_working_set
        if live:
            metrics["working_set_bytes"] = memory.working_set
    if kernel.GetProcessIoCounters(handle, ctypes.byref(io)):
        metrics.update({name: getattr(io, name) for name, _kind in io._fields_})
    created, exited, system, user = (ctypes.c_uint64() for _ in range(4))
    if kernel.GetProcessTimes(handle, ctypes.byref(created), ctypes.byref(exited),
                              ctypes.byref(system), ctypes.byref(user)):
        metrics["cpu_seconds"] = (system.value + user.value) / 10_000_000
    return metrics


def idle_owner(exe, repetitions):
    for run in range(repetitions):
        with tempfile.TemporaryDirectory(prefix="vezru-idle-") as temporary:
            state = Path(temporary) / "state"
            with subprocess.Popen([str(exe), str(state)], stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE) as process:
                if process.stdout.readline().strip() != b"Idle owner ready":
                    _, stderr = process.communicate(timeout=10)
                    raise RuntimeError(stderr.decode(errors="replace"))
                before = process_metrics(process, live=True)
                time.sleep(1)
                after = process_metrics(process, live=True)
                if "cpu_seconds" in before and "cpu_seconds" in after:
                    after["one_second_idle_cpu"] = after["cpu_seconds"] - before["cpu_seconds"]
                process.communicate(timeout=10)
                if process.returncode:
                    raise RuntimeError("example did not exit successfully")
                print(json.dumps({"run": run + 1, **after}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--repetitions", type=int, default=5)
    parser.add_argument("--jobs", type=int, choices=(1, 2), default=1)
    parser.add_argument("--idle-owner", action="store_true",
                        help="measure the idle_queue example instead of transferring files")
    parser.add_argument("--policy", action="append", default=[], metavar="MIB[:MS][:pre]",
                        help="compare several checkpoint policies in rotated order")
    args = parser.parse_args()
    if args.mib < 1 or args.repetitions < 1:
        parser.error("size and repetitions must be positive")
    exe = args.exe.resolve(strict=True)
    if args.idle_owner:
        idle_owner(exe, args.repetitions)
        return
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
            policies = args.policy or [None]
            order = [(attempt, policies[(index + attempt) % len(policies)])
                     for attempt in range(args.repetitions) for index in range(len(policies))]
            for attempt, policy in order:
                with tempfile.TemporaryDirectory(prefix="vezru-bench-") as temporary:
                    root = Path(temporary)
                    output, state = root / "files", root / "queue"
                    common = [str(exe), "queue", f"--state-dir={state}"]
                    names = [f"fixture-{job}.bin" for job in range(args.jobs)]
                    for name in names:
                        source = f"http://127.0.0.1:{server.server_port}/{name}"
                        submission = subprocess.run(
                            common + ["add", source, f"--dir={output}", f"--sha256={digest}"],
                            capture_output=True, timeout=30,
                        )
                        if submission.returncode:
                            raise RuntimeError(submission.stderr.decode(errors="replace"))
                    started = time.perf_counter()
                    options = []
                    if policy:
                        size_arg, time_arg, verification = (policy.split(":") + ["", ""])[:3]
                        options = [f"--checkpoint-mib={size_arg}"]
                        if time_arg:
                            options.append(f"--checkpoint-max-ms={time_arg}")
                        if verification == "pre":
                            options.append("--verify-before-policy")
                    with subprocess.Popen(common + ["run", "--once"] + options,
                                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
                        try:
                            stdout, stderr = process.communicate(timeout=180)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.communicate()
                            raise
                        if process.returncode:
                            raise RuntimeError(stderr.decode(errors="replace"))
                        metrics = process_metrics(process)
                    for line in stdout.decode(errors="replace").splitlines():
                        if line.strip().startswith("Work: "):
                            for field in line.split(": ")[1].split():
                                key, value = field.split("=")
                                metrics[key] = metrics.get(key, 0) + int(value)
                    seconds = time.perf_counter() - started
                    for name in names:
                        with (output / name).open("rb") as saved:
                            if hashlib.file_digest(saved, "sha256").hexdigest() != digest:
                                raise RuntimeError("independent checksum failed")
                    if stdout.count(b"Checksum matched") != args.jobs:
                        raise RuntimeError("queue did not confirm the checksum")
                    print(json.dumps({
                        "run": attempt + 1, "payload_bytes": size * args.jobs, "run_seconds": seconds,
                        "end_to_end_mib_per_second": args.mib * args.jobs / seconds,
                        "exe_bytes": exe.stat().st_size,
                        "checkpoint_policy": policy,
                        **metrics,
                    }), flush=True)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
