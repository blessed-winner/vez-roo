# Loopback performance measurements

`tools/bench/loopback.py` uses Python 3.11 or newer to serve a deterministic HTTP file on an ephemeral loopback port. Each repetition uses a fresh temporary queue and destination. It checks the resulting file with Python's SHA-256 outside the timed interval. Elapsed time covers the queue run through publication, completion commit and cleanup.

```powershell
cargo build --release --locked --workspace
python -I tools/bench/loopback.py .\target\release\vezru.exe --mib 64 --repetitions 5
```

Use the same machine, storage, compiler settings, fixture size and endpoint configuration when comparing releases. The harness measures wall time, effective payload throughput and executable size. It does not measure physical disk I/O or isolate attachment, verification and publication time.

## Pre-refinement reference

The previously verified Milestone 2 executable measured 4,912,640 bytes. Five sequential 64 MiB loopback queue runs took 1.760, 1.546, 1.517, 2.098 and 1.630 seconds. Median end-to-end time was 1.630 seconds (39.27 MiB/s). Every independently computed file digest matched. This is a historical executable reference, not an isolated checkpoint-policy comparison.

## Milestone 2.2 reference before tuning

On the same Windows machine, the 2.2 release with per-MiB commits and two full-file verification reads took 2.137, 2.274, 2.149, 2.287 and 2.368 seconds for 64 MiB. The median was 2.274 seconds (28.14 MiB/s). Windows process counters reported median CPU time of 0.344 seconds and median peak working set of 23,363,584 bytes. The inspected executable was 5,056,000 bytes. Process read/write transfer counts were approximately 134.25 MB and 69.49 MB respectively. These are process I/O counters, not physical disk measurements.

## Reproduce checkpoint and verification experiments

```powershell
$vezru = (Resolve-Path .\target\release\vezru.exe).Path
python -I tools/bench/loopback.py $vezru --policy 1::pre --policy 1 --policy 4 --policy 8 --policy 8:1000
python -I tools/bench/loopback.py $vezru --mib 1 --repetitions 3 --policy 1 --policy 8:1000
python -I tools/bench/loopback.py $vezru --mib 64 --jobs 2 --repetitions 3 --policy 1 --policy 8:1000
python -I tools/bench/interrupt.py $vezru
python -I tools/bench/interrupt.py $vezru --pause
cargo build --release --locked -p vezru-engine --example idle_queue
python -I tools/bench/loopback.py .\target\release\examples\idle_queue.exe --idle-owner --repetitions 3
```

`1::pre` runs the conservative pre-policy read in the same binary. `8:1000` uses an 8 MiB batch and a 1,000 ms scheduling target from the first pending write, including while the server stalls. The force-stop exercise ends only an isolated child process after the part reaches 7 MiB, reopens the queue and checks the requested Range and independent final digest. The pause exercise measures command write through process exit and checks persisted pause before resuming.

### Measured results

Windows x64 MSVC release, Rust 1.98.1, loopback and private staging on local NTFS. Same 5,123,584-byte binary for all policies below. Five rotated 64 MiB repetitions per policy passed the independent checksum. Stage times cover the body, verification and last publication operation respectively. CPU is process user and kernel time.

| Policy | Median total s | Total range s | MiB/s | Body ms | Verify ms | Publish ms | CPU s | Peak working set MiB | Checkpoint transactions / payload syncs |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 1 MiB, conservative verification | 1.903 | 1.827–1.969 | 33.63 | 1,377 | 406 | 21 | 0.531 | 22.36 | 64 / 65 |
| 1 MiB, one normal verification read | 1.745 | 1.726–1.891 | 36.68 | 1,376 | 259 | 17 | 0.438 | 22.36 | 64 / 65 |
| 4 MiB | 1.077 | 1.046–1.179 | 59.42 | 700 | 289 | 21 | 0.375 | 22.32 | 16 / 17 |
| 8 MiB | 0.869 | 0.792–1.065 | 73.68 | 486 | 259 | 17 | 0.469 | 22.25 | 8 / 9 |
| 8 MiB or 1 second | 0.916 | 0.877–1.043 | 69.88 | 534 | 260 | 18 | 0.469 | 22.27 | 8 / 9 |

