"""Resumable, counterbalanced local loopback comparison."""
import argparse
import csv
import hashlib
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path


FIXTURE_VERSION = 6
PROFILES = {
    "uncapped-64": (64, ["--origins", "1"]),
    "uncapped-256": (256, ["--origins", "1"]),
    "uncapped-512": (512, ["--origins", "1"]),
    "uncapped-1024": (1024, ["--origins", "1"]),
    "latency-per-request-32": (32, ["--origins", "1", "--latency-ms", "150", "--rate-mib", "8"]),
    "same-origin-shared-64x2": (64, ["--jobs", "2", "--origins", "1", "--shared-rate-mib", "16"]),
    "cross-origin-shared-64x2": (64, ["--jobs", "2", "--origins", "2", "--shared-rate-mib", "12"]),
    "cross-origin-per-request-64x2": (64, ["--jobs", "2", "--origins", "2", "--rate-mib", "8"]),
    "cross-origin-origin-capped-64x2": (64, ["--jobs", "2", "--origins", "2", "--origin-cap-mib", "8,8"]),
    "cross-origin-combined-caps-32x2": (32, ["--jobs", "2", "--origins", "2", "--rate-mib", "4", "--origin-cap-mib", "8,8", "--shared-rate-mib", "12"]),
    "rolling-delayed-128": (128, ["--origins", "1", "--latency-ms", "150", "--rate-mib", "8", "--delay-range-start", "8388608", "--delay-range-ms", "5000"]),
    "hundred-small-100": (1, ["--jobs", "100", "--origins", "1"]),
    "small-64k": (1, ["--size-bytes", "65536", "--origins", "1"]),
    "small-256k": (1, ["--size-bytes", "262144", "--origins", "1"]),
    "small-1m": (1, ["--size-bytes", "1048576", "--origins", "1"]),
    "small-3m": (3, ["--size-bytes", "3145728", "--origins", "1"]),
    "small-5m": (5, ["--size-bytes", "5242880", "--origins", "1"]),
    "small-5m-batch-20": (5, ["--size-bytes", "5242880", "--jobs", "20", "--origins", "1"]),
    "small-8m": (8, ["--size-bytes", "8388608", "--origins", "1"]),
    "small-16m": (16, ["--size-bytes", "16777216", "--origins", "1"]),
    "small-32m": (32, ["--size-bytes", "33554432", "--origins", "1"]),
    "small-1m-latency": (1, ["--size-bytes", "1048576", "--origins", "1", "--latency-ms", "100"]),
    "small-5m-latency": (5, ["--size-bytes", "5242880", "--origins", "1", "--latency-ms", "100"]),
    "small-8m-latency": (8, ["--size-bytes", "8388608", "--origins", "1", "--latency-ms", "100"]),
}


def fingerprint(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sample_key(row):
    return (row.get("scenario"), row.get("build_role"), row.get("pair_id"),
            row.get("transfer_mode"), bool(row.get("warmup_only")))


def session_manifest_compatible(stored, expected):
    return all(stored.get(key) == value for key, value in expected.items())


def completed_keys(rows):
    return {sample_key(row) for row in rows}


def write_json_atomic(path, value):
    path = Path(path)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    last_error = None
    for attempt in range(12):
        try:
            os.replace(temporary, path)
            return
        except PermissionError as error:
            last_error = error
            if attempt < 11:
                time.sleep(0.05 * min(attempt + 1, 4))
    raise last_error


def append_jsonl(path, value):
    with Path(path).open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(value, separators=(",", ":")) + "\n")
        stream.flush()
        os.fsync(stream.fileno())


def validate_unique_sample_keys(rows):
    seen = set()
    for row in rows:
        key = sample_key(row)
        if key in seen:
            raise RuntimeError(f"duplicate durable sample key: {key}")
        seen.add(key)
    return seen


