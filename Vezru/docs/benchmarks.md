# Loopback performance measurements

`tools/bench/loopback.py` serves a deterministic HTTP file on an ephemeral loopback port. Each repetition uses a fresh temporary queue and destination. It checks the resulting file with Python's SHA-256 outside the timed interval. Elapsed time covers the queue run through publication, completion commit and cleanup.

```powershell
cargo build --release --locked --workspace
python -I tools/bench/loopback.py .\target\release\vezru.exe --mib 64 --repetitions 5
```

Use the same machine, storage, compiler settings, fixture size and endpoint configuration when comparing releases. The harness measures wall time, effective payload throughput and executable size. It does not measure physical disk I/O or isolate attachment, verification and publication time.

## Pre-refinement reference

The previously verified Milestone 2 executable measured 4,912,640 bytes. Five sequential 64 MiB loopback queue runs took 1.760, 1.546, 1.517, 2.098 and 1.630 seconds. Median end-to-end time was 1.630 seconds (39.27 MiB/s). Every independently computed file digest matched. This is a historical executable reference, not an isolated checkpoint-policy comparison.

## Milestone 2.2 reference before tuning

On the same Windows machine, the 2.2 release with per-MiB commits and two full-file verification reads took 2.137, 2.274, 2.149, 2.287 and 2.368 seconds for 64 MiB. The median was 2.274 seconds (28.14 MiB/s). Windows process counters reported median CPU time of 0.344 seconds and median peak working set of 23,363,584 bytes. The inspected executable was 5,056,000 bytes. Process read/write transfer counts were approximately 134.25 MB and 69.49 MB respectively. These are process I/O counters, not physical disk measurements.
