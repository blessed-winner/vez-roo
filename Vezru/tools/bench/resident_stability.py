"""Run a bounded resident native-host stability test on loopback only."""
from __future__ import annotations

import argparse
import ctypes
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_HOST = (ROOT / "artifacts" / "benchmarks" / "runs" / "milestone4-offline" /
                "20270102-recovery-policy" / "all-local-final-candidate" / "vezru-host-fixture.exe")
VERIFY = ROOT / "tools" / "native" / "verify.py"
BODY = bytes(range(256)) * 4096
EXPECTED = sha256(BODY).hexdigest()


def load_native_helpers():
    spec = importlib.util.spec_from_file_location("vezru_native_verify", VERIFY)
    if spec is None or spec.loader is None:
        raise RuntimeError("native verification helpers could not be loaded")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def process_thread_count(process_id: int) -> int | None:
    class ThreadEntry32(ctypes.Structure):
        _fields_ = [("dwSize", ctypes.c_uint32), ("cntUsage", ctypes.c_uint32),
                    ("th32ThreadID", ctypes.c_uint32), ("th32OwnerProcessID", ctypes.c_uint32),
                    ("tpBasePri", ctypes.c_int32), ("tpDeltaPri", ctypes.c_int32),
                    ("dwFlags", ctypes.c_uint32)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateToolhelp32Snapshot.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
    kernel.CreateToolhelp32Snapshot.restype = ctypes.c_void_p
    kernel.Thread32First.argtypes = [ctypes.c_void_p, ctypes.POINTER(ThreadEntry32)]
    kernel.Thread32First.restype = ctypes.c_int
    kernel.Thread32Next.argtypes = [ctypes.c_void_p, ctypes.POINTER(ThreadEntry32)]
    kernel.Thread32Next.restype = ctypes.c_int
    kernel.CloseHandle.argtypes = [ctypes.c_void_p]
    kernel.CloseHandle.restype = ctypes.c_int
    snapshot = kernel.CreateToolhelp32Snapshot(0x00000004, 0)
    if snapshot == ctypes.c_void_p(-1).value:
        return None
    count = 0
    entry = ThreadEntry32()
    entry.dwSize = ctypes.sizeof(entry)
    try:
        if not kernel.Thread32First(snapshot, ctypes.byref(entry)):
            return 0
        while True:
            if entry.th32OwnerProcessID == process_id:
                count += 1
            entry.dwSize = ctypes.sizeof(entry)
            if not kernel.Thread32Next(snapshot, ctypes.byref(entry)):
                break
        return count
    finally:
        kernel.CloseHandle(snapshot)


def resource_sample(process, state: Path, host, started: float, helpers) -> dict:
    memory = helpers.metrics(process)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    handles = ctypes.c_uint32()
    handle = ctypes.c_void_p(int(process._handle))
    handle_count = kernel.GetProcessHandleCount(handle, ctypes.byref(handles))
    jobs = host.call("list", scope="transfers")
    listing = jobs.get("jobs", [])
    return {
        "elapsed_seconds": round(time.monotonic() - started, 3),
        "process_id": process.pid,
        "cpu_seconds": memory.get("cpuSeconds"),
        "working_set_bytes": memory.get("workingSetBytes"),
        "private_commit_bytes": memory.get("privateCommitBytes"),
        "handle_count": int(handles.value) if handle_count else None,
        "thread_count": process_thread_count(process.pid),
        "active_worker_count": None,
        "active_permit_count": None,
        "registered_jobs": jobs.get("total"),
        "listed_job_count": len(listing),
        "pending_payload_bytes": None,
        "persistent_queue_bytes": sum(path.stat().st_size for path in state.rglob("*") if path.is_file()),
        "queue_responsive": True,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--duration-minutes", type=int, default=30)
    parser.add_argument("--sample-seconds", type=int, default=10)
    parser.add_argument("--download-period-seconds", type=int, default=60)
    parser.add_argument("--initial-idle-seconds", type=int, default=60)
    args = parser.parse_args()
    if os.name != "nt":
        raise SystemExit("this isolated resident native-host harness requires Windows")
    if not 1 <= args.duration_minutes <= 60 or not 5 <= args.sample_seconds <= 60 or not 0 <= args.initial_idle_seconds <= 600:
        raise SystemExit("duration must be 1-60 minutes and sampling must be 5-60 seconds; acceptance requires 30 minutes")
    host_exe = args.host.resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    owner = output / "owner.json"
    owner.write_text(json.dumps({"tool": "VezruResidentStability", "schema": 1}), encoding="utf-8")
    state, destination, config = output / "state", output / "files", output / "host.json"
    state.mkdir(); destination.mkdir()
    config.write_text(json.dumps({"extensionId": "a" * 32, "stateDirectory": str(state),
                                  "destinationRoot": str(destination)}), encoding="utf-8")
    samples_path = output / "samples.jsonl"
    payload_path = output / "payload.bin"
    payload_path.write_bytes(BODY)
    samples: list[dict] = []
    completed = 0
    class Fixture(BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802 - stdlib HTTP handler API
            self.send_response(200)
            self.send_header("Content-Length", str(len(BODY)))
            self.send_header("ETag", '"resident-fixture-v1"')
            self.end_headers()
            self.wfile.write(BODY)

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()
        url = f"http://127.0.0.1:{server.server_port}/resident.bin"
        module = load_native_helpers()
        host = module.NativeHost(host_exe, config)
        started = time.monotonic()
        next_download = started + args.initial_idle_seconds
        end = started + args.duration_minutes * 60
        last_pid = host.process.pid
        try:
            host.call("hello", version=1)
            while time.monotonic() < end:
                now = time.monotonic()
                if now >= next_download:
                    identifier = uuid.uuid4().hex
                    job = host.call("submit", url=url, destination=5,
                                    filename=f"resident-{completed:04d}.bin", token=identifier,
                                    deferred=False)
                    module.wait_for(host, job["id"], "Complete", seconds=30)
                    final = destination / "Archives" / f"resident-{completed:04d}.bin"
                    if not final.is_file() or sha256(final.read_bytes()).hexdigest() != EXPECTED:
                        raise AssertionError("resident loopback download failed independent SHA-256")
                    completed += 1
                    if completed % 8 == 0:
                        host.call("clearHistory")
                    next_download = time.monotonic() + args.download_period_seconds
                sample = resource_sample(host.process, state, host, started, module)
                if sample["process_id"] != last_pid:
                    raise AssertionError("resident host PID changed during one process session")
                sample["completed_downloads"] = completed
                sample["sample_timestamp_utc"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
                samples.append(sample)
                with samples_path.open("a", encoding="utf-8", newline="\n") as stream:
                    stream.write(json.dumps(sample, sort_keys=True) + "\n")
                    stream.flush()
                    os.fsync(stream.fileno())
                time.sleep(max(0.1, args.sample_seconds))
            # Keep the host alive through the boundary and persist one final
            # sample at or just beyond the requested duration.
            sample = resource_sample(host.process, state, host, started, module)
            sample["completed_downloads"] = completed
            sample["sample_timestamp_utc"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
            samples.append(sample)
            with samples_path.open("a", encoding="utf-8", newline="\n") as stream:
                stream.write(json.dumps(sample, sort_keys=True) + "\n")
                stream.flush()
                os.fsync(stream.fileno())
        finally:
            host.close()
            server.shutdown()
            server_thread.join(timeout=5)

    elapsed = time.monotonic() - started
    summary = {"schema_version": 1, "suite": "resident-native-host-loopback",
               "duration_seconds": round(elapsed, 3), "duration_target_seconds": args.duration_minutes * 60,
               "process_id": last_pid, "same_process_throughout": True, "samples": len(samples),
               "completed_downloads": completed, "payload_bytes_per_download": len(BODY),
               "payload_sha256": EXPECTED, "all_hashes_verified": completed > 0,
               "host_fixture_sha256": sha256(host_exe.read_bytes()).hexdigest(),
               "active_worker_count_observable": False, "active_permit_count_observable": False,
               "pending_payload_observable": False,
               "classification": "test-only native host fixture; production-source behavior with loopback test route",
               "status": "PASS" if elapsed >= args.duration_minutes * 60 and completed > 0 else "INCOMPLETE"}
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    return 0 if summary["status"] == "PASS" else 2


if __name__ == "__main__":
    raise SystemExit(main())