def validate_sample_fingerprints(rows, builds):
    expected = {role: fingerprint(path) for role, path in builds.items()}
    for row in rows:
        role = row.get("build_role")
        if role not in expected:
            raise RuntimeError(f"sample has unknown build role: {role!r}")
        if row.get("build_fingerprint") != expected[role]:
            raise RuntimeError(
                f"sample fingerprint mismatch for {role}: {row.get('build_fingerprint')} "
                f"!= {expected[role]}"
            )
    return expected


def acquire_session_lock(output):
    """Return a lifetime-held cross-process lock; the OS releases it on exit."""
    path = Path(output) / "session.lock"
    handle = path.open("a+b")
    try:
        handle.seek(0, os.SEEK_END)
        if handle.tell() == 0:
            handle.write(b"0")
            handle.flush()
        handle.seek(0)
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        return handle
    except (OSError, BlockingIOError) as error:
        handle.close()
        raise RuntimeError(f"benchmark session is already locked: {path}") from error


def release_session_lock(handle):
    if os.name == "nt":
        import msvcrt
        handle.seek(0)
        msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
    else:
        import fcntl
        fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
    handle.close()


def mark_abandoned_attempts(path):
    attempts = load_rows(path)
    started = {}
    terminal = {}
    for event in attempts:
        key = tuple(event.get("key", ()))
        kind = event.get("event")
        if kind == "attempt_started":
            started[key] = started.get(key, 0) + 1
        elif kind in {"attempt_completed", "attempt_failed", "attempt_timed_out",
                      "attempt_incomplete"}:
            terminal[key] = terminal.get(key, 0) + 1
    abandoned = []
    for key, count in started.items():
        for _ in range(max(0, count - terminal.get(key, 0))):
            row = {"event": "attempt_incomplete", "key": list(key),
                   "reason": "previous runner exited before recording a terminal state"}
            append_jsonl(path, row)
            abandoned.append(row)
    return abandoned


def load_rows(path):
    rows = []
    if Path(path).exists():
        with Path(path).open(encoding="utf-8") as stream:
            for line_number, line in enumerate(stream, 1):
                try:
                    rows.append(json.loads(line))
                except json.JSONDecodeError as error:
                    raise RuntimeError(f"Invalid durable sample at {path}:{line_number}: {error}")
    return rows


def summarize(rows, scenarios, roles=("task1", "task2")):
    result = []
    measured = [row for row in rows if row.get("measured") and not row.get("warmup_only")]
    for scenario in scenarios:
        for mode in ("serial", "adaptive"):
            by_role = {role: {row["pair_id"]: row["run_seconds"] for row in measured
                              if row.get("cross_build_scenario") == scenario
                              and row.get("build_role") == role
                              and row.get("transfer_mode") == mode}
                       for role in roles}
            common = sorted(set(by_role[roles[0]]) & set(by_role[roles[1]]))
            paired = [(by_role[roles[0]][pair] - by_role[roles[1]][pair]) /
                      by_role[roles[0]][pair] * 100 for pair in common]
            cpu_by_role = {role: {row["pair_id"]: row["cpu_seconds"] for row in measured
                                  if row.get("cross_build_scenario") == scenario
                                  and row.get("build_role") == role
                                  and row.get("transfer_mode") == mode
                                  and isinstance(row.get("cpu_seconds"), (int, float))}
                           for role in roles}
            cpu_common = sorted(set(cpu_by_role[roles[0]]) & set(cpu_by_role[roles[1]]))
            cpu_paired = [(cpu_by_role[roles[0]][pair] - cpu_by_role[roles[1]][pair]) /
                          cpu_by_role[roles[0]][pair] * 100
                          for pair in cpu_common if cpu_by_role[roles[0]][pair] > 0]
            values = [row["run_seconds"] for row in measured
                      if row.get("cross_build_scenario") == scenario
                      and row.get("transfer_mode") == mode]
            result.append({"scenario": scenario, "mode": mode, "complete_pairs": len(common),
                           "baseline_median_seconds": statistics.median(list(by_role[roles[0]].values()))
                           if by_role[roles[0]] else None,
                           "candidate_median_seconds": statistics.median(list(by_role[roles[1]].values()))
                           if by_role[roles[1]] else None,
                           "paired_improvement_median_percent": statistics.median(paired) if paired else None,
                           "paired_improvement_min_percent": min(paired) if paired else None,
                           "paired_improvement_max_percent": max(paired) if paired else None,
                           "wins": sum(value > 0 for value in paired),
                           "losses": sum(value < 0 for value in paired),
                           "ties": sum(value == 0 for value in paired),
                           "paired_percentages": paired,
                           "baseline_median_cpu_seconds": statistics.median(cpu_by_role[roles[0]].values()) if cpu_by_role[roles[0]] else None,
                           "candidate_median_cpu_seconds": statistics.median(cpu_by_role[roles[1]].values()) if cpu_by_role[roles[1]] else None,
                           "paired_cpu_improvement_median_percent": statistics.median(cpu_paired) if cpu_paired else None,
                           "paired_cpu_improvement_percentages": cpu_paired,
                           "cpu_pairs": len(cpu_paired),
                           "measured_samples": len(values)})
    return result


