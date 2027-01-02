import json
import importlib.util
import tempfile
import unittest
from unittest import mock
from pathlib import Path

module_path = Path(__file__).with_name("paired_loopback.py")
spec = importlib.util.spec_from_file_location("paired_loopback", module_path)
paired = importlib.util.module_from_spec(spec)
spec.loader.exec_module(paired)


def isolated_tempdir():
    base = Path(__file__).parents[2] / ".bench-tmp" / "paired-tests"
    base.mkdir(parents=True, exist_ok=True)
    return tempfile.TemporaryDirectory(dir=base)


class PairedRunnerTests(unittest.TestCase):
    def test_hundred_small_profile_uses_the_production_queue_configuration(self):
        self.assertEqual(
            paired.PROFILES["hundred-small-100"],
            (1, ["--jobs", "100", "--origins", "1"]),
        )

    def test_five_mebibyte_batch_profile_amortizes_process_startup(self):
        mib, options = paired.PROFILES["small-5m-batch-20"]
        self.assertEqual(mib, 5)
        self.assertEqual(options, ["--size-bytes", "5242880", "--jobs", "20", "--origins", "1"])

    def test_cpu_summary_is_paired_and_keeps_absolute_process_cpu(self):
        rows = []
        for pair, baseline, candidate in ((1, 10.0, 9.0), (2, 8.0, 8.0)):
            for role, cpu in (("task1", baseline), ("task2", candidate)):
                rows.append({"scenario":"held-out", "cross_build_scenario":"held-out",
                    "build_role":role, "pair_id":pair, "transfer_mode":"adaptive",
                    "measured":True, "warmup_only":False, "run_seconds":2.0,
                    "cpu_seconds":cpu})
        result = paired.summarize(rows, ["held-out"])[1]
        self.assertEqual(result["baseline_median_cpu_seconds"], 9.0)
        self.assertEqual(result["candidate_median_cpu_seconds"], 8.5)
        self.assertEqual(result["paired_cpu_improvement_median_percent"], 5.0)
        self.assertEqual(result["cpu_pairs"], 2)

    def test_cpu_schema_change_has_distinct_fixture_version(self):
        self.assertGreaterEqual(paired.FIXTURE_VERSION, 6)

    def test_primary_small_latency_profiles_preserve_exact_payload_sizes(self):
        for name, size in (("small-1m-latency", 1048576),
                           ("small-5m-latency", 5242880),
                           ("small-8m-latency", 8388608)):
            mib, options = paired.PROFILES[name]
            self.assertEqual(mib * 1024 * 1024, size)
            self.assertIn(str(size), options)
            self.assertIn("100", options)

    def test_large_file_profiles_cover_resource_regression_sizes(self):
        for name, size in (("uncapped-256", 256), ("uncapped-512", 512), ("uncapped-1024", 1024)):
            self.assertEqual(paired.PROFILES[name][0], size)

    def test_completed_sample_survives_interruption_as_an_unpaired_record(self):
        with isolated_tempdir() as directory:
            path = Path(directory) / "samples.jsonl"
            row = {"scenario": "held-out", "build_role": "task1", "pair_id": 1,
                   "transfer_mode": "adaptive", "warmup_only": False,
                   "measured": True, "run_seconds": 2.0}
            paired.append_jsonl(path, row)
            recovered = paired.load_rows(path)
            self.assertEqual(recovered, [row])
            self.assertEqual(len(paired.completed_keys(recovered)), 1)
            summary = paired.summarize(recovered, ["held-out"])
            self.assertEqual(summary[1]["complete_pairs"], 0)
            self.assertIsNone(summary[1]["paired_improvement_median_percent"])

    def test_resume_manifest_rejects_binary_or_cap_semantic_changes(self):
        stored = {"fixture_version": 2, "candidate_sha256": "a", "cap": "aggregate-origin"}
        self.assertTrue(paired.session_manifest_compatible(stored, dict(stored)))
        self.assertFalse(paired.session_manifest_compatible(
            stored, {**stored, "candidate_sha256": "b"}))
        self.assertFalse(paired.session_manifest_compatible(
            stored, {**stored, "cap": "per-response"}))

    def test_conventional_even_median_and_paired_median(self):
        rows = []
        for pair, baseline, candidate in ((1, 10.0, 9.0), (2, 8.0, 8.0)):
            for role, seconds in (("task1", baseline), ("task2", candidate)):
                rows.append({"scenario": "held-out", "cross_build_scenario": "held-out",
                             "build_role": role, "pair_id": pair, "transfer_mode": "adaptive",
                             "measured": True, "warmup_only": False, "run_seconds": seconds})
        summary = paired.summarize(rows, ["held-out"])[1]
        self.assertEqual(summary["baseline_median_seconds"], 9.0)
        self.assertEqual(summary["candidate_median_seconds"], 8.5)
        self.assertEqual(summary["paired_improvement_median_percent"], 5.0)
        self.assertEqual((summary["wins"], summary["ties"], summary["losses"]), (1, 1, 0))

    def test_incremental_jsonl_keeps_each_flushed_trial(self):
        with isolated_tempdir() as directory:
            path = Path(directory) / "samples.jsonl"
            for index in range(3):
                paired.append_jsonl(path, {"sample": index})
                self.assertEqual(len(paired.load_rows(path)), index + 1)
            self.assertEqual([row["sample"] for row in paired.load_rows(path)], [0, 1, 2])

    def test_duplicate_trial_keys_are_rejected_on_resume(self):
        row = {"scenario": "held-out", "build_role": "task1", "pair_id": 1,
               "transfer_mode": "adaptive", "warmup_only": False}
        with self.assertRaisesRegex(RuntimeError, "duplicate durable sample key"):
            paired.validate_unique_sample_keys([row, dict(row)])

    def test_sample_fingerprint_must_match_the_actual_selected_binary(self):
        with isolated_tempdir() as directory:
            binary = Path(directory) / "fixture.exe"
            binary.write_bytes(b"synthetic binary identity")
            expected = paired.fingerprint(binary)
            row = {"build_role": "task2", "build_fingerprint": expected}
            self.assertEqual(paired.validate_sample_fingerprints([row], {"task2": binary}),
                             {"task2": expected})
            with self.assertRaisesRegex(RuntimeError, "fingerprint mismatch"):
                paired.validate_sample_fingerprints(
                    [{**row, "build_fingerprint": "0" * 64}], {"task2": binary})

    def test_session_lock_excludes_another_writer_and_releases_cleanly(self):
        with isolated_tempdir() as directory:
            first = paired.acquire_session_lock(directory)
            with self.assertRaisesRegex(RuntimeError, "already locked"):
                paired.acquire_session_lock(directory)
            paired.release_session_lock(first)
            second = paired.acquire_session_lock(directory)
            paired.release_session_lock(second)

    def test_resume_marks_an_attempt_interrupted_after_durable_start(self):
        with isolated_tempdir() as directory:
            path = Path(directory) / "attempts.jsonl"
            paired.append_jsonl(path, {"event": "attempt_started", "key": ["s", "task1", 1]})
            paired.append_jsonl(path, {"event": "attempt_completed", "key": ["s", "task1", 1]})
            paired.append_jsonl(path, {"event": "attempt_started", "key": ["s", "task1", 2]})
            abandoned = paired.mark_abandoned_attempts(path)
            self.assertEqual(len(abandoned), 1)
            self.assertEqual(abandoned[0]["key"], ["s", "task1", 2])

    def test_manifest_replace_retries_transient_windows_permission_errors(self):
        with isolated_tempdir() as directory:
            path = Path(directory) / "manifest.json"
            path.write_text('{"old":true}', encoding="utf-8")
            real_replace = paired.os.replace
            calls = {"count": 0}
            def transient_replace(source, destination):
                calls["count"] += 1
                if calls["count"] < 3:
                    raise PermissionError("synthetic transient scanner hold")
                return real_replace(source, destination)
            with mock.patch.object(paired.os, "replace", side_effect=transient_replace):
                paired.write_json_atomic(path, {"new": True})
            self.assertEqual(calls["count"], 3)
            self.assertEqual(json.loads(path.read_text(encoding="utf-8")), {"new": True})


if __name__ == "__main__":
    unittest.main()
