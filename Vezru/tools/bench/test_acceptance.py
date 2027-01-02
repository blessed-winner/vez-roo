import json
import shutil
import tempfile
import unittest
import uuid
from pathlib import Path
from unittest.mock import patch

import acceptance

# Keep test scratch under the writable checkout. Managed Windows temp roots can
# inherit restricted ACLs that make cleanup and evidence tests fail before the
# behavior under test runs.
TEST_TEMP = Path(__file__).parents[2] / ".bench-tmp" / "acceptance-tests"
TEST_TEMP.mkdir(parents=True, exist_ok=True)

class InheritedAclTemporaryDirectory:
    """Test scratch directories with inherited Windows ACLs."""
    def __init__(self, suffix=None, prefix="tmp", dir=None, ignore_cleanup_errors=False):
        base = Path(dir) if dir else TEST_TEMP
        base.mkdir(parents=True, exist_ok=True)
        self.name = str(base / f"{prefix}{uuid.uuid4().hex}{suffix or ''}")
        Path(self.name).mkdir()

    def __enter__(self):
        return self.name

    def __exit__(self, exc_type, exc, tb):
        shutil.rmtree(self.name)

tempfile.TemporaryDirectory = InheritedAclTemporaryDirectory


def sample_manifest():
    return {"session_id": "test", "fixture_version": acceptance.FIXTURE_VERSION,
        "builds": {"task3": {"sha256": "a" * 64}},
        "requirements": [{"id": "T", "mandatory": True, "status": "PENDING",
            "required_repetitions": 1, "completed_repetitions": 0,
            "build_fingerprint": None, "fixture_fingerprint": None,
            "evidence_paths": [], "failure_diagnostics": []}]}