def write_outputs(out, manifest, rows):
    write_json_atomic(out / "paired-summary.json", {
        "schema_version": 2, "session_status": manifest["status"],
        "fixture_scope": "loopback-only", "manifest": "manifest.json",
        "builds": manifest["builds"], "fixture_version": FIXTURE_VERSION,
        "scenario_configs": manifest["scenario_configs"],
        "summary": summarize(rows, manifest["scenarios"]),
        "raw_samples": "paired-samples.jsonl", "warmup_samples": sum(
            bool(row.get("warmup_only")) for row in rows),
        "measured_samples": sum(bool(row.get("measured")) and not row.get("warmup_only") for row in rows),
        "attempts_log": "attempts.jsonl",
    })
    csv_path = out / "paired-samples.csv"
    columns = ("scenario", "build_role", "build_fingerprint", "pair_id", "warmup_only",
               "measured", "transfer_mode", "run_seconds", "end_to_end_mib_per_second",
               "cpu_kernel_seconds", "cpu_user_seconds", "cpu_seconds", "cpu_seconds_per_file", "cpu_seconds_per_mib",
               "jain_completion_rate_fairness", "max_concurrent_http_requests",
               "server_response_payload_bytes", "sha256_all_jobs")
    with csv_path.open("w", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=columns)
        writer.writeheader()
        for row in rows:
            projected = {column: row.get(column) for column in columns}
            projected["sha256_all_jobs"] = all(
                job.get("sha256_verified") for job in row.get("job_results", []))
            writer.writerow(projected)


