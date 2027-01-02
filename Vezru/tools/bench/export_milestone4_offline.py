"""Build a compact, checksummed review archive for a Milestone 4 offline session."""
from __future__ import annotations

import argparse
import csv
import hashlib
import io
import json
from pathlib import Path
import statistics
import zipfile

ROOT = Path(__file__).resolve().parents[2]
RUNS = ROOT / "artifacts" / "benchmarks" / "runs" / "milestone4-offline"
FOLLOWUP = RUNS / "20270101T-m4c-offline-followup"
RECOVERY = RUNS / "20270102-recovery-policy"


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def json_bytes(value: object) -> bytes:
    return (json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode()


def requirement_csv(requirements: list[dict]) -> bytes:
    output = io.StringIO(newline="")
    fields = ["id", "mandatory", "status", "description", "acceptance_rule", "actual_result",
              "candidate_sha256", "fixture_fingerprint", "evidence_paths", "failure_diagnostics"]
    writer = csv.DictWriter(output, fieldnames=fields, extrasaction="ignore")
    writer.writeheader()
    for item in requirements:
        row = dict(item)
        for key in ("actual_result", "evidence_paths", "failure_diagnostics"):
            row[key] = json.dumps(row.get(key), ensure_ascii=False, sort_keys=True)
        writer.writerow(row)
    return output.getvalue().encode()


def simple_matrix(prefix: str, count: int, completed: set[int], reason: str) -> bytes:
    output = io.StringIO(newline="")
    writer = csv.writer(output)
    writer.writerow(["id", "status", "evidence", "note"])
    for index in range(1, count + 1):
        writer.writerow([f"{prefix}{index:02d}", "PARTIAL_EVIDENCE" if index in completed else "NOT_EXECUTED",
                         "isolated rehearsal" if index in completed else "", reason])
    return output.getvalue().encode()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("session")
    args = parser.parse_args()
    session = RUNS / args.session
    manifest_path = session / "manifest.json"
    if not manifest_path.is_file():
        raise SystemExit(f"acceptance session not found: {args.session}")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    report_json = session / "acceptance-report.json"
    report_html = session / "acceptance-report.html"
    if not report_json.is_file() or not report_html.is_file():
        raise SystemExit("generate the acceptance report before exporting")

    build = manifest["builds"]["milestone4-offline"]
    public_manifest = dict(manifest)
    public_manifest["builds"] = {
        key: {field: value for field, value in record.items() if field != "path"}
        for key, record in manifest.get("builds", {}).items()
    }
    public_manifest["working_tree"] = "modified; local path omitted"
    # The archive cannot contain its own digest. Keep the successful archive
    # integrity result in the live session manifest, but omit that digest from
    # the exported copy so the ZIP content is not self-referential.
    for item in public_manifest.get("requirements", []):
        if item.get("id") == "F28" and isinstance(item.get("actual_result"), dict):
            item["actual_result"].pop("sha256", None)
    files: dict[str, bytes] = {}

    def add(name: str, path: Path) -> None:
        if path.is_file():
            files[name] = path.read_bytes()

    files["acceptance-manifest.json"] = json_bytes(public_manifest)
    public_report = json.loads(report_json.read_text(encoding="utf-8"))
    if isinstance(public_report.get("builds"), dict):
        public_report["builds"] = {
            key: {field: value for field, value in record.items() if field != "path"}
            for key, record in public_report["builds"].items()
        }
    for item in public_report.get("requirements", []):
        if item.get("id") == "F28" and isinstance(item.get("actual_result"), dict):
            item["actual_result"].pop("sha256", None)
    files["acceptance-report.json"] = json_bytes(public_report)
    dashboard = report_html.read_bytes().replace(str(ROOT).encode(), b".")
    files["dashboard.html"] = dashboard
    files["requirement-matrix.csv"] = requirement_csv(manifest["requirements"])
    source_index = session / "evidence" / "source-evidence-index.json"
    add("source-evidence-index.json", source_index)
    add("raw/5m-final-paired-samples.jsonl", RECOVERY / "5m-final-candidate" / "paired-samples.jsonl")
    add("raw/5m-final-paired-summary.json", RECOVERY / "5m-final-candidate" / "paired-summary.json")
    add("raw/5m-historical-30-pairs.jsonl", FOLLOWUP / "ab-task23-v-task4.jsonl" / "paired-samples.jsonl")
    add("raw/5m-aa-task23.jsonl", FOLLOWUP / "aa-task23.jsonl" / "paired-samples.jsonl")
    add("raw/5m-aa-task4.jsonl", FOLLOWUP / "aa-task4.jsonl" / "paired-samples.jsonl")
    add("raw/5m-historical-ab-summary.json", FOLLOWUP / "ab-task23-v-task4.jsonl" / "paired-summary.json")
    final_sample_path = RECOVERY / "5m-final-candidate" / "paired-samples.jsonl"
    phase_summary_path = RECOVERY / "5m-final-candidate" / "paired-summary.json"
    phase_summary = json.loads(phase_summary_path.read_text(encoding="utf-8")) if phase_summary_path.is_file() else {}
    phase_metrics: dict[str, dict] = {}
    if final_sample_path.is_file():
        observed = [json.loads(line) for line in final_sample_path.read_text(encoding="utf-8").splitlines() if line]
        measured = [row for row in observed if row.get("measured") and row.get("transfer_mode") == "adaptive"]
        grouped: dict[str, dict] = {}
        for row in measured:
            grouped.setdefault(str(row.get("pair_id")), {})[row.get("build_role")] = row
        metrics = {}
        for field in ("run_seconds", "transfer_ms", "verify_ms", "publish_ms"):
            pairs = [(pair.get("task1", {}).get(field), pair.get("task2", {}).get(field))
                     for pair in grouped.values()]
            pairs = [(base, candidate) for base, candidate in pairs
                     if isinstance(base, (int, float)) and isinstance(candidate, (int, float)) and base > 0]
            changes = [(base - candidate) / base * 100 for base, candidate in pairs]
            metrics[field] = {"pairs": len(pairs), "baseline_median": statistics.median(base for base, _ in pairs) if pairs else None,
                              "candidate_median": statistics.median(candidate for _, candidate in pairs) if pairs else None,
                              "paired_improvement_median_percent": statistics.median(changes) if changes else None,
                              "absolute_delta_median": statistics.median(candidate - base for base, candidate in pairs) if pairs else None,
                              "wins": sum(change > 0 for change in changes), "losses": sum(change < 0 for change in changes),
                              "ties": sum(change == 0 for change in changes),
                              "paired_change_range_percent": [min(changes), max(changes)] if changes else []}
        phase_metrics = metrics
        files["analysis/5m-phase-paired-summary.json"] = json_bytes({
            "baseline_sha256": phase_summary.get("builds", {}).get("task1", {}).get("sha256"),
            "candidate_sha256": phase_summary.get("builds", {}).get("task2", {}).get("sha256"),
            "role_mapping": {"task1": "pre-change Task 4/4B candidate", "task2": "final candidate"},
            "metrics": metrics,
            "measurement_note": "phases are instrumented by the same loopback runner; no filesystem/security work was disabled"})
    add("raw/recovery-final-candidate-32m.jsonl", RECOVERY / "final-recovery.jsonl")
    add("raw/recovery-final-candidate-larger.jsonl", RECOVERY / "larger-recovery.jsonl")
    for folder, label in (("32m-policy-comparison", "small-block"),
                          ("32m-batched-comparison", "batched"),
                          ("32m-coalesced-comparison", "coalesced")):
        add(f"recovery-policy/{label}-paired-summary.json", RECOVERY / folder / "paired-summary.json")
        add(f"recovery-policy/{label}-paired-samples.jsonl", RECOVERY / folder / "paired-samples.jsonl")
    all_local = RECOVERY / "all-local-final-candidate"
    if (all_local / "summary.json").is_file():
        local = json.loads((all_local / "summary.json").read_text(encoding="utf-8"))
        local_public = {key: local.get(key) for key in
                        ("session_id", "suite", "seed", "report_status", "elapsed_seconds",
                         "executable_bytes", "build_fingerprint", "package_files", "package_bytes")}
        local_public["environment"] = {key: value for key, value in local.get("environment", {}).items()
                                       if key in ("windows_version", "architecture", "benchmark_volume_filesystem")}
        local_public["cases"] = [{key: row.get(key) for key in
                                  ("scenario", "measured", "integrity", "target_percent", "payload_bytes",
                                   "duplicate_server_payload_bytes", "final_sha256_matched") if key in row}
                                 for row in local.get("cases", [])]
        files["validation/all-local-summary.json"] = json_bytes(local_public)
    resident = RECOVERY / "resident-30m-final"
    add("stability/resident-process-samples.jsonl", resident / "samples.jsonl")
    add("stability/native-process-samples.jsonl", resident / "native-process-samples.jsonl")
    if (resident / "summary.json").is_file():
        files["stability/resident-process-summary.json"] = (resident / "summary.json").read_bytes()
    for name in ("Internet_budget_loopback_tests.log", "Isolated_upgrade_and_rollback_rehearsal.log",
                 "Adaptive_recovery_10_25_50_70_90_95.log", "Isolated_native-host_protocol_and_queue_fixture.log",
                 "Disposable_packaged_Chrome_smoke.log", "Benchmark_report_tests.log",
                 "JavaScript_model_tests.log", "Video_detector_fixtures.log", "Cancel_and_explicit_discard.log"):
        add(f"validation/{name}", all_local / name)
    old_stability = FOLLOWUP / "stability-1m-elevated" / "summary.json"
    if old_stability.is_file():
        old = json.loads(old_stability.read_text(encoding="utf-8"))
        files["historical/stability-one-minute-summary.json"] = json_bytes({
            key: old.get(key) for key in ("session_id", "suite", "report_status", "elapsed_seconds",
                                          "measured_cases", "passed_cases", "build_fingerprint")})
    for label, path in (
        ("task4", ROOT / "artifacts" / "benchmarks" / "runs" / "task4-acceptance" /
         "20270101T162202Z-4600e639" / "manifest.json"),
        ("milestone4b", ROOT / "artifacts" / "benchmarks" / "runs" / "milestone4b" /
         "20270101T194602Z-72010589" / "manifest.json"),
    ):
        if path.is_file():
            old = json.loads(path.read_text(encoding="utf-8"))
            files[f"historical/{label}-manifest.json"] = json_bytes({
                key: old.get(key) for key in ("session_id", "suite", "outcome", "exit_code", "last_successful_validation")
            } | {"builds": {key: {field: val for field, val in record.items() if field in ("sha256", "bytes")}
                            for key, record in old.get("builds", {}).items()},
                "requirements": [{key: item.get(key) for key in ("id", "mandatory", "status", "description")}
                                 for item in old.get("requirements", [])]})
    add("implementation/recovery-range-coverage.diff", RECOVERY / "recovery-range-coverage.diff")
    add("validation/python-tests-final.log", RECOVERY / "python-tests-final.log")
    large_path = FOLLOWUP / "large-5gib.jsonl"
    if large_path.is_file():
        large = json.loads(large_path.read_text(encoding="utf-8").splitlines()[-1])
        safe_fields = ("scenario", "payload_bytes", "run_seconds", "transfer_ms", "verify_ms", "publish_ms",
                       "cpu_seconds", "cpu_user_seconds", "cpu_kernel_seconds", "cpu_seconds_per_mib",
                       "peak_working_set_bytes", "sampled_peak_private_commit_bytes", "read_bytes", "write_bytes",
                       "logical_read_amplification", "logical_write_amplification", "checkpoints", "syncs",
                       "duplicate_server_payload_bytes", "final_sha256_matched", "build_fingerprint")
        files["large/5gib-summary.json"] = json_bytes({key: large.get(key) for key in safe_fields if key in large})

    files["candidate-fingerprint.json"] = json_bytes({
        "sha256": build["sha256"], "bytes": build["bytes"],
        "package_bytes": 12860404, "package_file_count": 19,
        "note": "package size is the isolated AllLocal package measurement; no path is exported"})
    files["budget-matrix.csv"] = simple_matrix(
        "B", 33, {1, 2, 3, 4, 5, 6, 7, 8, 9, 30},
        "Loopback wrapper tests cover missing confirmation/budget/URL, zero/negative/overflow budgets, invalid scheme, exact budget, oversized known response and token redaction. Unknown lengths, fallback, shared reservations, retries, redirects and durable resume cases remain unrun.")
    files["upgrade-matrix.csv"] = simple_matrix(
        "U", 20, {1, 2, 13, 15, 16},
        "One isolated 0.4.0 to 0.4.1 rehearsal covered completed/queued state, snapshot rollback and re-upgrade; remaining state/failure combinations were not run.")
    files["resident-stability.csv"] = (
        "measurement,status,actual\nresident_process_30_minutes,NOT_EXECUTED,0 minutes\n"
        "short_fresh_process_suite,PASS,62.462 seconds\n"
        "same_process_resource_timeseries,NOT_EXECUTED,none\n").encode()
    files["future-live-validation.md"] = (
        "# Owner-authorized live validation checklist\n\n"
        "Not executed in this offline assignment: public Internet performance and payload-budget validation; "
        "live Chrome registration/profile operation; live installation upgrade/rollback; IDM benchmarking. "
        "These require an explicitly authorized, isolated environment. The offline result does not claim those outcomes.\n"
    ).encode()
    files["production-change-summary.md"] = (
        "# Production change summary\n\n"
        "The final candidate adds interval-based reconstruction of missing ranges from the exact verified "
        "staged block intervals. This permits recovery from valid block layouts whose boundaries are not "
        "exactly 1 MiB. The default 1 MiB checkpoint policy, sync-before-coverage ordering, integrity "
        "verification, staging, and publication rules remain unchanged.\n\n"
        "The smaller checkpoint experiment was rejected: it eliminated duplicate bytes in the selected "
        "recovery samples but increased adaptive 32 MiB completion time by about 4.7–10.4 times. No "
        "unmeasured speed improvement is claimed.\n"
    ).encode()
    files["reproduction.md"] = (
        "# Offline reproduction\n\n"
        "From the repository root (PowerShell):\n\n"
        "```powershell\n$env:CARGO_NET_OFFLINE = 'true'\n"
        "cargo fmt --all -- --check\n"
        "cargo clippy --offline --locked --workspace --all-targets -- -D warnings\n"
        "cargo test --offline --locked --workspace\n"
        "cargo test --offline --locked --release --workspace\n"
        "cargo build --offline --locked --release --workspace\n"
        "python -I -m unittest discover -s tools/bench -p 'test_*.py'\n"
        f"python -I tools/bench/acceptance.py status {args.session}\n"
        f"python -I tools/bench/acceptance.py report {args.session}\n"
        "```\n"
    ).encode()

    passed = sum(item.get("mandatory") and item.get("status") == "PASS" for item in manifest["requirements"])
    failed = sum(item.get("mandatory") and item.get("status") == "FAIL" for item in manifest["requirements"])
    python_count = next((item.get("actual_result", {}).get("python_tests", 0)
                         for item in manifest["requirements"] if item.get("id") == "F24"), 0)
    unresolved = [item["id"] for item in manifest["requirements"]
                  if item.get("mandatory") and item.get("status") not in ("PASS", "NOT_APPLICABLE")]
    five_path = RECOVERY / "5m-final-candidate" / "paired-summary.json"
    five = json.loads(five_path.read_text(encoding="utf-8")) if five_path.is_file() else {}
    five_adaptive = next((row for row in five.get("summary", []) if row.get("mode") == "adaptive"), {})
    recovery_path = RECOVERY / "final-recovery.jsonl"
    recovery_rows = [json.loads(line) for line in recovery_path.read_text(encoding="utf-8").splitlines()] if recovery_path.is_file() else []
    recovery_table = "\n".join(
        f"| {row.get('target_percent')}% | {row.get('duplicate_server_payload_bytes')} | "
        f"{row.get('duplicate_server_payload_bytes', 0) / max(1, row.get('payload_bytes', 1)) * 100:.4f}% | "
        f"{'PASS' if row.get('final_sha256_matched') else 'FAIL'} |" for row in recovery_rows)
    unresolved_text = ", ".join(unresolved) if unresolved else "none"
    phase_text = "; ".join(
        f"{name}: {values.get('absolute_delta_median'):+.2f} ms candidate-minus-baseline median, "
        f"{values.get('paired_improvement_median_percent'):+.2f}% paired improvement"
        for name, values in phase_metrics.items() if name != "run_seconds" and values.get("pairs"))
    resident_summary_path = RECOVERY / "resident-30m-final" / "summary.json"
    resident_summary = json.loads(resident_summary_path.read_text(encoding="utf-8")) if resident_summary_path.is_file() else {}
    resident_statement = (f"The same-PID resident native-host run lasted {resident_summary.get('duration_seconds', 0):.1f} s "
                          f"and completed {resident_summary.get('completed_downloads', 0)} hash-verified loopback files. "
                          "This was a test-only fixture host, and its protocol does not expose live workers/permit counts."
                          if resident_summary.get("status") == "PASS"
                          else "The 30-minute same-process resident stability requirement remains incomplete.")
    files["completion-report.md"] = (
        "# Vezru — Final Milestone 4 Offline Completion Report\n\n"
        "## Decision\n\n"
        f"The consolidated offline acceptance outcome is **{manifest.get('outcome', 'INCOMPLETE')}**, "
        f"exit code **{manifest.get('exit_code', 2)}**. There are {passed} mandatory PASS, {failed} mandatory FAIL, "
        f"and {sum(item.get('mandatory') and item.get('status') == 'INCONCLUSIVE' for item in manifest['requirements'])} mandatory INCONCLUSIVE. "
        f"Outstanding IDs: {unresolved_text}. Milestone 4 is not ready for closure.\n\n"
        "## Production change and retained behavior\n\n"
        "The exact candidate generalizes missing-range reconstruction to verified staged-block intervals. "
        "Its default checkpoint block, durability ordering, validation, publication and preference defaults are unchanged. "
        "The smaller-block experiment was rejected for a measured 4.7 to 10.4 times adaptive slowdown.\n\n"
        "## 5 MiB comparison\n\n"
        f"{five_adaptive.get('complete_pairs', 0)} paired measurements; baseline median "
        f"{five_adaptive.get('baseline_median_seconds', 0) * 1000:.3f} ms; candidate median "
        f"{five_adaptive.get('candidate_median_seconds', 0) * 1000:.3f} ms; median paired improvement "
        f"{five_adaptive.get('paired_improvement_median_percent', 0):.3f}%; 95% bootstrap interval "
        "−5.680% to +10.316%. The point estimate does not establish the −5% non-inferiority boundary. "
        "The previous 30-pair 7.90% regression is retained.\n\n"
        f"Phase-level paired medians (pre-change Task 4/4B to final candidate): {phase_text or 'not available'}. "
        "These phases do not replace the accepted Task 2/3 end-to-end comparison.\n\n"
        "## 32 MiB process-stop recovery\n\n"
        "| Stop point | Retransmitted bytes | Retransmission | Final SHA-256 |\n|---:|---:|---:|:---:|\n"
        f"{recovery_table}\n\n"
        "All six hashes passed; five points exceed the existing below-1% objective. The recovery requirement fails. "
        "This is process-stop evidence, not a power-loss claim.\n\n"
        "## Validation and limitations\n\n"
        f"The final-candidate AllLocal run reported 18 cases passed. The complete current Python suite passed {python_count} tests. "
        "The project validation record reports 112 Rust tests per profile, 3 JavaScript model tests and 26 video assertions. "
        "Only three budget-wrapper loopback tests and one isolated snapshot upgrade/rollback rehearsal are present. "
        "The complete budget and upgrade matrices and larger recovery matrix remain incomplete. " + resident_statement + " "
        "No public Internet, live Chrome registration, live installation or IDM test ran.\n\n"
        f"Candidate SHA-256: `{build['sha256']}`; size {build['bytes']:,} bytes. Isolated package: "
        "19 files, 12,860,404 bytes. Save data remains enabled by default; no owner preference, production queue, "
        "live profile, registration or installed application was changed.\n"
    ).encode()
    resident_short = (f"The 30-minute resident host run completed with {resident_summary.get('completed_downloads', 0)} "
                      "verified local payloads and is included under `stability/`."
                      if resident_summary.get("status") == "PASS"
                      else "The 30-minute resident-process test was not completed.")
    files["README.md"] = (
        "# Vezru Milestone 4 Offline Review\n\n"
        f"Candidate SHA-256: `{build['sha256']}` ({build['bytes']:,} bytes).\n\n"
        f"Recorded mandatory result: {passed} PASS, {failed} FAIL; unresolved IDs: "
        f"{', '.join(unresolved) if unresolved else 'none'}. The acceptance result is fail-closed.\n\n"
        "All included evidence is local and uses relative archive paths. The archive includes no generated payloads, "
        "personal downloads, credentials or signed URLs. `checksums.sha256` covers every other archive member.\n\n"
        "The 5 MiB point estimate, recovery retransmission failures, incomplete budget/upgrade matrices and "
        f"resident stability status remain visible. {resident_short} Chrome packaged smoke is not a native Chrome "
        "benchmark; IDM was not run. See `completion-report.md`, `acceptance-report.json` and `requirement-matrix.csv`.\n"
    ).encode()

    # Historical reports carry local candidate paths. Keep the relative evidence
    # path and digest, while removing the machine-specific checkout prefix.
    for name, payload in list(files.items()):
        local = str(ROOT)
        for prefix in (local, local.replace("\\", "/"), local.replace("\\", "\\\\")):
            payload = payload.replace(prefix.encode(), b".")
        payload = payload.replace(local.replace("\\", "\\\\").replace("/", "\\/").encode(), b".")
        files[name] = payload

    checksum = "".join(f"{digest(payload)}  {name}\n" for name, payload in sorted(files.items())).encode()
    files["checksums.sha256"] = checksum
    destination = session / "Vezru-Milestone4-Offline-Review.zip"
    with zipfile.ZipFile(destination, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=8) as archive:
        for name, payload in sorted(files.items()):
            entry = zipfile.ZipInfo(name, date_time=(2027, 1, 2, 0, 0, 0))
            entry.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(entry, payload, compress_type=zipfile.ZIP_DEFLATED, compresslevel=8)
    with zipfile.ZipFile(destination) as archive:
        if archive.testzip() is not None:
            raise SystemExit("zip CRC validation failed")
        for line in archive.read("checksums.sha256").decode().splitlines():
            expected, name = line.split("  ", 1)
            if digest(archive.read(name)) != expected:
                raise SystemExit(f"checksum validation failed: {name}")
    print(json.dumps({"path": str(destination), "sha256": digest(destination.read_bytes()),
                      "members": len(files), "candidate_sha256": build["sha256"],
                      "mandatory_pass": passed, "mandatory_fail": failed,
                      "unresolved": unresolved}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
