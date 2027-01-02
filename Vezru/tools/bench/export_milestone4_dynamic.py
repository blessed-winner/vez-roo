"""Export a path-scrubbed, checksummed review archive from one persisted M4 run."""
from __future__ import annotations

import argparse
import csv
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import zipfile

ROOT = Path(__file__).resolve().parents[2]
RUNS = ROOT / "artifacts" / "benchmarks" / "runs" / "milestone4-offline"


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def public_json(value):
    if isinstance(value, dict):
        result = {}
        for key, item in value.items():
            if key == "path":
                continue
            result[key] = public_json(item)
        return result
    if isinstance(value, list):
        return [public_json(item) for item in value]
    return value


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("session")
    args = parser.parse_args()
    session = RUNS / args.session
    manifest_path = session / "manifest.json"
    report_path = session / "acceptance-report.json"
    if not manifest_path.is_file() or not report_path.is_file():
        raise SystemExit("session manifest and independently regenerated report are required")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    report = json.loads(report_path.read_text(encoding="utf-8"))
    if manifest.get("exit_code") != report.get("exit_code") or manifest.get("outcome") != report.get("outcome"):
        raise SystemExit("persisted report disagrees with manifest outcome")
    if manifest.get("session_id") != args.session or report.get("session_id") != args.session:
        raise SystemExit("report identity mismatch")
    expected_ids = [row.get("id") for row in manifest.get("requirements", [])]
    if expected_ids != [row.get("id") for row in report.get("requirements", [])]:
        raise SystemExit("report requirement order differs from the persisted manifest")
    for left, right in zip(manifest["requirements"], report["requirements"]):
        if left.get("status") != right.get("status") or left.get("actual_result") != right.get("actual_result"):
            raise SystemExit(f"report requirement disagrees with persisted outcome: {left.get('id')}")
        for reference in left.get("evidence_paths", []):
            if not (session / reference).is_file():
                raise SystemExit(f"persisted evidence reference is missing: {left.get('id')} -> {reference}")
    candidate_path = Path(manifest["builds"]["milestone4-offline"]["path"])
    if not candidate_path.is_file() or digest(candidate_path.read_bytes()) != manifest["builds"]["milestone4-offline"]["sha256"]:
        raise SystemExit("frozen candidate fingerprint does not match its executable")
    mandatory = [row for row in manifest["requirements"] if row.get("mandatory")]
    expected_code = (1 if any(row["status"] == "FAIL" for row in mandatory) else
                     2 if any(row["status"] not in {"PASS", "NOT_APPLICABLE"} for row in mandatory) else 0)
    if expected_code != manifest.get("exit_code"):
        raise SystemExit("aggregate acceptance exit code does not follow mandatory requirement outcomes")
    html_path = session / "acceptance-report.html"
    if not html_path.is_file() or manifest.get("outcome", "") not in html_path.read_text(encoding="utf-8"):
        raise SystemExit("HTML dashboard is missing or disagrees with the acceptance outcome")
    for filename, expected_count in (("budget-matrix.csv", 33), ("upgrade-matrix.csv", 20),
                                     ("finalization-matrix.csv", 15)):
        with (session / filename).open(newline="", encoding="utf-8") as stream:
            rows = list(csv.DictReader(stream))
        if len(rows) != expected_count or len({row.get("requirement_id") for row in rows}) != expected_count:
            raise SystemExit(f"scenario matrix is incomplete or contains duplicate rows: {filename}")
    files: dict[str, bytes] = {}

    def add(name: str, path: Path, *, json_scrub: bool = False) -> None:
        if not path.is_file():
            return
        if json_scrub:
            value = public_json(json.loads(path.read_text(encoding="utf-8")))
            files[name] = (json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode()
        else:
            files[name] = path.read_bytes()

    files["acceptance/manifest.json"] = (json.dumps(public_json(manifest), indent=2, sort_keys=True,
                                                       ensure_ascii=False) + "\n").encode()
    files["acceptance/report.json"] = (json.dumps(public_json(report), indent=2, sort_keys=True,
                                                     ensure_ascii=False) + "\n").encode()
    html_path = session / "acceptance-report.html"
    if html_path.is_file():
        files["acceptance/dashboard.html"] = html_path.read_bytes().replace(str(ROOT).encode(), b".")
    for name in ("attempts.jsonl", "budget-matrix.csv", "upgrade-matrix.csv", "finalization-matrix.csv"):
        add(f"acceptance/{name}", session / name)
    for source in sorted((session / "provider-results").glob("*")):
        if source.is_file():
            if source.suffix == ".log":
                files[f"providers/{source.name}"] = source.read_bytes().replace(str(ROOT).encode(), b".")
            else:
                add(f"providers/{source.name}", source, json_scrub=source.suffix == ".json")
    for source in sorted((session / "imported-performance").glob("*")):
        if source.is_file():
            add(f"performance/{source.name}", source, json_scrub=source.suffix == ".json")
    for source in sorted((session / "imported-resident").glob("*")):
        if source.is_file():
            add(f"stability/{source.name}", source, json_scrub=source.suffix == ".json")
    for source in sorted((session / "evidence").rglob("*")):
        if source.is_file():
            relative = source.relative_to(session / "evidence").as_posix()
            add(f"evidence/{relative}", source, json_scrub=source.suffix == ".json")

    recovery = RUNS / "20270102-recovery-policy"
    for filename in ("final-recovery.jsonl", "larger-recovery.jsonl", "recovery.jsonl",
                     "recovery-r2.jsonl", "python-tests-final.log"):
        add(f"recovery/{filename}", recovery / filename)
    for folder, label in (("32m-policy-comparison", "small-block"),
                          ("32m-batched-comparison", "batched"),
                          ("32m-coalesced-comparison", "coalesced")):
        add(f"recovery/{label}-paired-summary.json", recovery / folder / "paired-summary.json", json_scrub=True)
        add(f"recovery/{label}-paired-samples.jsonl", recovery / folder / "paired-samples.jsonl")
    all_local = recovery / "all-local-final-candidate"
    for source in sorted(all_local.glob("*.log")):
        if source.name in {"isolated-package-build.log", "Internet_budget_loopback_tests.log",
                           "Isolated_upgrade_and_rollback_rehearsal.log",
                           "Isolated_native-host_protocol_and_queue_fixture.log",
                           "Disposable_packaged_Chrome_smoke.log", "JavaScript_model_tests.log",
                           "Video_detector_fixtures.log", "Benchmark_report_tests.log"}:
            raw = source.read_bytes().replace(str(ROOT).encode(), b".")
            files[f"validation/{source.name}"] = raw
    if (recovery / "cpu-100x1m-final" / "paired-summary.json").is_file():
        add("performance/accepted-cpu-summary.json", recovery / "cpu-100x1m-final" / "paired-summary.json", json_scrub=True)
        add("performance/accepted-cpu-samples.jsonl", recovery / "cpu-100x1m-final" / "paired-samples.jsonl")
    if (recovery / "5m-final-candidate-30pair" / "paired-summary.json").is_file():
        add("performance/accepted-5m-summary.json", recovery / "5m-final-candidate-30pair" / "paired-summary.json", json_scrub=True)
        add("performance/accepted-5m-samples.jsonl", recovery / "5m-final-candidate-30pair" / "paired-samples.jsonl")
    files["recovery/policy-analysis.md"] = ("""# Recovery policy evidence and decision

The original process-stop requirement remains below 1% retransmission. The six 32 MiB final-candidate observations are retained in `final-recovery.jsonl`; all final SHA-256 checks matched. Retransmitted bytes were 327,680; 1,114,112; 1,114,112; 1,572,864; 917,504; and 1,572,864, or 0.9766%, 3.3203%, 3.3203%, 4.6875%, 2.7344%, and 4.6875%. Five of six exceed the original objective. No evidence supports waiving it.

The differences equal payload sent before termination but not durably checkpointed; no acknowledged durable bytes were shown as unnecessarily repeated. The recorded application-owned uncommitted span was 327,680 to 1,572,864 bytes (0.3125 to 1.5 MiB). Transport bytes still in flight and graceful-pause behavior were not measured by this process-stop suite. All six recovered outputs passed independent SHA-256.

Suggested owner decision for abrupt process-stop behavior: consider a separate 5% retransmission ceiling while retaining below 1% for graceful pause. The observed maximum is 4.6875%, leaving only 0.3125 percentage points of headroom. Keep the current 1 MiB checkpoint policy; smaller checkpoint experiments cost about 4.7 to 10.4 times ordinary adaptive completion time. This is an analysis only and is not adopted by the runner.
""").encode()

    implementation = [
        "tools/bench/acceptance.py", "tools/bench/test_acceptance.py",
        "tools/bench/loopback.py", "tools/bench/test_public_internet_budget.py",
        "tools/bench/public-internet.ps1", "tools/bench/upgrade_rehearsal.py",
        "tools/bench/export_milestone4_dynamic.py", "tools/visual/model.test.mjs",
        "extension/model.js", "extension/worker.js", "extension/video.js",
        "crates/engine/src/queue/storage.rs", "crates/engine/src/queue/transfer.rs",
        "crates/engine/src/queue/tests.rs", "crates/engine/src/queue.rs",
    ]
    for relative in implementation:
        add(f"source/{relative}", ROOT / relative)

    candidate = manifest["builds"]["milestone4-offline"]
    files["candidate/fingerprint.json"] = (json.dumps({"sha256": candidate["sha256"],
        "bytes": candidate["bytes"], "candidate_version": "vezru 0.4.1"}, indent=2) + "\n").encode()
    files["reproduction.md"] = (f"""# Reproduction

From the repository root in PowerShell, with cached dependencies available:

```powershell
$env:CARGO_NET_OFFLINE = 'true'
python -I tools/bench/acceptance.py status {args.session}
python -I tools/bench/acceptance.py resume {args.session}
python -I tools/bench/acceptance.py report {args.session}
```

The execution session is `{args.session}`. Acceptance is dynamically evaluated from stored evidence.
The frozen candidate SHA-256 is `{candidate['sha256']}`.
""").encode()
    files["diagnostics/failure-history.md"] = ("""# Execution and evaluation failure history

- The first fresh run rejected imported 30-minute resident evidence because it treated one continuous process exercise as 30 separate repetitions. The evaluator now validates the declared same-process scope and requires one completed exercise; F17 and F18 pass with 1,801 seconds and 179 samples.
- Initial unprivileged Python integration attempts hit Windows error 5 in Vezru's protected staging directory. The loopback fixtures themselves did not receive those failed requests. The same disposable integration tests passed under the authorized elevated test process. The PowerShell wrapper now emits URL-redacted native diagnostics.
- The first performance evidence import selected a provider session that did not contain the raw pair files. A separate explicit performance-session import was added, and the current session validates 30 pairs and 10 CPU pairs against their recorded candidate and baseline fingerprints.
- Current final-candidate 5 MiB paired evidence yields a +5.293% median but a bootstrap 95% lower bound of -5.862%, so the preserved -5% objective remains INCONCLUSIVE. The accepted historical result remains in the archive separately.
- Current status is not a passing completeness claim: budget, upgrade and finalization scenario omissions remain visible as NOT_EXECUTED, and the aggregate exits 2.
""").encode()
    inventory = {name: digest(content) for name, content in sorted(files.items())}
    if digest((ROOT / "tools/bench/acceptance.py").read_bytes()) != digest(files["source/tools/bench/acceptance.py"]):
        raise SystemExit("archive runner source is not the implementation that produced the persisted outcomes")
    files["evidence-inventory.json"] = (json.dumps(inventory, indent=2, sort_keys=True) + "\n").encode()
    checksum_text = "".join(f"{digest(content)}  {name}\n" for name, content in sorted(files.items()))
    files["SHA256SUMS"] = checksum_text.encode()

    archive = RUNS / "Vezru-Milestone4-Final-Review-v3.zip"
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as output:
        for name, content in sorted(files.items()):
            if PurePosixPath(name).is_absolute() or ".." in PurePosixPath(name).parts:
                raise SystemExit(f"unsafe archive path: {name}")
            output.writestr(name, content)
    with zipfile.ZipFile(archive, "r") as check:
        if check.testzip() is not None:
            raise SystemExit("ZIP CRC validation failed")
        reopened = {name: check.read(name) for name in check.namelist()}
    for line in reopened["SHA256SUMS"].decode().splitlines():
        expected, name = line.split("  ", 1)
        if name not in reopened or digest(reopened[name]) != expected:
            raise SystemExit(f"archive checksum mismatch: {name}")
    for name in reopened:
        if name.startswith("source/"):
            continue
        body = reopened[name].decode("utf-8", "ignore")
        if re.search(r"(?i)C:\\Users\\[^\\/\s]+\\|C:/Users/[^/\s]+/", body):
            raise SystemExit(f"personal path found in archive entry: {name}")
    print(json.dumps({"archive": str(archive.relative_to(ROOT)), "sha256": digest(archive.read_bytes()),
                      "entries": len(reopened), "bytes": archive.stat().st_size,
                      "session": args.session}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