def run_one(exe, fixture, scenario, mode, out, key, timeout_seconds):
    mib, options = fixture
    child_raw = out / "temporary" / ("-".join(str(part) for part in key) +
                                     f"-{uuid.uuid4().hex}.jsonl")
    command = [sys.executable, "-I", str(Path(__file__).with_name("loopback.py").resolve()),
               str(exe), "--mib", str(mib), "--repetitions", "1", "--warmup-repetitions", "0",
               "--transfer-mode", mode, "--scenario", scenario, "--raw-jsonl", str(child_raw),
               *options]
    environment = os.environ.copy()
    environment.pop("VEZRU_ADAPTIVE_TRACE", None)
    environment.pop("VEZRU_COORD_TRACE", None)
    # Preserve an explicitly selected disposable temp root. Keeping the child
    # scratch directory separate from durable session evidence also avoids
    # Windows ACL inheritance failures in protected artifact trees.
    environment.setdefault("VEZRU_BENCH_TEMP", str(Path(tempfile.gettempdir())))
    append_jsonl(out / "attempts.jsonl", {"event": "attempt_started", "key": key,
                                          "executable_sha256": fingerprint(exe),
                                          "fixture_version": FIXTURE_VERSION})
    try:
        completed = subprocess.run(command, capture_output=True, text=True,
                                   env=environment, timeout=timeout_seconds)
        child_rows = load_rows(child_raw)
        if completed.returncode or len(child_rows) != 1:
            raise RuntimeError((completed.stderr[-3000:] or completed.stdout[-1000:])
                               if completed.returncode else
                               f"child persisted {len(child_rows)} samples; expected exactly one")
        row = child_rows[0]
        if not all(job.get("sha256_verified") for job in row.get("job_results", [])):
            raise RuntimeError("independent final checksum failed")
        append_jsonl(out / "attempts.jsonl", {"event": "attempt_completed", "key": key})
        return row
    except subprocess.TimeoutExpired as error:
        partial_rows = load_rows(child_raw)
        append_jsonl(out / "attempts.jsonl", {"event": "attempt_timed_out", "key": key,
                                              "timeout_seconds": timeout_seconds,
                                              "partial_stdout": str(error.stdout or "")[-1000:],
                                              "partial_stderr": str(error.stderr or "")[-3000:]})
        if len(partial_rows) == 1 and all(
            job.get("sha256_verified") for job in partial_rows[0].get("job_results", [])
        ):
            return partial_rows[0]
        raise
    except Exception as error:
        append_jsonl(out / "attempts.jsonl", {"event": "attempt_failed", "key": key,
                                              "error": str(error)})
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--repetitions", type=int, default=5)
    parser.add_argument("--seed", type=int, default=406)
    parser.add_argument("--scenario", action="append", choices=tuple(PROFILES))
    parser.add_argument("--modes", choices=("serial", "adaptive", "both"), default="both",
                        help="transfer modes to compare; default runs both serial and adaptive")
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--timeout-seconds", type=int, default=180)
    parser.add_argument("--stop-after-samples", type=int,
                        help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.repetitions < 5 or not 30 <= args.timeout_seconds <= 600:
        parser.error("repetitions must be at least 5 and timeout must be 30..600 seconds")
    baseline, candidate = args.baseline.resolve(strict=True), args.candidate.resolve(strict=True)
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    (out / "temporary").mkdir(exist_ok=True)
    scenarios = args.scenario or list(PROFILES)
    builds = {"task1": baseline, "task2": candidate}
    expected_manifest = {"schema_version": 2, "fixture_version": FIXTURE_VERSION,
                         "seed": args.seed, "repetitions": args.repetitions,
                         "modes": [args.modes] if args.modes != "both" else ["serial", "adaptive"],
                         "scenarios": scenarios,
                         "scenario_configs": {name: {"mib": PROFILES[name][0],
                                                     "args": PROFILES[name][1],
                                                     "cap_semantics": "explicit fixture v2"}
                                              for name in scenarios},
                         "builds": {role: {"path": str(path), "sha256": fingerprint(path),
                                           "bytes": path.stat().st_size}
                                    for role, path in builds.items()},
                         "execution_order_seed": args.seed}
    manifest_path = out / "manifest.json"
    if args.resume:
        if not manifest_path.exists():
            parser.error("--resume requires an existing session manifest")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if not session_manifest_compatible(manifest, expected_manifest):
            parser.error("resume configuration/build fingerprints do not match the existing session")
        session_handle = acquire_session_lock(out)
        rows = load_rows(out / "paired-samples.jsonl")
        abandoned = mark_abandoned_attempts(out / "attempts.jsonl")
        manifest["status"] = "running"
        manifest.pop("last_error", None)
        manifest["last_resumed_utc"] = __import__("datetime").datetime.now(
            __import__("datetime").timezone.utc).isoformat()
        write_json_atomic(manifest_path, manifest)
        append_jsonl(out / "attempts.jsonl", {"event": "session_resumed",
                                              "completed_rows": len(rows),
                                              "abandoned_attempts": len(abandoned),
                                              "fixture_version": FIXTURE_VERSION})
    else:
        session_handle = acquire_session_lock(out)
        if manifest_path.exists() or (out / "paired-samples.jsonl").exists():
            release_session_lock(session_handle)
            parser.error("output already contains a session; use --resume or choose a new directory")
        manifest = {**expected_manifest, "status": "running", "started_utc": __import__("datetime").datetime.now(
            __import__("datetime").timezone.utc).isoformat(), "completed_keys": [], "attempts": 0}
        write_json_atomic(manifest_path, manifest)
        rows = []
    try:
        completed = validate_unique_sample_keys(rows)
        validate_sample_fingerprints(rows, builds)
    except Exception:
        release_session_lock(session_handle)
        raise
    completed_count = len([row for row in rows if row.get("measured") and not row.get("warmup_only")])
    try:
        for scenario in scenarios:
            fixture = PROFILES[scenario]
            modes = [args.modes] if args.modes != "both" else ["serial", "adaptive"]
            for role in ("task1", "task2"):
                for mode in modes:
                    warm_key = (scenario, role, None, mode, True)
                    if warm_key not in completed:
                        row = run_one(builds[role], fixture, scenario, mode, out, warm_key,
                                      args.timeout_seconds)
                        row.update({"cross_build_scenario": scenario, "build_role": role,
                                    "build_fingerprint": expected_manifest["builds"][role]["sha256"],
                                    "pair_id": None, "warmup_only": True, "measured": False,
                                    "seed": args.seed})
                        append_jsonl(out / "paired-samples.jsonl", row)
                        rows.append(row)
                        completed.add(warm_key)
                        write_outputs(out, manifest, rows)
            for pair in range(1, args.repetitions + 1):
                order = ("task1", "task2") if (pair + args.seed) % 2 else ("task2", "task1")
                for role in order:
                    for mode in modes:
                        key = (scenario, role, pair, mode, False)
                        if key in completed:
                            continue
                        manifest["attempts"] += 1
                        write_json_atomic(manifest_path, manifest)
                        row = run_one(builds[role], fixture, scenario, mode, out, key,
                                      args.timeout_seconds)
                        row.update({"cross_build_scenario": scenario, "build_role": role,
                                    "build_fingerprint": expected_manifest["builds"][role]["sha256"],
                                    "pair_id": pair, "warmup_only": False, "measured": True,
                                    "seed": args.seed, "execution_order": manifest["attempts"]})
                        append_jsonl(out / "paired-samples.jsonl", row)
                        rows.append(row)
                        completed.add(key)
                        completed_count += 1
                        manifest["completed_keys"] = [list(value) for value in sorted(
                            completed, key=lambda value: tuple(str(part) for part in value))]
                        write_json_atomic(manifest_path, manifest)
                        write_outputs(out, manifest, rows)
                        if args.stop_after_samples and completed_count >= args.stop_after_samples:
                            manifest["status"] = "paused_for_resume_test"
                            write_json_atomic(manifest_path, manifest)
                            print(json.dumps({"status": "paused", "completed_samples": completed_count,
                                              "session": str(manifest_path)}))
                            release_session_lock(session_handle)
                            return 75
        manifest["status"] = "completed"
        write_json_atomic(manifest_path, manifest)
        write_outputs(out, manifest, rows)
        print(json.dumps({"status": "completed", "samples": len(rows),
                          "summary": str(out / "paired-summary.json")}))
    except Exception as error:
        manifest["status"] = "interrupted"
        manifest["last_error"] = str(error)
        write_json_atomic(manifest_path, manifest)
        write_outputs(out, manifest, rows)
        raise
    except KeyboardInterrupt:
        manifest["status"] = "interrupted"
        manifest["last_error"] = "keyboard interrupt; completed samples remain durable"
        append_jsonl(out / "attempts.jsonl", {"event": "session_interrupted",
                                              "reason": manifest["last_error"]})
        write_json_atomic(manifest_path, manifest)
        write_outputs(out, manifest, rows)
        raise
    finally:
        if not session_handle.closed:
            release_session_lock(session_handle)


if __name__ == "__main__":
    main()