At 1 MiB checkpoints, eliminating the pre-policy read reduced process read bytes from 134,247,758 to 67,138,894. The 8 MiB timed policy reported about 67,137,998 bytes read and 67,628,572 written, versus 67,138,894 read and 69,494,719 written at 1 MiB. These include non-payload work. Neither physical disk I/O nor idle memory was measured. An idle CLI run typically exits. No measurements compare IDM, Chrome or WAN performance.

Three repetitions per policy at 1 MiB file size had median total times of 0.232 seconds (1 MiB policy) and 0.254 seconds (8 MiB timed). With two concurrent 64 MiB files, the respective medians were 2.379 and 0.969 seconds for 128 MiB total. Concurrent phase durations printed by the harness add both job durations and can exceed wall time.

At a forced stop after 7 MiB reached the staged file, all three repetitions per setting agreed:

| Policy | Stall before stop | Reused | Refetched |
| --- | ---: | ---: | ---: |
| 1 MiB | 0.2 s | 7 MiB | 0 |
| 4 MiB | 0.2 s | 4 MiB | 3 MiB |
| 8 MiB | 0.2 s | 0 | 7 MiB |
| 8 MiB or 1 second | 0.2 s | 0 | 7 MiB |
| 8 MiB or 1 second | 1.2 s | 7 MiB | 0 |

All recovered files matched independently. The default remains **1 MiB** because the faster settings materially increased loss of reusable progress at a sudden stop. The normal verification path uses the incremental digest and keeps the full post-policy block and whole-file checks. Recovery retains the conservative precheck.

The three graceful-pause timings were 35.0–36.8 ms (median 36.6 ms) at 1 MiB and 49.2–76.3 ms (median 57.7 ms) at 8 MiB with the deadline. Both policies committed and reused all 7 MiB in every graceful-pause run. Timing starts when the command is sent and ends when the worker process exits.

Three rotated 256 MiB runs per policy had median times of 7.010 seconds at 1 MiB and 3.375 seconds at 8 MiB with the deadline. The respective checkpoint/sync counts were 256/257 and 32/33. Median CPU time was 1.328 and 1.609 seconds, and all cases matched the independent checksum. Reproduce this workload with `--mib 256 --repetitions 3 --policy 1 --policy 8:1000`.

## Final release against the exact pre-refinement checkpoint

Five 64 MiB trials per build, both compiled with Rust 1.98.1 for Windows x64 MSVC, release `codegen-units=1`, incremental compilation disabled. Windows build 22631 and Balanced power plan were reported. Both used local NTFS and an HTTP/1 loopback fixture, with new state and destination directories for each run. Cache and security-scanner state were not controlled. Every independent checksum matched.

| Measure | Exact `154f966` build | Final refinement release |
| --- | ---: | ---: |
| Median time through committed publication | 2.068 s | 1.799 s |
| Observed range | 1.969–2.187 s | 1.734–1.841 s |
| Median effective throughput | 30.94 MiB/s | 35.57 MiB/s |
| Median process CPU | 0.516 s | 0.250 s |
| Median peak working set | 23,117,824 B | 23,392,256 B |
| Process read bytes | 134,243,662 B | 67,134,782 B |
| Process write bytes | 69,445,442 B | 69,494,719 B |
| Release executable size | 4,912,640 B | 5,240,320 B |

The final default made 64 checkpoint commits and 65 payload syncs. Its median body, verification and publication samples were 1,384 ms, 278 ms and 19 ms. Counts and phase durations are emitted for the final CLI but were unavailable from the baseline executable. These numbers measure this workload on this machine. Physical disk counters were unavailable.

The separate two-worker `idle_queue` example had a **7,450,624-byte** median working set across three runs, with a range of 7,438,336–11,911,168 bytes. Each one-second idle sample registered zero additional CPU time at the resolution of the Windows process counter. The old CLI exits when idle and had no equivalent resident API owner.
