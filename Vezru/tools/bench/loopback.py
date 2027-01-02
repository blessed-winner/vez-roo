"""Compare Windows release builds against the same deterministic HTTP payload."""

import argparse
import http.client
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import platform
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid


def rolling_replacements_during_stall(request_timeline):
    """Count replacement dispatches proven by an intervening range completion.

    A second request launched only to begin acceleration is not a rolling
    replacement. A replacement must follow another range's completion and
    begin before the deliberately stalled range itself completes.
    """
    replacements = 0
    for stalled in request_timeline:
        stall_start = stalled.get("body_stall_start_ms")
        stall_end = stalled.get("body_stall_end_ms")
        stall_complete = stalled.get("complete_ms")
        if stall_start is None or stall_end is None or stall_complete is None:
            continue
        deadline = min(stall_end, stall_complete)
        for predecessor in request_timeline:
            predecessor_complete = predecessor.get("complete_ms")
            if (predecessor is stalled or not predecessor.get("range")
                    or predecessor_complete is None
                    or predecessor_complete < stall_start
                    or predecessor_complete >= deadline):
                continue
            if any(
                event is not stalled and event is not predecessor
                and event.get("range")
                and predecessor_complete < event["dispatch_ms"] < deadline
                for event in request_timeline
            ):
                replacements += 1
    return replacements


@contextmanager
def owned_temporary(prefix):
    base = Path(os.environ.get("VEZRU_BENCH_TEMP", tempfile.gettempdir())).resolve(strict=True)
    if not base.is_dir() or base.is_symlink():
        raise RuntimeError("benchmark temporary base is not a normal directory")
    # tempfile.mkdtemp applies mode 0700. On managed Windows workspaces this
    # can create an ACL the current process cannot subsequently resolve. Use
    # an unpredictable name and ordinary inherited ACLs instead.
    for _ in range(8):
        root = base / f"{prefix}{uuid.uuid4().hex}"
        try:
            root.mkdir()
            break
        except FileExistsError:
            continue
    else:
        raise RuntimeError("could not allocate a unique benchmark directory")
    root = root.resolve(strict=True)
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
            children = list(root.rglob("*"))
            if any(item.is_symlink() for item in children):
                raise RuntimeError("temporary directory contains a reparse point; retaining it")
            shutil.rmtree(root)
        except (OSError, RuntimeError, ValueError) as error:
            print(json.dumps({"temporary_cleanup": "retained", "reason": str(error)}), flush=True)


class MemoryCounters(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
        (field, ctypes.c_size_t) for field in (
            "peak_working_set", "working_set", "quota_peak_paged", "quota_paged",
            "quota_peak_nonpaged", "quota_nonpaged", "pagefile", "peak_pagefile", "private_usage",
        )
    ]


class IoCounters(ctypes.Structure):
    _fields_ = [(field, ctypes.c_uint64) for field in (
        "read_ops", "write_ops", "other_ops", "read_bytes", "write_bytes", "other_bytes",
    )]


def cpu_seconds_from_ticks(kernel_ticks, user_ticks):
    """Convert Windows FILETIME 100 ns ticks into separate CPU seconds."""
    return kernel_ticks / 10_000_000, user_ticks / 10_000_000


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
            metrics["private_commit_bytes"] = memory.private_usage
    if kernel.GetProcessIoCounters(handle, ctypes.byref(io)):
        metrics.update({name: getattr(io, name) for name, _kind in io._fields_})
    created, exited, system, user = (ctypes.c_uint64() for _ in range(4))
    kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(ctypes.c_uint64)] * 4
    kernel.GetProcessTimes.restype = wintypes.BOOL
    if kernel.GetProcessTimes(handle, ctypes.byref(created), ctypes.byref(exited),
                              ctypes.byref(system), ctypes.byref(user)):
        kernel_seconds, user_seconds = cpu_seconds_from_ticks(system.value, user.value)
        metrics["cpu_kernel_seconds"] = kernel_seconds
        metrics["cpu_user_seconds"] = user_seconds
        metrics["cpu_seconds"] = kernel_seconds + user_seconds
    return metrics


def sample_memory(process, stop, samples):
    while not stop.is_set() and process.poll() is None:
        sample = process_metrics(process, live=True)
        if sample:
            samples.append(sample)
        stop.wait(0.1)


def max_request_overlap(events):
    intervals = []
    for event in events:
        if event.get("dispatch_ms") is not None and event.get("complete_ms") is not None:
            intervals.append((event["dispatch_ms"], 1))
            intervals.append((event["complete_ms"], -1))
    active = maximum = 0
    for _at, delta in sorted(intervals, key=lambda item: (item[0], item[1])):
        active += delta
        maximum = max(maximum, active)
    return maximum


def max_job_range_overlap(events):
    by_resource = {}
    for event in events:
        if event.get("range_start") is not None:
            by_resource.setdefault(event.get("resource_id"), []).append(event)
    return max((max_request_overlap(resource_events)
                for resource_events in by_resource.values()), default=0)


CALIBRATION_BYTES = 16 * 1024 * 1024
RATE_BURST_BYTES = 256 * 1024
RATE_CHUNK_BYTES = 256 * 1024


def _limit(value, elapsed, burst):
    return value * 1024 * 1024 * elapsed + burst


def calibration_expected(args, request_counts):
    per_response = args.origin_rate_mib or ([args.rate_mib] * args.origins if args.rate_mib else None)
    origin_caps = args.origin_cap_mib
    candidates = []
    if per_response:
        rate = sum(per_response[index] * request_counts[index] for index in range(args.origins))
        candidates.append((rate, RATE_BURST_BYTES * sum(request_counts)))
    if origin_caps:
        rate = sum(origin_caps)
        candidates.append((rate, RATE_BURST_BYTES * args.origins))
    if args.shared_rate_mib:
        candidates.append((args.shared_rate_mib, RATE_BURST_BYTES))
    if not candidates:
        return None, None
    return min(candidates, key=lambda item: (item[0], item[1]))