class AcceptanceTests(unittest.TestCase):
    def test_registered_provider_executes_and_replaces_outcome_from_real_exit_code(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            provider = root / "provider.py"
            provider.write_text("print('assertion failed')\nraise SystemExit(7)\n", encoding="utf-8")
            command = [acceptance.sys.executable, "-I", str(provider)]
            with patch.dict(acceptance.M4_PROVIDER_COMMANDS, {"dynamic_test": command}):
                first = acceptance._run_m4_provider("dynamic_test", root / "session", "a" * 64, "fixture", 10)
                self.assertEqual(first["status"], "FAIL")
                log = root / "session" / "provider-results" / "dynamic_test.log"
                self.assertIn("assertion failed", log.read_text(encoding="utf-8"))
                provider.write_text("print('assertion passed')\nraise SystemExit(0)\n", encoding="utf-8")
                second = acceptance._run_m4_provider("dynamic_test", root / "session", "a" * 64, "fixture", 10)
                self.assertEqual(second["status"], "PASS")
                self.assertEqual(second["return_code"], 0)
                self.assertIn("assertion passed", log.read_text(encoding="utf-8"))

    def test_compatible_completed_provider_is_reused_but_candidate_change_reruns(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            marker = root / "count.txt"
            provider = root / "provider.py"
            provider.write_text(
                f"from pathlib import Path\np=Path({str(marker)!r})\np.write_text(str(int(p.read_text())+1) if p.exists() else '1')\n",
                encoding="utf-8")
            with patch.dict(acceptance.M4_PROVIDER_COMMANDS,
                            {"counted_test": [acceptance.sys.executable, "-I", str(provider)]}):
                first = acceptance._run_m4_provider("counted_test", root / "session", "a" * 64, "fixture", 10)
                cached = acceptance._run_m4_provider("counted_test", root / "session", "a" * 64, "fixture", 10)
                changed = acceptance._run_m4_provider("counted_test", root / "session", "b" * 64, "fixture", 10)
                self.assertEqual((first["status"], cached["status"], changed["status"]), ("PASS", "PASS", "PASS"))
                self.assertEqual(marker.read_text(encoding="utf-8"), "2")

    def test_pair_evaluator_rejects_missing_payload_sha256(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            baseline, candidate = "b" * 64, "a" * 64
            rows = []
            for role, fingerprint, elapsed in (("task1", baseline, 1.0), ("task2", candidate, 0.9)):
                rows.append({"measured": True, "transfer_mode": "adaptive", "pair_id": 1,
                    "build_role": role, "build_fingerprint": fingerprint, "run_seconds": elapsed,
                    "job_results": [{"sha256_verified": True, "sha256": "c" * 64}]})
            summary = {"session_status": "completed", "builds": {"task1": {"sha256": baseline},
                "task2": {"sha256": candidate}}, "summary": [{"mode": "adaptive", "complete_pairs": 1}]}
            summary_path, samples_path = root / "summary.json", root / "samples.jsonl"
            summary_path.write_text(json.dumps(summary), encoding="utf-8")
            samples_path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            self.assertTrue(acceptance._m4_validate_pair_evidence(
                summary_path, samples_path, candidate, baseline, 1, "adaptive")["valid"])
            rows[1]["job_results"][0].pop("sha256")
            samples_path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            self.assertFalse(acceptance._m4_validate_pair_evidence(
                summary_path, samples_path, candidate, baseline, 1, "adaptive")["valid"])
            rows[1]["job_results"][0]["sha256"] = "c" * 64
            samples_path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            self.assertFalse(acceptance._m4_validate_pair_evidence(
                summary_path, samples_path, candidate, "d" * 64, 1, "adaptive")["valid"])
            self.assertFalse(acceptance._m4_validate_pair_evidence(
                summary_path, samples_path, candidate, baseline, 2, "adaptive")["valid"])

    def test_provider_with_skipped_test_result_cannot_be_passed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            provider = root / "skipped.py"
            provider.write_text("print('Ran 1 test\\n\\nOK (skipped=1)')\n", encoding="utf-8")
            with patch.dict(acceptance.M4_PROVIDER_COMMANDS,
                            {"python_suite": [acceptance.sys.executable, "-I", str(provider)]}):
                result = acceptance._run_m4_provider("python_suite", root / "session", "a" * 64, "fixture", 10)
                self.assertEqual(result["status"], "FAIL")
                self.assertEqual(result["parsed"]["tests_skipped"], 1)

    def test_milestone4_report_rejects_blank_rule_and_stale_candidate_field(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            candidate = directory / "candidate.exe"
            candidate.write_bytes(b"candidate")
            digest = acceptance.sha256(candidate)
            item = {"id": "F23", "mandatory": True, "status": "PENDING",
                    "required_repetitions": 1, "completed_repetitions": 0,
                    "acceptance_rule": "candidate must be immutable",
                    "candidate_sha256": digest, "evidence_paths": [],
                    "failure_diagnostics": []}
            data = {"suite": "milestone4-offline", "builds": {
                "milestone4-offline": {"sha256": digest}, "task3": {"sha256": digest}},
                "fixture_version": "test", "requirements": [item]}
            self.assertEqual(acceptance.evaluate(directory, data)[0], "INCOMPLETE")
            item["acceptance_rule"] = ""
            item["candidate_sha256"] = "0" * 64
            outcome, code, diagnostics = acceptance.evaluate(directory, data)
            self.assertEqual((outcome, code), ("EVIDENCE_INVALID", 3))
            self.assertTrue(any("missing acceptance rule" in value for value in diagnostics))
            self.assertTrue(any("candidate fingerprint field" in value for value in diagnostics))

    def pass_one(self, directory, data):
        (directory / "proof.txt").write_text("ok", encoding="utf-8")
        item = data["requirements"][0]
        item.update(status="PASS", completed_repetitions=1,
            build_fingerprint=data["builds"]["task3"]["sha256"],
            fixture_fingerprint=str(data["fixture_version"]), evidence_paths=["proof.txt"])

    def test_complete_valid_manifest_passes(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d); data = sample_manifest(); self.pass_one(path, data)
            self.assertEqual(acceptance.evaluate(path, data)[1], 0)

    def test_missing_mandatory_requirement_fails_closed(self):
        with tempfile.TemporaryDirectory() as d:
            outcome, code, missing = acceptance.evaluate(Path(d), sample_manifest())
            self.assertEqual((outcome, code), ("INCOMPLETE", 2)); self.assertEqual(missing, ["T"])

    def test_pass_without_evidence_is_invalid(self):
        with tempfile.TemporaryDirectory() as d:
            data=sample_manifest(); x=data["requirements"][0]
            x.update(status="PASS", completed_repetitions=1, build_fingerprint="a"*64,
                     fixture_fingerprint=str(data["fixture_version"]))
            self.assertEqual(acceptance.evaluate(Path(d), data)[1], 3)

    def test_failed_behavioral_assertion_is_not_success(self):
        with tempfile.TemporaryDirectory() as d:
            data=sample_manifest(); data["requirements"][0]["status"]="FAIL"
            self.assertEqual(acceptance.evaluate(Path(d), data)[:2], ("FAILED", 1))

    def test_failure_exit_still_lists_every_other_incomplete_requirement(self):
        with tempfile.TemporaryDirectory() as d:
            data = sample_manifest()
            data["requirements"].append({"id": "SECOND", "mandatory": True,
                "status": "INCONCLUSIVE", "required_repetitions": 1,
                "completed_repetitions": 0, "evidence_paths": [], "failure_diagnostics": []})
            data["requirements"][0]["status"] = "FAIL"
            outcome, code, outstanding = acceptance.evaluate(Path(d), data)
            self.assertEqual((outcome, code), ("FAILED", 1))
            self.assertEqual(outstanding, ["T", "SECOND"])

    def test_milestone4b_manifest_contains_explicit_pending_requirements(self):
        rows = acceptance.milestone4b_requirements()
        ids = {row["id"] for row in rows}
        self.assertIn("B4B-01.01", ids)
        self.assertIn("B4B-05.03", ids)
        self.assertTrue(all(row["mandatory"] and row["status"] == "PENDING" for row in rows))
        self.assertTrue(all(row["required_evidence"] and row["validation_command"] == "PENDING" for row in rows))

    def test_milestone4b_session_preserves_candidate_and_prior_evidence(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            with patch.object(acceptance, "MILESTONE4B_RUNS", root):
                directory = acceptance.new_milestone4b_session()
                data = json.loads((directory / "manifest.json").read_text(encoding="utf-8"))
                candidate = Path(data["builds"]["milestone4b"]["path"])
                self.assertEqual(acceptance.sha256(candidate),
                    "cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759")
                self.assertEqual(data["inherited_task4_session"], "20270101T162202Z-4600e639")
                self.assertTrue(any(row["id"] == "A26.02" for row in data["requirements"]))
                self.assertTrue(any(row["id"] == "B4B-01.01" for row in data["requirements"]))
                self.assertEqual(data["outcome"], "INCOMPLETE")

    def test_milestone4b_loader_rejects_changed_candidate_copy(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            with patch.object(acceptance, "MILESTONE4B_RUNS", root):
                directory = acceptance.new_milestone4b_session()
                candidate = directory / "candidate-milestone4b.exe"
                with candidate.open("ab") as stream:
                    stream.write(b"changed")
                with self.assertRaisesRegex(ValueError, "candidate changed"):
                    acceptance.load_milestone4b_session(directory.name)

    def test_milestone4b_loader_invalidates_fresh_result_when_runner_changes(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            with patch.object(acceptance, "MILESTONE4B_RUNS", root):
                directory = acceptance.new_milestone4b_session()
                manifest_path = directory / "manifest.json"
                data = json.loads(manifest_path.read_text(encoding="utf-8"))
                row = next(item for item in data["requirements"] if item["id"] == "B4B-05.03")
                row.update(status="PASS", evidence_class="fresh-final-candidate",
                    build_fingerprint=data["builds"]["milestone4b"]["sha256"],
                    source_fingerprint=acceptance.source_identity(),
                    fixture_content_fingerprint=acceptance.fixture_identity(),
                    runner_fingerprint="stale-runner-fingerprint")
                manifest_path.write_text(json.dumps(data), encoding="utf-8")
                _, loaded = acceptance.load_milestone4b_session(directory.name)
                row = next(item for item in loaded["requirements"] if item["id"] == "B4B-05.03")
                self.assertEqual(row["status"], "INVALIDATED")
                self.assertIn("runner fingerprint changed", row["failure_diagnostics"][0])

    def test_running_invocation_is_incomplete(self):
        with tempfile.TemporaryDirectory() as d:
            data=sample_manifest(); data["requirements"][0]["status"]="RUNNING"
            self.assertEqual(acceptance.evaluate(Path(d), data)[1], 2)

    def test_interrupted_check_resumes_without_repeating_completed_check(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); data=sample_manifest(); calls=[]
            def stop_second(command, **kwargs):
                calls.append(command)
                if len(calls)==2: raise KeyboardInterrupt("controlled test interruption")
                return type("P", (), {"returncode":0})()
            with patch.object(acceptance.subprocess, "run", side_effect=stop_second):
                with self.assertRaises(KeyboardInterrupt): acceptance.run_checks(path, data)
            self.assertEqual(next(iter(data["checks"].values()))["status"], "PASS")
            self.assertIn("PARTIAL", [x["status"] for x in data["checks"].values()])
            calls.clear()
            def finish(command, **kwargs):
                calls.append(command)
                if "unittest" in command:
                    kwargs["stdout"].write("Ran 16 tests in 0.2s\n\nOK\n")
                return type("P", (), {"returncode":0})()
            with patch.object(acceptance.subprocess, "run", side_effect=finish):
                self.assertEqual(acceptance.run_checks(path, data), 2)
            self.assertEqual(len(calls), 5, "one completed check must be resumed without duplication")

    def test_duplicate_trial_is_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); comp={"build":"x","fixture":2}
            row={"trial_id":"p1","compatibility":comp}
            acceptance.record_trial(path,row,comp)
            with self.assertRaisesRegex(ValueError,"duplicate"):
                acceptance.record_trial(path,row,comp)

    def test_incompatible_trial_is_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaisesRegex(ValueError,"compatibility"):
                acceptance.record_trial(Path(d),{"trial_id":"p1","compatibility":{"fixture":1}},
                                        {"fixture":2})

    def test_changed_executable_invalidates_pass(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); data=sample_manifest(); self.pass_one(path,data)
            data["builds"]["task3"]["sha256"]="b"*64
            self.assertEqual(acceptance.evaluate(path,data)[1],3)

    def test_changed_fixture_invalidates_pass(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); data=sample_manifest(); self.pass_one(path,data)
            data["fixture_version"] += 1
            self.assertEqual(acceptance.evaluate(path,data)[1],3)

    def test_not_applicable_requires_technical_reason(self):
        with tempfile.TemporaryDirectory() as d:
            data=sample_manifest()
            with self.assertRaisesRegex(ValueError,"justification"):
                acceptance.validate_record(data,"T","NOT_APPLICABLE",[])

    def test_report_generation_failure_is_propagated(self):
        with tempfile.TemporaryDirectory() as d:
            with patch.object(acceptance,"atomic_json",side_effect=OSError("injected report failure")):
                with self.assertRaisesRegex(OSError,"report failure"):
                    acceptance.write_report(Path(d),sample_manifest())

    def test_atomic_manifest_replace_retries_transient_windows_lock(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "manifest.json"
            real_replace = acceptance.os.replace
            calls = []
            def replace_once_locked(source, destination):
                calls.append(1)
                if len(calls) == 1:
                    raise PermissionError("transient test lock")
                return real_replace(source, destination)
            with patch.object(acceptance.os, "replace", side_effect=replace_once_locked):
                acceptance.atomic_json(path, {"status": "complete"})
            self.assertEqual(len(calls), 2)
            self.assertEqual(json.loads(path.read_text(encoding="utf-8")), {"status": "complete"})

    def test_report_writes_printable_self_contained_html(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); outcome,code,_=acceptance.write_report(path,sample_manifest())
            self.assertEqual((outcome,code), ("INCOMPLETE",2))
            dashboard=(path/"acceptance-report.html").read_text(encoding="utf-8")
            self.assertIn("@media print",dashboard)
            self.assertIn("Vezru Task 2 and Task 3 Acceptance",dashboard)

    def test_source_change_invalidates_compatible_pass(self):
        with tempfile.TemporaryDirectory() as d:
            root=Path(d); path=root/"session"; path.mkdir(); data=sample_manifest(); self.pass_one(path,data)
            item=data["requirements"][0]; item["source_fingerprint"]="old-source"
            data["fixture_fingerprint"]=acceptance.fixture_identity()
            (path/"manifest.json").write_text(json.dumps(data),encoding="utf-8")
            with patch.object(acceptance,"RUNS",root), patch.object(acceptance,"source_identity",return_value="new-source"):
                _,loaded=acceptance.load_session(str(path))
            self.assertEqual(loaded["requirements"][0]["status"],"INVALIDATED")

    def test_hundred_file_acceptance_requires_hashes_and_five_trials_per_build(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d)
            builds={role:{"sha256":chr(97+i)*64} for i,role in enumerate(("task1","task2","task3"))}
            data={"builds":builds,"fixture_version":acceptance.FIXTURE_VERSION,
                  "fixture_fingerprint":"fixture","source_fingerprint":"source",
                  "requirements":[{"id":"T2-06","attempt_count":0,"status":"PENDING"}]}
            for role,identity in builds.items():
                rows=[{"measured":False,"build_fingerprint":identity["sha256"]}]
                for trial in range(5):
                    rows.append({"measured":True,"run":trial+1,"run_seconds":10+trial,
                        "cpu_seconds":1,"sampled_peak_working_set_bytes":1000,
                        "sampled_peak_private_commit_bytes":500,"read_bytes":2000,"write_bytes":3000,
                        "checkpoints":100,"syncs":200,"build_fingerprint":identity["sha256"],
                        "jobs":100,"payload_bytes":100*1024*1024,
                        "job_results":[{"job_id":str(n),"payload_bytes":1024*1024,
                            "sha256_verified":True} for n in range(100)]})
                raw_name = "t2-06-task3-corrected.jsonl" if role == "task3" else f"t2-06-{role}.jsonl"
                (path/raw_name).write_text("\n".join(json.dumps(row) for row in rows),encoding="utf-8")
            self.assertTrue(acceptance.collect_hundred_file_evidence(path,data))
            self.assertEqual(data["requirements"][0]["completed_repetitions"],5)
            with (path/"t2-06-per-job.csv").open(encoding="utf-8") as stream:
                self.assertEqual(sum(1 for _ in stream)-1,1500)

    def test_cross_origin_acceptance_checks_both_builds_pairs_and_hashes(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); pair=path/"cross-origin-final-pairs"; pair.mkdir()
            builds={"task2":{"sha256":"a"*64},"task3":{"sha256":"b"*64}}
            summaries=[]; samples=[]
            for scenario in ("cross-origin-shared-64x2","cross-origin-per-request-64x2"):
                for mode in ("serial","adaptive"):
                    summaries.append({"scenario":scenario,"mode":mode,"complete_pairs":5,
                                      "paired_improvement_median_percent":0.0})
                for number in range(20):
                    samples.append({"cross_build_scenario":scenario,"measured":True,
                        "job_results":[{"sha256_verified":True},{"sha256_verified":True}]})
            report={"session_status":"completed","fixture_version":acceptance.FIXTURE_VERSION,
                    "builds":{"task1":{"sha256":"a"*64},"task2":{"sha256":"b"*64}},
                    "summary":summaries}
            (pair/"paired-summary.json").write_text(json.dumps(report),encoding="utf-8")
            (pair/"paired-samples.jsonl").write_text("\n".join(json.dumps(row) for row in samples),encoding="utf-8")
            for name in ("manifest.json","paired-samples.csv"):
                (pair/name).write_text("evidence",encoding="utf-8")
            data={"builds":builds,"fixture_version":acceptance.FIXTURE_VERSION,
                  "fixture_fingerprint":"fixture","source_fingerprint":"source",
                  "requirements":[{"id":"R13","attempt_count":0},{"id":"R22","attempt_count":0}]}
            self.assertTrue(acceptance.collect_cross_origin_evidence(path,data))
            self.assertEqual([item["status"] for item in data["requirements"]],["PASS","PASS"])
            samples[0]["job_results"][0]["sha256_verified"]=False
            (pair/"paired-samples.jsonl").write_text("\n".join(json.dumps(row) for row in samples),encoding="utf-8")
            self.assertFalse(acceptance.collect_cross_origin_evidence(path,data))

    def test_corrected_cross_origin_sessions_require_current_build_pairs_and_hashes(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            builds = {"task2": {"sha256": "a" * 64}, "task3": {"sha256": "b" * 64}}
            for directory_name, scenario in (
                    ("t2-13-cross-shared-corrected", "cross-origin-shared-64x2"),
                    ("t2-14-cross-independent-corrected", "cross-origin-per-request-64x2")):
                pair = path / directory_name
                pair.mkdir()
                report = {"session_status": "completed", "fixture_version": acceptance.FIXTURE_VERSION,
                    "builds": {"task1": builds["task2"], "task2": builds["task3"]},
                    "summary": [{"scenario": scenario, "mode": mode, "complete_pairs": 5}
                                for mode in ("serial", "adaptive")]}
                (pair / "paired-summary.json").write_text(json.dumps(report), encoding="utf-8")
                rows = [{"cross_build_scenario": scenario, "measured": True, "warmup_only": False,
                         "job_results": [{"sha256_verified": True}, {"sha256_verified": True}]}
                        for _ in range(20)]
                (pair / "paired-samples.jsonl").write_text(
                    "\n".join(json.dumps(row) for row in rows), encoding="utf-8")
            data = {"builds": builds, "fixture_version": acceptance.FIXTURE_VERSION,
                "fixture_fingerprint": "fixture", "source_fingerprint": "source",
                "requirements": [{"id": "R13", "attempt_count": 0}, {"id": "R22", "attempt_count": 0}]}
            self.assertTrue(acceptance.collect_cross_origin_evidence(path, data))
            self.assertEqual([item["status"] for item in data["requirements"]], ["PASS", "PASS"])
            bad_path = path / "t2-14-cross-independent-corrected" / "paired-samples.jsonl"
            rows[0]["job_results"][0]["sha256_verified"] = False
            bad_path.write_text("\n".join(json.dumps(row) for row in rows), encoding="utf-8")
            self.assertFalse(acceptance.collect_cross_origin_evidence(path, data))

    def test_rolling_acceptance_requires_five_paired_hash_verified_replacements(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); pair=path/"t2-07-rolling-corrected"; pair.mkdir()
            builds={"task1":{"sha256":"a"*64},"task2":{"sha256":"b"*64}}
            summary={"session_status":"completed","fixture_version":acceptance.FIXTURE_VERSION,
                "builds":builds,"summary":[{"scenario":"rolling-delayed-128","mode":"adaptive","complete_pairs":5}]}
            (pair/"paired-summary.json").write_text(json.dumps(summary),encoding="utf-8")
            (pair/"manifest.json").write_text("{}",encoding="utf-8")
            (pair/"paired-samples.csv").write_text("sample\n",encoding="utf-8")
            rows=[]
            for role in ("task1","task2"):
                for run in range(5):
                    rows.append({"measured":True,"warmup_only":False,"cross_build_scenario":"rolling-delayed-128",
                        "transfer_mode":"adaptive","build_role":role,"rolling_replenishment_observed":True,
                        "job_results":[{"sha256_verified":True}]})
            (pair/"paired-samples.jsonl").write_text("\n".join(map(json.dumps,rows)),encoding="utf-8")
            second=path/"t2-07-task2-corrected"; second.mkdir()
            second_summary={"session_status":"completed","fixture_version":acceptance.FIXTURE_VERSION,
                "builds":{"task1":{"sha256":"c"*64},"task2":{"sha256":"b"*64}},
                "summary":[{"scenario":"rolling-delayed-128","mode":"adaptive","complete_pairs":5}]}
            (second/"paired-summary.json").write_text(json.dumps(second_summary),encoding="utf-8")
            second_rows=[]
            for role in ("task1","task2"):
                for run in range(5):
                    second_rows.append({"measured":True,"warmup_only":False,
                        "cross_build_scenario":"rolling-delayed-128","transfer_mode":"adaptive",
                        "build_role":role,"rolling_replenishment_observed":True,
                        "job_results":[{"sha256_verified":True}]})
            (second/"paired-samples.jsonl").write_text("\n".join(map(json.dumps,second_rows)),encoding="utf-8")
            data={"builds":{"task1":{"sha256":"a"*64},"task2":{"sha256":"c"*64},"task3":{"sha256":"b"*64}},
                "fixture_version":acceptance.FIXTURE_VERSION,"fixture_fingerprint":"fixture",
                "source_fingerprint":"source","requirements":[{"id":"T2-07","attempt_count":0}]}
            self.assertTrue(acceptance.collect_rolling_evidence(path,data))
            self.assertEqual(data["requirements"][0]["completed_repetitions"],5)

    def test_resource_acceptance_derives_five_run_stats_and_package_fingerprints(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); packages=path/"resource-packages"; packages.mkdir()
            builds={role:{"sha256":chr(97+i)*64,"bytes":100+i} for i,role in enumerate(("task1","task2","task3"))}
            (path/"t2-06-summary.json").write_text("{}",encoding="utf-8")
            for role in builds:
                folder=packages/role; folder.mkdir(); (folder/"vezru-host.exe").write_bytes(b"host")
                package_name = "task3-corrected-core.zip" if role == "task3" else f"{role}-core.zip"
                (packages/package_name).write_bytes(role.encode())
                rows=[{"measured":True,"warmup_only":False,"build_fingerprint":builds[role]["sha256"],
                    "job_results":[{"sha256_verified":True}],"cpu_seconds":1.0,"sampled_peak_working_set_bytes":10,
                    "sampled_peak_private_commit_bytes":5,"read_bytes":20,"write_bytes":30} for _ in range(5)]
                raw_name = "t2-06-task3-corrected.jsonl" if role == "task3" else f"t2-06-{role}.jsonl"
                (path/raw_name).write_text("\n".join(map(json.dumps,rows)),encoding="utf-8")
            data={"builds":builds,"fixture_version":acceptance.FIXTURE_VERSION,
                "fixture_fingerprint":"fixture","source_fingerprint":"source",
                "requirements":[{"id":"T2-08","attempt_count":0}]}
            self.assertTrue(acceptance.collect_resource_evidence(path,data))
            result=data["requirements"][0]["actual_result"]
            self.assertEqual(result["resources"]["task3"]["core_bundle_bytes"],5)
            self.assertTrue(result["all_payload_hashes_verified"])

    def test_stale_acceptance_is_invalidated_after_build_change(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); data=sample_manifest(); self.pass_one(path,data)
            with patch.object(acceptance,"build_identity",return_value={"task3":{"sha256":"c"*64}}):
                # load_session tests filesystem behavior separately; equivalent invalidation is fail-closed here.
                data["builds"]["task3"]["sha256"]="c"*64
                self.assertEqual(acceptance.evaluate(path,data)[1],3)

    def test_concurrent_writer_is_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d)
            with acceptance.session_lock(path):
                with self.assertRaisesRegex(RuntimeError,"already has a writer"):
                    with acceptance.session_lock(path): pass

    def test_nonblocking_numerical_limitation_does_not_hide_mandatory_failure(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); data=sample_manifest(); self.pass_one(path,data)
            data["requirements"].append({"id":"N","mandatory":False,"status":"INCONCLUSIVE",
                "evidence_paths":[],"failure_diagnostics":[]})
            self.assertEqual(acceptance.evaluate(path,data)[1],0)
            data["requirements"][0]["status"]="PARTIAL"
            self.assertEqual(acceptance.evaluate(path,data)[1],2)

    def test_report_exposes_nonblocking_performance_limitation(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d); data = sample_manifest(); self.pass_one(path, data)
            data["non_blocking_limitations"] = ["CPU cost increased in paired small-file runs"]
            outcome, code, _ = acceptance.write_report(path, data)
            self.assertEqual((outcome, code), ("READY_FOR_OWNER_ACCEPTANCE", 0))
            report = json.loads((path / "acceptance-report.json").read_text(encoding="utf-8"))
            self.assertEqual(report["non_blocking_limitations"], data["non_blocking_limitations"])
            self.assertIn("CPU cost increased", (path / "acceptance-report.html").read_text(encoding="utf-8"))

    def test_failed_command_preserves_partial_log_and_fails(self):
        with tempfile.TemporaryDirectory() as d:
            path=Path(d); data=sample_manifest()
            def failed(command, **kwargs):
                kwargs["stdout"].write("partial fixture assertion output\n")
                return type("P", (), {"returncode":1})()
            with patch.object(acceptance.subprocess,"run",side_effect=failed):
                self.assertEqual(acceptance.run_checks(path,data),1)
            self.assertIn("partial fixture assertion",(path/"runner.log").read_text())
            self.assertTrue((path/"attempts.jsonl").is_file())

    def test_task4_register_expands_all_dynamic_and_small_file_cases_and_fails_closed(self):
        requirements = acceptance.task4_requirements()
        ids = {item["id"] for item in requirements}
        for number in range(1, 21):
            self.assertIn(f"A24.{number:02d}", ids)
        self.assertGreater(len(requirements), 43)
        with tempfile.TemporaryDirectory() as directory:
            data = {"suite": "task4", "session_id": "task4-test",
                "builds": {"task4": {"sha256": "a" * 64}},
                "requirements": requirements}
            outcome, code, missing = acceptance.evaluate(Path(directory), data)
            self.assertEqual((outcome, code), ("INCOMPLETE", 2))
            self.assertIn("A24.20", missing)

    def test_task4_dynamic_profiles_have_enough_work_for_intended_observation(self):
        self.assertGreaterEqual(acceptance.TASK4_DYNAMIC_CASES["D03"][0], 128)
        self.assertIn("4000", acceptance.TASK4_DYNAMIC_CASES["D11"][1])

    def test_task4_dynamic_retries_get_distinct_durable_artifact_paths(self):
        first = acceptance.task4_dynamic_artifact_names("D03", "a" * 64, 1)
        retry = acceptance.task4_dynamic_artifact_names("D03", "a" * 64, 2)
        changed = acceptance.task4_dynamic_artifact_names("D03", "b" * 64, 1)
        self.assertEqual(len(set((first, retry, changed))), 3)

    def test_task4_report_uses_candidate_fingerprint_and_title(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            evidence = path / "proof.txt"; evidence.write_text("ok", encoding="utf-8")
            item = {"id":"A02.01", "mandatory":True, "status":"PASS",
                "description":"candidate identity", "actual_result":"hash verified",
                "evidence_paths":["proof.txt"], "required_repetitions":1,
                "completed_repetitions":1, "build_fingerprint":"b"*64,
                "fixture_fingerprint":"fixture", "failure_diagnostics":[]}
            data = {"suite":"task4", "suite_title":"Vezru Task 4 Acceptance",
                "session_id":"task4-report-test", "builds":{"task4":{"sha256":"b"*64}},
                "fixture_version":"fixture", "requirements":[item], "checks":{}}
            outcome, code, _ = acceptance.write_report(path, data)
            self.assertEqual((outcome, code), ("READY_FOR_OWNER_ACCEPTANCE", 0))
            dashboard = (path / "acceptance-report.html").read_text(encoding="utf-8")
            self.assertIn("Vezru Task 4 Acceptance", dashboard)
            self.assertIn("b"*64, dashboard)

    def test_task4_candidate_copy_is_immutable_across_build_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory); candidate = root / "candidate-task4.exe"
            candidate.write_bytes(b"preserved candidate")
            observed = acceptance.task4_build_identity(candidate)
            self.assertEqual(observed["task4"]["sha256"], acceptance.sha256(candidate))

    def test_milestone4_offline_register_keeps_all_finite_requirements_and_deferred_live_scope(self):
        requirements = acceptance.milestone4_offline_requirements()
        ids = {item["id"] for item in requirements}
        self.assertTrue(all(f"F{i:02d}" in ids for i in range(1, 31)))
        self.assertTrue({"A26.02", "B4B-05.02", "A43.01"}.issubset(ids))
        self.assertFalse(next(item for item in requirements if item["id"] == "F27")["mandatory"])
        self.assertEqual(next(item for item in requirements if item["id"] == "F12")["required_repetitions"], 33)

    def test_milestone4_offline_acceptance_fails_closed_on_missing_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            requirements = acceptance.milestone4_offline_requirements()
            for item in requirements:
                item.update({"acceptance_rule": "test candidate fingerprint and evidence",
                             "candidate_sha256": "a" * 64})
            data = {"suite": "milestone4-offline", "builds": {
                "milestone4-offline": {"sha256": "a" * 64}, "task3": {"sha256": "a" * 64}},
                "fixture_version": "test", "requirements": requirements}
            outcome, code, missing = acceptance.evaluate(path, data)
            self.assertEqual((outcome, code), ("INCOMPLETE", 2))
            self.assertIn("F17", missing)
            self.assertIn("F28", missing)

    def test_milestone4_offline_acceptance_keeps_measured_recovery_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory); proof = path / "recovery.jsonl"; proof.write_text("{}\n", encoding="utf-8")
            requirements = acceptance.milestone4_offline_requirements()
            item = next(row for row in requirements if row["id"] == "F11")
            item.update({"status": "FAIL", "evidence_paths": ["recovery.jsonl"],
                "required_repetitions": 1, "completed_repetitions": 1,
                "build_fingerprint": "a" * 64, "fixture_fingerprint": "test",
                "failure_diagnostics": ["five of six recovery points exceed the retransmission target"]})
            for requirement in requirements:
                requirement.update({"acceptance_rule": "test candidate fingerprint and evidence",
                                    "candidate_sha256": "a" * 64})
            data = {"suite": "milestone4-offline", "builds": {
                "milestone4-offline": {"sha256": "a" * 64}, "task3": {"sha256": "a" * 64}},
                "fixture_version": "test", "requirements": requirements}
            outcome, code, missing = acceptance.evaluate(path, data)
            self.assertEqual((outcome, code), ("FAILED", 1))
            self.assertIn("F11", missing)

    def test_resident_evidence_requires_thirty_minutes_same_pid_and_hash_verified_work(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "summary.json").write_text(json.dumps({"status": "PASS", "duration_seconds": 1801,
                "same_process_throughout": True, "completed_downloads": 12, "all_hashes_verified": True}), encoding="utf-8")
            sample = {"process_id": 42, "queue_responsive": True, "handle_count": 200,
                      "thread_count": 12, "working_set_bytes": 20_000_000, "private_commit_bytes": 8_000_000,
                      "cpu_seconds": 20}
            (root / "samples.jsonl").write_text("".join(json.dumps(sample) + "\n" for _ in range(179)), encoding="utf-8")
            self.assertEqual(acceptance.inspect_resident_evidence(root)[:2], (True, True))

    def test_resident_evidence_rejects_time_series_below_sampling_cadence(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "summary.json").write_text(json.dumps({"status": "PASS", "duration_seconds": 1801,
                "same_process_throughout": True, "completed_downloads": 1, "all_hashes_verified": True}), encoding="utf-8")
            sample = {"process_id": 42, "queue_responsive": True, "handle_count": 200,
                      "thread_count": 12, "working_set_bytes": 20_000_000, "private_commit_bytes": 8_000_000,
                      "cpu_seconds": 20}
            (root / "samples.jsonl").write_text("".join(json.dumps(sample) + "\n" for _ in range(178)), encoding="utf-8")
            stable, resources, _summary, count = acceptance.inspect_resident_evidence(root)
            self.assertFalse(stable)
            self.assertFalse(resources)
            self.assertEqual(count, 178)

    def test_resident_evidence_rejects_short_or_multiple_process_runs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "summary.json").write_text(json.dumps({"status": "PASS", "duration_seconds": 120,
                "same_process_throughout": True, "completed_downloads": 1, "all_hashes_verified": True}), encoding="utf-8")
            (root / "samples.jsonl").write_text(json.dumps({"process_id": 42}) + "\n" + json.dumps({"process_id": 43}) + "\n", encoding="utf-8")
            stable, resources, _summary, count = acceptance.inspect_resident_evidence(root)
            self.assertFalse(stable)
            self.assertFalse(resources)
            self.assertEqual(count, 2)


if __name__ == "__main__":
    unittest.main()
