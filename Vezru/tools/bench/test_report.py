import unittest
import importlib.util
from pathlib import Path
import sys

sys.dont_write_bytecode = True

spec = importlib.util.spec_from_file_location("vezru_report", Path(__file__).with_name("report.py"))
report = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = report
spec.loader.exec_module(report)
loopback_spec = importlib.util.spec_from_file_location("vezru_loopback", Path(__file__).with_name("loopback.py"))
loopback = importlib.util.module_from_spec(loopback_spec)
sys.modules[loopback_spec.name] = loopback
loopback_spec.loader.exec_module(loopback)


class ReportTests(unittest.TestCase):
    def test_rolling_replacement_requires_completion_during_stall(self):
        stalled = {"range": "bytes=0-8388607", "dispatch_ms": 0,
                   "body_stall_start_ms": 100, "body_stall_end_ms": 300,
                   "complete_ms": 400}
        first = {"range": "bytes=8388608-16777215", "dispatch_ms": 20,
                 "complete_ms": 200}
        replacement = {"range": "bytes=16777216-25165823", "dispatch_ms": 220,
                       "complete_ms": 380}
        self.assertEqual(loopback.rolling_replacements_during_stall([stalled, first, replacement]), 1)
        batch_barrier = [stalled, first,
                         {"range": "bytes=16777216-25165823", "dispatch_ms": 410,
                          "complete_ms": 600}]
        self.assertEqual(loopback.rolling_replacements_during_stall(batch_barrier), 0)

    def test_paired_summary_uses_matched_trials_and_median(self):
        rows = []
        serial = (19.3417339, 19.1330994, 18.7305773)
        adaptive = (18.8940152, 18.9191494, 18.4552123)
        for index, (old, new) in enumerate(zip(serial, adaptive), 1):
            rows.extend((
                {"scenario": "100 small queued files", "payload_bytes": 100 * 1048576,
                 "run": index, "transfer_mode": "serial", "run_seconds": old},
                {"scenario": "100 small queued files", "payload_bytes": 100 * 1048576,
                 "run": index, "transfer_mode": "adaptive", "run_seconds": new},
            ))
        result = report.paired_summary(rows)
        self.assertEqual(len(result), 1)
        self.assertEqual(result[0][2], 3)
        self.assertAlmostEqual(result[0][3], 1.469, places=2)
        self.assertAlmostEqual(result[0][4], 1.118, places=2)
        self.assertAlmostEqual(result[0][5], 2.314, places=2)

    def test_chart_keeps_same_size_scenarios_separate(self):
        rows = [
            {"scenario": "uncapped", "payload_bytes": 1048576,
             "transfer_mode": "serial", "run_seconds": 1.0},
            {"scenario": "uncapped", "payload_bytes": 1048576,
             "transfer_mode": "adaptive", "run_seconds": 1.1},
            {"scenario": "shared cap", "payload_bytes": 1048576,
             "transfer_mode": "serial", "run_seconds": 2.0},
            {"scenario": "shared cap", "payload_bytes": 1048576,
             "transfer_mode": "adaptive", "run_seconds": 2.1},
        ]
        chart = report.chart(rows)
        self.assertIn("uncapped", chart)
        self.assertIn("shared cap", chart)
        self.assertIn("Paired scenario median", chart)

    def test_target_groups_do_not_treat_shared_cap_as_acceleration_friendly(self):
        rows = []
        for index in range(1, 6):
            for scenario, serial, adaptive in (
                ("High latency + individual cap", 10.0, 8.0),
                ("Shared-cap competing jobs", 10.0, 10.1),
                ("Full 1 MiB", 0.286, 0.317),
            ):
                payload = 1048576 if scenario == "Full 1 MiB" else 32 * 1048576
                rows.extend((
                    {"scenario": scenario, "payload_bytes": payload, "run": index,
                     "transfer_mode": "serial", "run_seconds": serial},
                    {"scenario": scenario, "payload_bytes": payload, "run": index,
                     "transfer_mode": "adaptive", "run_seconds": adaptive},
                ))
        targets = {row[0]: row for row in report.target_rows({"samples": rows})}
        self.assertEqual(targets["Acceleration: High latency + individual cap"][2], "PASS")
        self.assertIn("Shared-cap competing jobs", targets["Non-beneficial: Shared-cap competing jobs"][0])
        self.assertEqual(targets["Small-file overhead"][2], "FAIL")

    def test_report_generation_is_not_counted_as_a_validation_case(self):
        summary = {"cases": [
            {"name": "Release executable", "status": "passed"},
            {"name": "Synthetic transfer", "status": "passed"},
            {"name": "HTML report", "status": "passed"},
        ]}
        cases = report.validation_cases(summary)
        self.assertEqual(len(cases), 2)
        self.assertEqual(sum(row["status"] == "passed" for row in cases), 2)

    def test_decision_timeline_is_sanitized_and_rendered_as_local_svg(self):
        import json
        import uuid

        event = {"transfer": 1, "elapsed_ms": 50, "scenario": "cap", "trial": 1,
                 "concurrency": 2, "previous_concurrency": 1,
                 "useful_bytes_per_second": 1000, "reason": "TwoRequestProbe",
                 "startup_ms": 12, "estimated_remaining_ms": 30,
                 "backpressure_ms": 0}
        benchmark_temp = Path(__file__).resolve().parents[2] / "artifacts" / "benchmarks" / "runs"
        benchmark_temp.mkdir(parents=True, exist_ok=True)
        directory = benchmark_temp / ("report-test-" + uuid.uuid4().hex)
        directory.mkdir()
        try:
            summary_path = Path(directory) / "summary.json"
            timeline_path = Path(directory) / "decisions.jsonl"
            timeline_path.write_text(json.dumps(event) + "\n", encoding="utf-8")
            summary = {"decision_timeline_file": "decisions.jsonl"}
            events = report.decision_events(summary_path, summary)
            self.assertEqual(events, [event])
            self.assertIn("TwoRequestProbe", report.decision_charts(events))
            self.assertEqual(report.decision_events(summary_path,
                                                    {"decision_timeline_file": "../outside.jsonl"}), [])
        finally:
            timeline_path.unlink(missing_ok=True)
            directory.rmdir()


if __name__ == "__main__":
    unittest.main(testRunner=unittest.TextTestRunner(stream=sys.stdout))