def rate_at_schedule(schedule, elapsed_ms, default_rate):
    """Return the latest shared rate in an ordered monotonic-time schedule."""
    selected = default_rate
    for switch_ms, rate in schedule:
        if elapsed_ms < switch_ms:
            break
        selected = rate
    return selected


def parse_shared_rate_schedule(raw):
    if not raw:
        return None
    try:
        schedule = [(int(elapsed), float(rate)) for elapsed, rate in
                    (entry.split(":", 1) for entry in raw.split(","))]
    except (ValueError, TypeError) as error:
        raise ValueError("expected ordered elapsed_ms:MiB/s entries") from error
    if (not schedule or schedule[0][0] != 0
            or any(elapsed < 0 or rate <= 0 for elapsed, rate in schedule)
            or any(left[0] >= right[0] for left, right in zip(schedule, schedule[1:]))):
        raise ValueError("schedule must start at 0, use positive rates, and strictly increase in time")
    return schedule


def calibrate_origins(servers, args, size):
    distributions = [(1,) * len(servers), (2,) * len(servers), (4,) * len(servers)]
    if len(servers) == 2:
        distributions.extend(((1, 2), (2, 1), (1, 4), (4, 1)))
    matrix = []

    for distribution in distributions:
        jobs = [(origin_id, request_id, server)
                for origin_id, count in enumerate(distribution)
                for request_id in range(count)
                for server in (servers[origin_id],)]
        barrier = threading.Barrier(len(jobs))
        results = []
        lock = threading.Lock()
        started = time.monotonic()

        def fetch(origin_id, request_id, server):
            connection = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=90)
            try:
                connection.connect()
                barrier.wait(timeout=15)
                request_started = time.monotonic()
                connection.request("GET", f"/calibration-{origin_id}-{request_id}", headers={
                    "Accept-Encoding": "identity",
                    "X-Vezru-Calibration-Bytes": str(min(size, CALIBRATION_BYTES)),
                })
                response = connection.getresponse()
                body = 0
                while chunk := response.read(256 * 1024):
                    body += len(chunk)
                request_finished = time.monotonic()
                with lock:
                    results.append({"origin_id": origin_id, "request_id": request_id,
                                    "status": response.status, "bytes": body,
                                    "started": request_started, "finished": request_finished})
            finally:
                connection.close()

        threads = [threading.Thread(target=fetch, args=job) for job in jobs]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=120)
            if thread.is_alive():
                raise RuntimeError(f"Concurrent calibration did not finish for requests per origin {distribution}.")
        elapsed = time.monotonic() - started
        if any(item["status"] != 200 or item["bytes"] != min(size, CALIBRATION_BYTES)
               for item in results):
            raise RuntimeError(f"Calibration response failed for request distribution {distribution}.")
        per_origin = []
        per_origin_bounds = []
        for origin_id in range(len(servers)):
            origin_results = [item for item in results if item["origin_id"] == origin_id]
            payload = sum(item["bytes"] for item in origin_results)
            origin_elapsed = max(item["finished"] for item in origin_results) - min(
                item["started"] for item in origin_results)
            observed_origin = payload / 1048576 / origin_elapsed
            per_origin.append(observed_origin)
            per_response = (args.origin_rate_mib[origin_id] if args.origin_rate_mib
                            else args.rate_mib)
            origin_cap = args.origin_cap_mib[origin_id] if args.origin_cap_mib else None
            origin_candidates = []
            if per_response:
                origin_candidates.append((per_response * distribution[origin_id],
                                          RATE_BURST_BYTES * distribution[origin_id]))
            if origin_cap:
                origin_candidates.append((origin_cap, RATE_BURST_BYTES))
            expected_origin, origin_burst = (min(origin_candidates, key=lambda item: (item[0], item[1]))
                                             if origin_candidates else (None, None))
            per_origin_bounds.append({"origin_id": origin_id, "expected_mib_s": expected_origin,
                                      "observed_mib_s": observed_origin,
                                      "within_5_percent": (None if expected_origin is None or args.shared_rate_mib
                                                           else abs(observed_origin - expected_origin) <= expected_origin * 0.05),
                                      "upper_envelope_ok": (expected_origin is None or
                                          payload <= _limit(expected_origin, origin_elapsed,
                                                            origin_burst) + 4096)})
        total_bytes = sum(item["bytes"] for item in results)
        aggregate = total_bytes / 1048576 / elapsed
        expected, burst = calibration_expected(args, distribution)
        global_elapsed = max(item["finished"] for item in results) - min(item["started"] for item in results)
        aggregate = total_bytes / 1048576 / global_elapsed
        envelope_ok = True if expected is None else total_bytes <= _limit(expected, global_elapsed, burst) + 4096
        balanced = len(set(distribution)) == 1
        within_rate = (True if expected is None or not balanced else
                       abs(aggregate - expected) <= expected * 0.05)
        row = {"requests_per_origin": list(distribution), "seconds": elapsed,
               "configured_aggregate_mib_s": expected, "observed_aggregate_mib_s": aggregate,
               "observed_per_origin_mib_s": per_origin, "per_origin_checks": per_origin_bounds,
               "payload_bytes": total_bytes,
               "burst_allowance_bytes": burst, "rate_envelope_ok": envelope_ok,
               "within_5_percent": within_rate, "request_results": sorted(
                   results, key=lambda item: (item["origin_id"], item["request_id"]))}
        matrix.append(row)
        if not envelope_ok:
            raise RuntimeError(f"Rate envelope violated at distribution {distribution}: "
                               f"{total_bytes} bytes > rate*time + {burst} burst bytes.")
        if any(item["upper_envelope_ok"] is False for item in per_origin_bounds):
            raise RuntimeError(f"Origin cap envelope violated at distribution {distribution}.")
        if not args.shared_rate_mib and any(item["within_5_percent"] is False
                                            for item in per_origin_bounds):
            raise RuntimeError(f"Per-origin calibration outside 5% at distribution {distribution}.")
        if expected is not None and balanced and not within_rate:
            raise RuntimeError(f"Concurrent calibration outside 5%: expected {expected:g} MiB/s, "
                               f"measured {aggregate:.2f} MiB/s at distribution {distribution}; "
                               f"per-origin={per_origin!r}; elapsed={global_elapsed:.3f}s; "
                               f"requests={[(item['origin_id'], round(item['finished'] - item['started'], 3)) for item in results]!r}.")
    return {"local_only": True, "calibration_bytes_per_request": min(size, CALIBRATION_BYTES),
            "fixture_version": 2, "cap_semantics": {
                "per_request_mib_s": args.rate_mib or None,
                "legacy_origin_rate_is_per_request": args.origin_rate_mib,
                "aggregate_per_origin_mib_s": args.origin_cap_mib,
                "shared_cross_origin_mib_s": args.shared_rate_mib or None,
                "burst_bytes_per_limiter": RATE_BURST_BYTES,
            }, "matrix": matrix}


