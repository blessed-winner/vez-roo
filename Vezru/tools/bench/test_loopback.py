import importlib.util
import threading
import time
import unittest
from pathlib import Path
from types import SimpleNamespace

module_path = Path(__file__).with_name("loopback.py")
spec = importlib.util.spec_from_file_location("loopback_fixture", module_path)
loopback = importlib.util.module_from_spec(spec)
spec.loader.exec_module(loopback)


def args(**updates):
    base = {"origin_rate_mib": None, "rate_mib": 0.0, "origin_cap_mib": None,
            "shared_rate_mib": 0.0, "origins": 2}
    base.update(updates)
    return SimpleNamespace(**base)


class LoopbackCapTests(unittest.TestCase):
    def test_shared_rate_schedule_changes_at_monotonic_boundaries(self):
        schedule = loopback.parse_shared_rate_schedule("0:12,1500:4,3000:16,4500:8")
        self.assertEqual([loopback.rate_at_schedule(schedule, time_ms, 0)
                          for time_ms in (0, 1499, 1500, 2999, 3000, 4500)],
                         [12.0, 12.0, 4.0, 4.0, 16.0, 8.0])
        for invalid in ("1:12,0:4", "0:12,0:4", "0:0", "bad"):
            with self.assertRaises(ValueError):
                loopback.parse_shared_rate_schedule(invalid)

    def test_windows_cpu_ticks_are_reported_as_separate_user_and_kernel_seconds(self):
        kernel, user = loopback.cpu_seconds_from_ticks(30_000_000, 70_000_000)
        self.assertEqual(kernel, 3.0)
        self.assertEqual(user, 7.0)

    def test_per_response_cap_multiplies_with_concurrency_by_definition(self):
        config = args(rate_mib=8.0)
        expected, _ = loopback.calibration_expected(config, (2, 2))
        self.assertEqual(expected, 32.0)

    def test_aggregate_origin_cap_does_not_multiply_with_request_count(self):
        config = args(origin_cap_mib=[8.0, 8.0])
        values = [loopback.calibration_expected(config, (count, count))[0]
                  for count in (1, 2, 4)]
        self.assertEqual(values, [16.0, 16.0, 16.0])

    def test_shared_cross_origin_cap_remains_one_budget(self):
        config = args(shared_rate_mib=12.0, rate_mib=8.0)
        values = [loopback.calibration_expected(config, (count, count))[0]
                  for count in (1, 2, 4)]
        self.assertEqual(values, [12.0, 12.0, 12.0])

    def test_combined_limits_use_the_strictest_active_aggregate(self):
        config = args(rate_mib=8.0, origin_cap_mib=[8.0, 8.0], shared_rate_mib=12.0)
        self.assertEqual(loopback.calibration_expected(config, (4, 4))[0], 12.0)
        config.shared_rate_mib = 0.0
        self.assertEqual(loopback.calibration_expected(config, (4, 4))[0], 16.0)

    def test_origin_budget_is_shared_across_four_response_identities(self):
        lock = threading.Lock()
        deadlines = {}
        started = time.monotonic()
        def reserve_request(deadlines, request, origin_rate, shared_rate=0):
            for _ in range(4):
                loopback.reserve_rate_limited_chunk(
                    lock, deadlines, ("response", request), ("origin", 0),
                    loopback.RATE_BURST_BYTES, 8.0, origin_rate, shared_rate)
        threads = [threading.Thread(target=reserve_request, args=(deadlines, request, 8.0))
                   for request in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        origin_end = deadlines[("origin", 0)][0]
        self.assertGreaterEqual(origin_end - started, 0.45)
        per_response_deadlines = {}
        start = time.monotonic()
        threads = [threading.Thread(target=reserve_request,
                                    args=(per_response_deadlines, request, 0.0))
                   for request in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        per_response_end = max(per_response_deadlines[("response", request)][0]
                               for request in range(4))
        self.assertLess(per_response_end - start, 0.5)

    def test_one_shared_budget_spans_distinct_origins(self):
        lock = threading.Lock()
        deadlines = {}
        started = time.monotonic()
        for origin in range(2):
            for request in range(2):
                for _ in range(4):
                    loopback.reserve_rate_limited_chunk(
                        lock, deadlines, ("response", origin, request), ("origin", origin),
                        loopback.RATE_BURST_BYTES, 0, 0, 12.0)
        self.assertGreaterEqual(deadlines["shared"][0] - started, 0.30)
        self.assertFalse(any(isinstance(key, tuple) and key[0] == "origin"
                             for key in deadlines))

    def test_combined_local_caps_do_not_reserve_shared_capacity_early(self):
        # Four active response streams, two per origin. Each local request is
        # limited to 4 MiB/s, each origin to 8 MiB/s, and all streams share
        # 12 MiB/s. 64 MiB of sustained demand is long enough to make startup
        # bursts immaterial and expose the former local-wait/shared-HOL defect.
        lock = threading.Lock()
        deadlines = {}
        chunks_per_response = 64
        started = time.monotonic()

        def transfer(origin, request):
            for _ in range(chunks_per_response):
                loopback.reserve_rate_limited_chunk(
                    lock, deadlines, ("response", origin, request), ("origin", origin),
                    loopback.RATE_CHUNK_BYTES, 4.0, 8.0, 12.0)

        threads = [threading.Thread(target=transfer, args=(origin, request))
                   for origin in range(2) for request in range(2)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=12)
            self.assertFalse(thread.is_alive(), "combined limiter worker stalled")

        elapsed = time.monotonic() - started
        payload = 4 * chunks_per_response * loopback.RATE_CHUNK_BYTES
        observed = payload / (1024 * 1024) / elapsed
        self.assertGreaterEqual(observed, 11.4, f"combined limits under-used capacity: {observed:.2f} MiB/s")
        self.assertLessEqual(payload, 12 * 1024 * 1024 * elapsed
                             + loopback.RATE_BURST_BYTES + 4096)

    def test_combined_limiter_keeps_origin_budgets_separate(self):
        lock = threading.Lock()
        deadlines = {}
        started = time.monotonic()
        def transfer(origin, request):
            for _ in range(24):
                loopback.reserve_rate_limited_chunk(
                    lock, deadlines, ("response", origin, request), ("origin", origin),
                    loopback.RATE_CHUNK_BYTES, 8.0, 8.0, 12.0)
        threads = [threading.Thread(target=transfer, args=(origin, request))
                   for origin in range(2) for request in range(2)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=8)
            self.assertFalse(thread.is_alive())
        self.assertIn(("origin", 0), deadlines)
        self.assertIn(("origin", 1), deadlines)
        payload = 4 * 24 * loopback.RATE_CHUNK_BYTES
        elapsed = time.monotonic() - started
        self.assertLessEqual(payload, 12 * 1024 * 1024 * elapsed
                             + loopback.RATE_BURST_BYTES + 4096)


if __name__ == "__main__":
    unittest.main()