def reserve_rate_limited_chunk(rate_lock, deadlines, response_key,
                               origin_key, count, per_response_rate, origin_rate, shared_rate):
    """Pace local limits before entering the shared limiter queue.

    Reserving a shared slot while a response/origin budget is still in the
    future creates head-of-line blocking: that not-yet-eligible response can
    reserve common capacity ahead of ready responses. Keep local reservations
    atomic with each other, wait for them, and only then reserve shared
    capacity. All waits occur outside the lock. This retains a bounded
    per-limiter chunk burst while making the common budget work-conserving.
    """
    now = time.monotonic()
    local_budgets = []
    if per_response_rate:
        local_budgets.append((response_key, per_response_rate))
    if origin_rate:
        local_budgets.append((origin_key, origin_rate))
    if not local_budgets and not shared_rate:
        return

    def reserve(budgets, reservation_now):
        with rate_lock:
            start = reservation_now
            for key, rate in budgets:
                prior = deadlines.get(key)
                if prior is not None and prior[1] == rate:
                    start = max(start, prior[0])
            for key, rate in budgets:
                deadlines[key] = (start + count / (rate * 1024 * 1024), rate)
            return start

    if local_budgets:
        local_start = reserve(local_budgets, now)
        local_wait = local_start - time.monotonic()
        if local_wait > 0:
            time.sleep(local_wait)

    if shared_rate:
        shared_start = reserve([("shared", shared_rate)], time.monotonic())
        shared_wait = shared_start - time.monotonic()
        if shared_wait > 0:
            time.sleep(shared_wait)


def environment_metrics():
    class MemoryStatus(ctypes.Structure):
        _fields_ = [("length", wintypes.DWORD), ("load", wintypes.DWORD)] + [
            (name, ctypes.c_uint64) for name in (
                "total_physical", "available_physical", "total_pagefile", "available_pagefile",
                "total_virtual", "available_virtual", "available_extended_virtual",
            )
        ]

    status = MemoryStatus()
    status.length = ctypes.sizeof(status)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    total_memory = status.total_physical if kernel.GlobalMemoryStatusEx(ctypes.byref(status)) else None
    root = Path(tempfile.gettempdir())
    volume = ctypes.create_unicode_buffer(261)
    filesystem = ctypes.create_unicode_buffer(32)
    serial = wintypes.DWORD()
    maximum_component = wintypes.DWORD()
    flags = wintypes.DWORD()
    kernel.GetVolumeInformationW(ctypes.c_wchar_p(str(root.anchor)), None, 0, ctypes.byref(serial),
                                 ctypes.byref(maximum_component), ctypes.byref(flags),
                                 filesystem, len(filesystem))
    try:
        compiler = subprocess.run(["rustc", "-V"], capture_output=True, text=True,
                                  timeout=5, check=False).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        compiler = "unavailable"
    return {
        "windows_version": platform.version(),
        "architecture": platform.machine(),
        "logical_cpu_count": os.cpu_count(),
        "cpu_model": platform.processor() or "unavailable",
        "total_physical_memory_bytes": total_memory,
        "rustc": compiler,
        "benchmark_temp_filesystem": filesystem.value or "unavailable",
        "physical_disk_type": "unmeasured",
        "power_mode": "unmeasured",
        "security_scan_state": "not controlled",
    }


def idle_owner(exe, repetitions, seconds, raw_jsonl=None):
    for run in range(repetitions):
        with owned_temporary("vezru-idle-") as temporary:
            state = temporary / "state"
            with subprocess.Popen([str(exe), str(state)], stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE) as process:
                if process.stdout.readline().strip() != b"Idle owner ready":
                    _, stderr = process.communicate(timeout=10)
                    raise RuntimeError(stderr.decode(errors="replace"))
                before = process_metrics(process, live=True)
                samples = []
                deadline = time.monotonic() + seconds
                while time.monotonic() < deadline:
                    samples.append(process_metrics(process, live=True))
                    time.sleep(min(0.5, max(0, deadline - time.monotonic())))
                after = process_metrics(process, live=True)
                if "cpu_seconds" in before and "cpu_seconds" in after:
                    after["idle_cpu_seconds"] = after["cpu_seconds"] - before["cpu_seconds"]
                if samples:
                    after["sampled_peak_working_set_bytes"] = max(
                        item.get("working_set_bytes", 0) for item in samples
                    )
                    after["sampled_peak_private_commit_bytes"] = max(
                        item.get("private_commit_bytes", 0) for item in samples
                    )
                after["idle_observation_seconds"] = seconds
                after["sampling_interval_ms"] = 500
                process.communicate(timeout=10)
                if process.returncode:
                    raise RuntimeError("example did not exit successfully")
                result = {"run": run + 1, "measured": True, "scenario": "idle native owner", **after}
                line = json.dumps(result)
                if raw_jsonl:
                    raw_jsonl.parent.mkdir(parents=True, exist_ok=True)
                    with raw_jsonl.open("a", encoding="utf-8") as stream:
                        stream.write(line + "\n")
                        stream.flush()
                print(line, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--size-bytes", type=int,
                        help="exact payload size; overrides --mib for small boundary tests")
    parser.add_argument("--repetitions", type=int, default=5)
    parser.add_argument("--warmup-repetitions", type=int, default=1,
                        help="unmeasured warm-up runs before recorded trials")
    parser.add_argument("--jobs", type=int, default=1,
                        help="number of queued files (1 to 100)")
    parser.add_argument("--origins", type=int, choices=(1, 2), default=1,
                        help="serve jobs across one or two independent loopback origins")
    parser.add_argument("--origin-rate-mib", default=None,
                        help="legacy per-response cap per origin (historical semantics); use --rate-mib or --origin-cap-mib")
    parser.add_argument("--origin-cap-mib", default=None,
                        help="comma-separated aggregate cap shared by all requests to each origin, e.g. 8,8")
    parser.add_argument("--origin-cap-after-mib", default=None,
                        help="per-origin aggregate rate after --rate-change-after-ms")
    parser.add_argument("--delay-origin", type=int, choices=(0, 1), default=None,
                        help="limit --delay-range-ms to this loopback origin index")
    parser.add_argument("--calibrate-origins", action="store_true",
                        help="run local concurrent range checks before measured trials")
    parser.add_argument("--latency-ms", type=int, default=0,
                        help="delay each HTTP response before its headers")
    parser.add_argument("--delay-range-start", type=int,
                        help="byte offset of one ranged response to stall after its first MiB")
    parser.add_argument("--delay-range-ms", type=int, default=0,
                        help="one controlled body stall for --delay-range-start")
    parser.add_argument("--rate-mib", type=float, default=0,
                        help="per-response body rate cap; zero means uncapped")
    parser.add_argument("--shared-rate-mib", type=float, default=0,
                        help="shared body rate cap across all fixture responses")
    parser.add_argument("--shared-rate-after-mib", type=float, default=0,
                        help="shared body rate after --rate-change-after-ms")
    parser.add_argument("--shared-rate-schedule", default=None,
                        help="ordered shared-cap changes as elapsed_ms:MiB/s entries, e.g. 0:12,1500:4,3000:16")
    parser.add_argument("--rate-change-after-ms", type=int, default=0,
                        help="change each response's rate after this many milliseconds")
    parser.add_argument("--rate-after-mib", type=float, default=0,
                        help="per-response rate after --rate-change-after-ms")
    parser.add_argument("--range-mode", choices=("normal", "ignore", "unknown", "weak-etag"),
                        default="normal", help="HTTP capability fixture")
    parser.add_argument("--transfer-mode", choices=("serial", "adaptive"), default="serial",
                        help="choose the engine control or opt-in adaptive ranges")
    parser.add_argument("--compare-modes", action="store_true",
                        help="run serial and adaptive trials in alternating order")
    parser.add_argument("--adaptive-trace", action="store_true",
                        help="opt in to bounded adaptive decision events on child stderr")
    parser.add_argument("--coordination-trace", action="store_true",
                        help="opt in to bounded global coordinator events on child stderr")
    parser.add_argument("--decision-jsonl", type=Path,
                        help="append sanitized adaptive decision events to this local JSONL")
    parser.add_argument("--scenario", default="loopback",
                        help="short benchmark scenario label; never a URL")
    parser.add_argument("--raw-jsonl", type=Path,
                        help="append every measured sample to an external JSONL file")
    parser.add_argument("--idle-owner", action="store_true",
                        help="measure the idle_queue example instead of transferring files")
    parser.add_argument("--idle-seconds", type=int, default=1,
                        help="idle observation duration (1 to 3600 seconds)")
    parser.add_argument("--policy", action="append", default=[], metavar="MIB[:MS][:pre]",
                        help="compare several checkpoint policies in rotated order")
    args = parser.parse_args()
    try:
        origin_rates = None if args.origin_rate_mib is None else [float(value) for value in args.origin_rate_mib.split(",")]
        origin_caps = None if args.origin_cap_mib is None else [float(value) for value in args.origin_cap_mib.split(",")]
        origin_caps_after = None if args.origin_cap_after_mib is None else [float(value) for value in args.origin_cap_after_mib.split(",")]
    except ValueError as error:
        parser.error(f"origin rate values must be comma-separated positive numbers: {error}")
    try:
        shared_schedule = parse_shared_rate_schedule(args.shared_rate_schedule)
    except ValueError as error:
        parser.error(f"--shared-rate-schedule {error}")
    if origin_rates is not None and (len(origin_rates) != args.origins or any(rate <= 0 for rate in origin_rates)):
        parser.error("--origin-rate-mib must provide one positive per-response cap per configured origin")
    if origin_caps is not None and (len(origin_caps) != args.origins or any(rate <= 0 for rate in origin_caps)):
        parser.error("--origin-cap-mib must provide one positive aggregate cap per configured origin")
    if origin_caps_after is not None and (len(origin_caps_after) != args.origins or any(rate <= 0 for rate in origin_caps_after)):
        parser.error("--origin-cap-after-mib must provide one positive aggregate cap per configured origin")
    args.origin_rate_mib = origin_rates
    args.origin_cap_mib = origin_caps
    args.origin_cap_after_mib = origin_caps_after
    if args.delay_origin is not None and args.delay_origin >= args.origins:
        parser.error("--delay-origin must identify a configured loopback origin")
    if ((args.size_bytes is None and args.mib < 1)
            or (args.size_bytes is not None and args.size_bytes < 1)
            or args.repetitions < 1 or args.warmup_repetitions < 0 or args.latency_ms < 0
            or args.delay_range_ms < 0
            or (args.delay_range_ms and args.delay_range_start is None)
            or not 1 <= args.idle_seconds <= 3600
            or not 1 <= args.jobs <= 100 or args.rate_mib < 0 or args.shared_rate_mib < 0
            or args.shared_rate_after_mib < 0 or args.rate_change_after_ms < 0 or args.rate_after_mib < 0
            or (args.origin_cap_after_mib and not args.rate_change_after_ms)
            or (args.rate_after_mib and (not args.rate_mib or not args.rate_change_after_ms))
            or (args.shared_rate_after_mib and (not args.shared_rate_mib or not args.rate_change_after_ms))):
        parser.error("size and repetitions must be positive")
    if args.origin_cap_after_mib and not args.origin_cap_mib:
        parser.error("--origin-cap-after-mib requires --origin-cap-mib")
    exe = args.exe.resolve(strict=True)
    if args.idle_owner:
        idle_owner(exe, args.repetitions, args.idle_seconds, args.raw_jsonl)
        return
    block = bytes(range(256)) * 4096
    size = args.size_bytes if args.size_bytes is not None else len(block) * args.mib
    required = size * args.jobs * 2 + 512 * 1024 * 1024
    free = shutil.disk_usage(tempfile.gettempdir()).free
    if free < required:
        parser.error(f"isolated benchmark needs about {required} bytes free on the temp volume; found {free}")
    environment = environment_metrics()
    scenario = (re.sub(r"[^A-Za-z0-9_. -]", "_", args.scenario.strip())[:80]
                if args.scenario and args.scenario != "loopback" else
                f"loopback-{size}B-jobs{args.jobs}-origins{args.origins}-lat{args.latency_ms}ms-"
                f"rate{args.rate_mib:g}-shared{args.shared_rate_mib:g}-{args.range_mode}")
    with exe.open("rb") as executable:
        build_fingerprint = hashlib.file_digest(executable, "sha256").hexdigest()
    expected = hashlib.sha256()
    remaining_digest_bytes = size
    while remaining_digest_bytes:
        take = min(len(block), remaining_digest_bytes)
        expected.update(block[:take])
        remaining_digest_bytes -= take
    digest = expected.hexdigest()
    rate_lock = threading.Lock()
    rate_deadlines = {}
    stats_lock = threading.Lock()
    fixture_started = [None]
    trial_started = [None]
    server_stats = {"requests": 0, "range_requests": 0, "range_responses": 0, "response_payload_bytes": 0,
                    "active": 0, "active_range_requests": 0, "max_concurrent_requests": 0,
                    "max_concurrent_range_requests": 0, "parallel_request_starts": 0,
                    "request_timeline": []}

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self):
            has_range = self.headers.get("Range") is not None
            with stats_lock:
                if fixture_started[0] is None:
                    fixture_started[0] = time.monotonic()
                server_stats["requests"] += 1
                if has_range:
                    server_stats["range_requests"] += 1
                event = {
                    "request_id": server_stats["requests"],
                    "range": self.headers.get("Range"),
                    "dispatch_ms": round((time.monotonic() - fixture_started[0]) * 1000, 3),
                    "headers_ms": None,
                    "first_byte_ms": None,
                    "complete_ms": None,
                    "response_status": None,
                    "bytes_written": 0,
                    "closed_early": False,
                    "range_start": None,
                    "range_end": None,
                    "origin_id": getattr(self.server, "origin_id", 0),
                    "resource_id": self.path.split("?", 1)[0].strip("/"),
                    "process_elapsed_ms": (round((time.monotonic() - trial_started[0]) * 1000, 3)
                                            if trial_started[0] is not None else None),
                    "first_byte_process_ms": None,
                    "complete_process_ms": None,
                    "body_stall_start_ms": None,
                    "body_stall_end_ms": None,
                }
                server_stats["request_timeline"].append(event)
                server_stats["active"] += 1
                server_stats["max_concurrent_requests"] = max(
                    server_stats["max_concurrent_requests"], server_stats["active"]
                )
                server_stats["parallel_request_starts"] += int(server_stats["active"] > 1)
                if has_range:
                    server_stats["active_range_requests"] += 1
                    server_stats["max_concurrent_range_requests"] = max(
                        server_stats["max_concurrent_range_requests"],
                        server_stats["active_range_requests"],
                    )
            try:
                self.serve_get(event)
            finally:
                with stats_lock:
                    server_stats["active"] -= 1
                    if has_range:
                        server_stats["active_range_requests"] -= 1
                    event["complete_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
                    event["complete_process_ms"] = (round((time.monotonic() - trial_started[0]) * 1000, 3)
                                                     if trial_started[0] is not None else None)

        def serve_get(self, event):
            if args.latency_ms:
                time.sleep(args.latency_ms / 1000)
            calibration_header = self.headers.get("X-Vezru-Calibration-Bytes")
            payload_size = (min(size, int(calibration_header)) if calibration_header else size)
            start, end = 0, payload_size - 1
            requested = self.headers.get("Range", "")
            if requested and args.range_mode in ("normal", "weak-etag"):
                try:
                    unit, span = requested.split("=", 1)
                    first, last = span.split("-", 1)
                    if unit != "bytes" or not first or not last:
                        raise ValueError("invalid range")
                    start, end = int(first), min(int(last), payload_size - 1)
                    if start > end or start >= payload_size:
                        self.send_response(416)
                        event["response_status"] = 416
                        self.send_header("Content-Range", f"bytes */{payload_size}")
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        event["headers_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
                        return
                    self.send_response(206)
                    event["response_status"] = 206
                    with stats_lock:
                        server_stats["range_responses"] += 1
                except (ValueError, TypeError):
                    self.send_response(400)
                    event["response_status"] = 400
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    event["headers_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
                    return
            else:
                self.send_response(200)
                event["response_status"] = 200
            body_size = end - start + 1
            event["range_start"] = start if requested else None
            event["range_end"] = end if requested else None
            if args.range_mode == "unknown":
                self.protocol_version = "HTTP/1.0"
                self.close_connection = True
            else:
                self.send_header("Content-Length", str(body_size))
            if requested and args.range_mode in ("normal", "weak-etag"):
                self.send_header("Content-Range", f"bytes {start}-{end}/{payload_size}")
            self.send_header("ETag", 'W/"vezru-loopback-v1"' if args.range_mode == "weak-etag"
                             else '"vezru-loopback-v1"')
            self.send_header("Content-Type", "application/octet-stream")
            self.end_headers()
            event["headers_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
            stalled = False
            try:
                for offset in range(start, end + 1, RATE_CHUNK_BYTES):
                    delayed_chunk = args.delay_range_start is not None and (
                        (args.delay_origin is None
                         or args.delay_origin == getattr(self.server, "origin_id", 0))
                        and ((
                        requested and start == args.delay_range_start
                        and offset - start >= 1024 * 1024
                    ) or (
                        not requested and start == 0
                        and offset >= args.delay_range_start + 1024 * 1024
                    )))
                    if not stalled and args.delay_range_ms and delayed_chunk:
                        event["body_stall_start_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
                        time.sleep(args.delay_range_ms / 1000)
                        event["body_stall_end_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
                        stalled = True
                    count = min(RATE_CHUNK_BYTES, end + 1 - offset)
                    piece = block[offset % len(block):offset % len(block) + count]
                    if len(piece) < count:
                        piece += block[:count - len(piece)]
                    origin_id = getattr(self.server, "origin_id", 0)
                    per_response_rate = (args.origin_rate_mib[origin_id]
                                         if args.origin_rate_mib else args.rate_mib)
                    if (args.rate_change_after_ms and args.rate_after_mib
                            and (time.monotonic() - fixture_started[0]) * 1000 >= args.rate_change_after_ms):
                        per_response_rate = args.rate_after_mib
                    origin_rate = args.origin_cap_mib[origin_id] if args.origin_cap_mib else 0
                    if (args.rate_change_after_ms and args.origin_cap_after_mib
                            and (time.monotonic() - fixture_started[0]) * 1000 >= args.rate_change_after_ms):
                        origin_rate = args.origin_cap_after_mib[origin_id]
                    elapsed_ms = (time.monotonic() - fixture_started[0]) * 1000
                    shared_rate = args.shared_rate_mib
                    if shared_schedule:
                        shared_rate = rate_at_schedule(shared_schedule, elapsed_ms, shared_rate)
                    elif (args.rate_change_after_ms and args.shared_rate_after_mib
                            and elapsed_ms >= args.rate_change_after_ms):
                        shared_rate = args.shared_rate_after_mib
                    reserve_rate_limited_chunk(
                        rate_lock, rate_deadlines,
                        ("response", id(self)), ("origin", origin_id), len(piece),
                        per_response_rate, origin_rate, shared_rate,
                    )
                    self.wfile.write(piece)
                    if event["first_byte_ms"] is None:
                        event["first_byte_ms"] = round((time.monotonic() - fixture_started[0]) * 1000, 3)
                        event["first_byte_process_ms"] = (round((time.monotonic() - trial_started[0]) * 1000, 3)
                                                           if trial_started[0] is not None else None)
                    event["bytes_written"] += len(piece)
                    with stats_lock:
                        server_stats["response_payload_bytes"] += len(piece)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                # Closing an unusable weak-validator probe is intentional. The
                # client stops reading as soon as response headers prove the
                # partial representation cannot be combined safely.
                event["closed_early"] = True
            finally:
                with rate_lock:
                    rate_deadlines.pop(("response", id(self)), None)

        def log_message(self, *_args):
            pass

    class LoopbackHTTPServer(ThreadingHTTPServer):
        def handle_error(self, request, client_address):
            error_type = sys.exc_info()[0]
            if error_type and issubclass(
                error_type, (BrokenPipeError, ConnectionResetError, ConnectionAbortedError)
            ):
                return
            super().handle_error(request, client_address)

    servers = [LoopbackHTTPServer(("127.0.0.1", 0), Handler) for _ in range(args.origins)]
    for origin_id, server in enumerate(servers):
        server.origin_id = origin_id
    threads = [threading.Thread(target=server.serve_forever, daemon=True) for server in servers]
    for thread in threads:
        thread.start()
    try:
        fixture_calibration = calibrate_origins(servers, args, size) if args.calibrate_origins else None
        policies = args.policy or [None]
        modes = ["serial", "adaptive"] if args.compare_modes else [args.transfer_mode]
        order = [
            (None, policies[(step + warmup) % len(policies)], modes[(step + warmup) % len(modes)])
            for warmup in range(args.warmup_repetitions)
            for step in range(max(len(policies), len(modes)))
        ] + [
            (attempt, policies[(step + attempt) % len(policies)], modes[(step + attempt) % len(modes)])
            for attempt in range(args.repetitions)
            for step in range(max(len(policies), len(modes)))
        ]
        for order_index, (attempt, policy, mode) in enumerate(order):
            with owned_temporary("vezru-bench-") as root:
                output, state = root / "files", root / "queue"
                common = [str(exe), "queue", f"--state-dir={state}"]
                names = [f"fixture-{job}.bin" for job in range(args.jobs)]
                for index, name in enumerate(names):
                    server = servers[index % len(servers)]
                    source = f"http://127.0.0.1:{server.server_port}/{name}"
                    submission = subprocess.run(
                        common + ["add", source, f"--dir={output}", f"--sha256={digest}"],
                        capture_output=True, timeout=30,
                    )
                    if submission.returncode:
                        raise RuntimeError(submission.stderr.decode(errors="replace"))
                with stats_lock:
                    for key in server_stats:
                        if key != "request_timeline":
                            server_stats[key] = 0
                    server_stats["request_timeline"] = []
                    fixture_started[0] = None
                trial_started[0] = time.monotonic()
                started = time.perf_counter()
                options = []
                if mode != "serial":
                    options.append(f"--transfer-mode={mode}")
                if policy:
                    size_arg, time_arg, verification = (policy.split(":") + ["", ""])[:3]
                    options = [f"--checkpoint-mib={size_arg}"]
                    if time_arg:
                        options.append(f"--checkpoint-max-ms={time_arg}")
                    if verification == "pre":
                        options.append("--verify-before-policy")
                child_env = os.environ.copy()
                child_env.pop("VEZRU_ADAPTIVE_TRACE", None)
                if (args.adaptive_trace and mode == "adaptive") or args.coordination_trace:
                    child_env["VEZRU_ADAPTIVE_TRACE"] = "1"
                with subprocess.Popen(common + ["run", "--once"] + options,
                                      env=child_env,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
                    sample_stop = threading.Event()
                    memory_samples = []
                    published_times = {}
                    sampler = threading.Thread(target=sample_memory,
                                               args=(process, sample_stop, memory_samples), daemon=True)
                    def watch_publication():
                        while not sample_stop.is_set() and process.poll() is None:
                            elapsed_ms = round((time.perf_counter() - started) * 1000, 3)
                            for filename in names:
                                if filename not in published_times and (output / filename).is_file():
                                    published_times[filename] = elapsed_ms
                            sample_stop.wait(0.01)
                    publication_sampler = threading.Thread(target=watch_publication, daemon=True)
                    sampler.start()
                    publication_sampler.start()
                    try:
                        stdout, stderr = process.communicate(timeout=180)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.communicate()
                        raise
                    finally:
                        sample_stop.set()
                        sampler.join(timeout=2)
                        publication_sampler.join(timeout=2)
                    if process.returncode:
                        raise RuntimeError(stderr.decode(errors="replace"))
                decisions = []
                coordination_events = []
                if (args.adaptive_trace and mode == "adaptive") or args.coordination_trace:
                    for event_line in stderr.decode(errors="replace").splitlines():
                        if event_line.startswith("VEZRU_ADAPTIVE_EVENT ") and args.adaptive_trace and mode == "adaptive":
                            prefix = "VEZRU_ADAPTIVE_EVENT "
                            target = decisions
                        elif event_line.startswith("VEZRU_COORD_EVENT ") and args.coordination_trace:
                            prefix = "VEZRU_COORD_EVENT "
                            target = coordination_events
                        else:
                            continue
                        if event_line.startswith(prefix):
                            try:
                                event = json.loads(event_line.removeprefix(prefix))
                                event.update({"scenario": args.scenario, "mode": mode,
                                              "trial": attempt if attempt is not None else
                                              f"warmup-{order_index + 1}"})
                                target.append(event)
                            except (json.JSONDecodeError, TypeError):
                                continue
                    if args.decision_jsonl and (decisions or coordination_events):
                        args.decision_jsonl.parent.mkdir(parents=True, exist_ok=True)
                        with args.decision_jsonl.open("a", encoding="utf-8") as timeline:
                            for event in decisions + coordination_events:
                                timeline.write(json.dumps(event) + "\n")
                metrics = process_metrics(process)
                if memory_samples:
                    metrics["sampled_peak_working_set_bytes"] = max(
                        item["working_set_bytes"] for item in memory_samples
                    )
                    metrics["sampled_peak_private_commit_bytes"] = max(
                        item["private_commit_bytes"] for item in memory_samples
                    )
                metrics["memory_sampling_interval_ms"] = 100
                for line in stdout.decode(errors="replace").splitlines():
                    if line.strip().startswith("Work: "):
                        for field in line.split(": ")[1].split():
                            key, value = field.split("=")
                            metrics[key] = metrics.get(key, 0) + int(value)
                seconds = time.perf_counter() - started
                useful_payload = size * args.jobs
                logical_read_bytes = metrics.get("read_bytes")
                logical_write_bytes = metrics.get("write_bytes")
                cpu_seconds = metrics.get("cpu_seconds")
                metrics["cpu_seconds_per_file"] = cpu_seconds / args.jobs if cpu_seconds is not None and args.jobs else None
                metrics["cpu_seconds_per_mib"] = cpu_seconds / (useful_payload / (1024 ** 2)) if cpu_seconds is not None and useful_payload else None
                actual_hashes = {}
                for name in names:
                    path = output / name
                    if not path.is_file():
                        raise RuntimeError(
                            f"expected output {name} was not published; stdout="
                            f"{stdout.decode(errors='replace')} stderr={stderr.decode(errors='replace')}"
                        )
                    with path.open("rb") as saved:
                        actual_hash = hashlib.file_digest(saved, "sha256").hexdigest()
                        if actual_hash != digest:
                            raise RuntimeError("independent checksum failed")
                        actual_hashes[name] = actual_hash
                if stdout.count(b"Checksum matched") != args.jobs:
                    raise RuntimeError("queue did not confirm the checksum")
                rolling_replacements = rolling_replacements_during_stall(server_stats["request_timeline"])
                job_results = []
                for index, name in enumerate(names):
                    events = [event for event in server_stats["request_timeline"]
                              if event.get("resource_id") == name]
                    first_useful = min((event["first_byte_process_ms"] for event in events
                                        if event.get("first_byte_ms") is not None
                                        and event.get("first_byte_process_ms") is not None), default=None)
                    first_request = min((event["process_elapsed_ms"] for event in events
                                         if event.get("process_elapsed_ms") is not None), default=None)
                    published_ms = published_times.get(name, round(seconds * 1000, 3))
                    job_results.append({
                        "job_id": f"fixture-{index}",
                        "origin_id": index % len(servers),
                        "payload_bytes": size,
                        "first_request_ms": first_request,
                        "first_useful_byte_ms": first_useful,
                        "completion_ms": published_ms,
                        "server_body_bytes": sum(event.get("bytes_written", 0) for event in events),
                        "request_count": len(events),
                        "peak_concurrent_http_requests": max_request_overlap(events),
                        "peak_concurrent_range_requests": max_job_range_overlap(events),
                        "response_complete_ms": max((event["complete_process_ms"] for event in events
                                                      if event.get("complete_process_ms") is not None), default=None),
                        "sha256_verified": True,
                        "sha256": actual_hashes[name],
                    })
                rates = [size / 1048576 / max(result["completion_ms"] / 1000, 0.001)
                         for result in job_results]
                fairness_index = (sum(rates) ** 2 / (len(rates) * sum(rate ** 2 for rate in rates))) if rates and sum(rate ** 2 for rate in rates) else None
                sample = {
                    "scenario": scenario,
                    "measured": attempt is not None,
                    "run": f"warmup-{order_index + 1}" if attempt is None else attempt + 1,
                    "trial_id": (None if attempt is None else f"{scenario}-{attempt + 1}"),
                    "execution_order": order_index,
                    "build_fingerprint": build_fingerprint,
                    "units": {"payload": "bytes", "elapsed": "seconds",
                              "throughput": "MiB/s", "cpu": "seconds"},
                    "payload_bytes": size * args.jobs, "jobs": args.jobs, "run_seconds": seconds,
                    "end_to_end_mib_per_second": useful_payload / (1024 * 1024) / seconds,
                    "exe_bytes": exe.stat().st_size,
                    "checkpoint_policy": policy,
                    "origins": args.origins,
                    "job_results": job_results,
                    "jain_completion_rate_fairness": fairness_index,
                    "fixture_calibration": fixture_calibration,
                    "latency_ms": args.latency_ms,
                    "per_response_rate_mib": args.rate_mib or None,
                    "shared_rate_mib": args.shared_rate_mib or None,
                    "shared_rate_after_mib": args.shared_rate_after_mib or None,
                    "shared_rate_schedule_mib": shared_schedule,
                    "rate_change_after_ms": args.rate_change_after_ms or None,
                    "rate_after_mib": args.rate_after_mib or None,
                    "legacy_origin_rate_mib_per_response": args.origin_rate_mib,
                    "aggregate_origin_rate_mib": args.origin_cap_mib,
                    "aggregate_origin_rate_after_mib": args.origin_cap_after_mib,
                    "cap_semantics": {
                        "rate_mib": "per-response",
                        "origin_rate_mib": "legacy-per-response-per-origin",
                        "origin_cap_mib": "aggregate-per-origin",
                        "shared_rate_mib": "aggregate-cross-origin",
                    },
                    "range_mode": args.range_mode,
                    "transfer_mode": mode,
                    "effective_mode": ("serial" if mode == "serial" else
                                       "adaptive-parallel" if server_stats["range_responses"]
                                       and max_job_range_overlap(server_stats["request_timeline"]) > 1 else
                                       "adaptive-single-range" if server_stats["range_responses"] else "serial-fallback"),
                    "parallel_ranges_observed": max_job_range_overlap(server_stats["request_timeline"]) > 1,
                    "range_eligible_fixture": args.range_mode == "normal",
                    "eligibility_reason": ("strong-validator-and-valid-ranges" if args.range_mode == "normal"
                                           else {"ignore": "server-ignored-ranges", "weak-etag": "no-strong-validator",
                                                 "unknown": "unknown-length"}.get(args.range_mode, "fixture-condition")),
                    "serial_fallback_reason": (None if args.range_mode == "normal" or mode == "serial"
                                               else {"ignore": "server-ignored-ranges", "weak-etag": "no-strong-validator",
                                                     "unknown": "unknown-length"}.get(args.range_mode, "fixture-condition")),
                    "http_requests": server_stats["requests"],
                    "http_range_requests": server_stats["range_requests"],
                    "http_range_responses": server_stats["range_responses"],
                    "server_response_payload_bytes": server_stats["response_payload_bytes"],
                    "duplicate_server_payload_bytes": max(0,server_stats["response_payload_bytes"]-useful_payload),
                    "max_concurrent_http_requests": server_stats["max_concurrent_requests"],
                    "max_concurrent_range_requests": server_stats["max_concurrent_range_requests"],
                    "max_concurrent_per_job_range_requests": max_job_range_overlap(server_stats["request_timeline"]),
                    "request_timeline": server_stats["request_timeline"],
                    "rolling_replacements_during_stall": rolling_replacements,
                    "rolling_replenishment_observed": rolling_replacements > 0,
                    "adaptive_decision_count": len(decisions),
                    "coordination_event_count": len(coordination_events),
                    "coordination_events": coordination_events,
                    "logical_read_amplification": logical_read_bytes / useful_payload if logical_read_bytes is not None and useful_payload else None,
                    "logical_write_amplification": logical_write_bytes / useful_payload if logical_write_bytes is not None and useful_payload else None,
                    "cpu_seconds_per_gib": cpu_seconds / (useful_payload / (1024 ** 3)) if cpu_seconds is not None and useful_payload else None,
                    "environment": environment,
                    **metrics,
                }
                line = json.dumps(sample)
                print(line, flush=True)
                if args.raw_jsonl:
                    args.raw_jsonl.parent.mkdir(parents=True, exist_ok=True)
                    with args.raw_jsonl.open("a", encoding="utf-8") as raw:
                        raw.write(line + "\n")
    finally:
        for server in servers:
            server.shutdown()
            server.server_close()
        for thread in threads:
            thread.join()


if __name__ == "__main__":
    main()
