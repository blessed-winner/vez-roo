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
| 1 MiB, conservative verification | 1.903 | 1.827â€“1.969 | 33.63 | 1,377 | 406 | 21 | 0.531 | 22.36 | 64 / 65 |
| 1 MiB, one normal verification read | 1.745 | 1.726â€“1.891 | 36.68 | 1,376 | 259 | 17 | 0.438 | 22.36 | 64 / 65 |
| 4 MiB | 1.077 | 1.046â€“1.179 | 59.42 | 700 | 289 | 21 | 0.375 | 22.32 | 16 / 17 |
| 8 MiB | 0.869 | 0.792â€“1.065 | 73.68 | 486 | 259 | 17 | 0.469 | 22.25 | 8 / 9 |
| 8 MiB or 1 second | 0.916 | 0.877â€“1.043 | 69.88 | 534 | 260 | 18 | 0.469 | 22.27 | 8 / 9 |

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

The three graceful-pause timings were 35.0â€“36.8 ms (median 36.6 ms) at 1 MiB and 49.2â€“76.3 ms (median 57.7 ms) at 8 MiB with the deadline. Both policies committed and reused all 7 MiB in every graceful-pause run. Timing starts when the command is sent and ends when the worker process exits.

Three rotated 256 MiB runs per policy had median times of 7.010 seconds at 1 MiB and 3.375 seconds at 8 MiB with the deadline. The respective checkpoint/sync counts were 256/257 and 32/33. Median CPU time was 1.328 and 1.609 seconds, and all cases matched the independent checksum. Reproduce this workload with `--mib 256 --repetitions 3 --policy 1 --policy 8:1000`.

## Final release against the exact pre-refinement checkpoint

Five 64 MiB trials per build, both compiled with Rust 1.98.1 for Windows x64 MSVC, release `codegen-units=1`, incremental compilation disabled. Windows build 22631 and Balanced power plan were reported. Both used local NTFS and an HTTP/1 loopback fixture, with new state and destination directories for each run. Cache and security-scanner state were not controlled. Every independent checksum matched.

| Measure | Exact `154f966` build | Final refinement release |
| --- | ---: | ---: |
| Median time through committed publication | 2.068 s | 1.799 s |
| Observed range | 1.969â€“2.187 s | 1.734â€“1.841 s |
| Median effective throughput | 30.94 MiB/s | 35.57 MiB/s |
| Median process CPU | 0.516 s | 0.250 s |
| Median peak working set | 23,117,824 B | 23,392,256 B |
| Process read bytes | 134,243,662 B | 67,134,782 B |
| Process write bytes | 69,445,442 B | 69,494,719 B |
| Release executable size | 4,912,640 B | 5,240,320 B |

The final default made 64 checkpoint commits and 65 payload syncs. Its median body, verification and publication samples were 1,384 ms, 278 ms and 19 ms. Counts and phase durations are emitted for the final CLI but were unavailable from the baseline executable. These numbers measure this workload on this machine. Physical disk counters were unavailable.

The separate two-worker `idle_queue` example had a **7,450,624-byte** median working set across three runs, with a range of 7,438,336â€“11,911,168 bytes. Each one-second idle sample registered zero additional CPU time at the resolution of the Windows process counter. The old CLI exits when idle and had no equivalent resident API owner.

## Milestone 4 serial control (before transfer changes)

The release executable at `target\release\vezru.exe` was measured before any Milestone 4 engine changes. The Windows local fixture used deterministic repeating bytes, a fresh queue and destination per trial, an independent Python SHA-256 after the timed interval, and the existing serial engine. Each line below has five measured repetitions. This is a local baseline, not an Internet speed claim.

| Scenario | Repetitions | Median end-to-end | Observed range | Median useful throughput | Median peak working set |
| --- | ---: | ---: | ---: | ---: | ---: |
| One 64 MiB file, uncapped loopback | 5 | 1.304 s | 1.241â€“1.495 s | 49.08 MiB/s | 22.48 MiB |
| Eight 1 MiB jobs, two active queue workers | 5 | 0.865 s | 0.791â€“1.022 s | 9.25 MiB/s | 26.41 MiB |
| One 16 MiB file, 150 ms response delay and 8 MiB/s response cap | 5 | 2.414 s | 2.377â€“2.447 s | 6.63 MiB/s | 22.92 MiB |
| Two 16 MiB jobs, shared 16 MiB/s fixture cap | 5 | 2.304 s | 2.271â€“2.362 s | 13.89 MiB/s | 25.43 MiB |
| One 16 MiB file, weak ETag | 5 | 0.805 s | 0.719â€“0.836 s | 19.87 MiB/s | 22.78 MiB |
| One 16 MiB file, unknown response length | 5 | 0.985 s | 0.970â€“1.125 s | 16.24 MiB/s | 22.45 MiB |

All 30 samples produced independently matching files. The 64 MiB case recorded 64 durable block transactions and 65 payload sync operations per run. The weak-validator and unknown-length cases are serial controls; the current implementation does not issue range requests. Process peak working set and process I/O counters are Windows process measurements, not physical-disk measurements. Verification and publication phase counters are available in raw output; parallel job phase times sum across jobs and should not be interpreted as wall time.

The pre-change raw JSON Lines are retained in ignored `artifacts/milestone4-validation/pre-M4-serial-baseline.jsonl`; the file contains all pre-change scenario samples and their fixture parameters. The earlier paired experiment, superseded by the final after-per-block-sync run below, is kept as `artifacts/milestone4-validation/superseded-paired-experiment.jsonl` for traceability.

Reproduction commands (PowerShell, from the repository root):

```powershell
cargo build --release --locked --workspace
$vezru = (Resolve-Path .\target\release\vezru.exe).Path
$raw = Join-Path $env:LOCALAPPDATA 'Temp\Vezru-M4-serial.jsonl'
python -I tools/bench/loopback.py $vezru --mib 64 --repetitions 5
python -I tools/bench/loopback.py $vezru --mib 1 --jobs 8 --repetitions 5 --raw-jsonl $raw
python -I tools/bench/loopback.py $vezru --mib 16 --latency-ms 150 --rate-mib 8 --repetitions 5 --raw-jsonl $raw
python -I tools/bench/loopback.py $vezru --mib 16 --jobs 2 --shared-rate-mib 16 --repetitions 5 --raw-jsonl $raw
python -I tools/bench/loopback.py $vezru --mib 16 --range-mode weak-etag --repetitions 5 --raw-jsonl $raw
python -I tools/bench/loopback.py $vezru --mib 16 --range-mode unknown --repetitions 5 --raw-jsonl $raw
```

`--latency-ms` delays each response before headers. `--rate-mib` caps each response body, while `--shared-rate-mib` caps all fixture responses together. `--range-mode weak-etag` and `unknown` exercise conservative representation handling. The harness also supports `--range-mode ignore` for a server that ignores future Range headers. `--raw-jsonl` appends all samples and scenario configuration outside the source tree. No range-mode result by itself proves segmented-transfer performance; that comparison requires the adaptive implementation and the same fixture conditions.

## Milestone 4.6 â€” resource and recovery validation

The 4.6 release package was built as Vezru 0.4.0 with Rust 1.98.1, Windows x64 MSVC Release. The tested computer reported Windows 10.0.22631, 12 logical CPUs, about 16 GiB of memory and an NTFS benchmark volume. The CPU model was reported as Intel64 Family 6 Model 186 Stepping 3. Power mode, physical disk type and security-scanner state were not controlled. Loopback fixtures had deterministic known hashes; a new queue and destination were used for every trial, and output hashes were independently checked after the timed interval. Each performance row below has five measured trials after one unmeasured warm-up. Range is the observed minimumâ€“maximum, not a confidence interval.

### Verification read reduction

The adaptive verifier used to read the stage once for a whole-file SHA-256 before Windows Attachment Services and then read it again for the required post-policy block and whole-file verification. On NTFS, the pre-policy read is now omitted for ordinary adaptive transfers. The post-policy ordered verifier compares every durable 1 MiB block with its stored SHA-256 and calculates the whole-file SHA-256 during that same pass. The conservative pre-policy digest remains for non-NTFS staging because a stage-to-final rename can leave crash recovery needing the pre-publication digest. Serial behavior and Windows Attachment Services remain intact.

The same-instrumentation 64 MiB runs had 5 trials per mode and build:

| Build/mode | Median time | Range | Process CPU | Sampled peak working set | Sampled peak private commit | Process reads | Process writes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Preserved 0.3.4, serial | 1.065 s | 1.036â€“1.109 s | 0.219 s | 22.30 MiB | 7.66 MiB | 64.02 MiB | 66.28 MiB |
| Preserved 0.3.4, adaptive | 0.919 s | 0.777â€“1.019 s | 0.281 s | 21.87 MiB | 12.35 MiB | 128.02 MiB | 66.24 MiB |
| 0.4.0, serial | 1.038 s | 0.840â€“1.203 s | 0.188 s | 22.57 MiB | 7.66 MiB | 64.02 MiB | 66.28 MiB |
| 0.4.0, adaptive | 0.778 s | 0.696â€“0.968 s | 0.297 s | 21.70 MiB | 12.33 MiB | 64.02 MiB | 66.24 MiB |

The adaptive process-read count fell from about two payloads to one. The 512 MiB test showed the same reduction: adaptive reads fell from 1,024.03 MiB to 512.03 MiB. Process writes stayed near 1.03 payloads in these tests. These are Windows process I/O counters; the OS cache, physical disk traffic, SQLite traffic and antivirus traffic cannot be separated by this harness. The 64 MiB timing ranges overlap, so the timing difference is not attributed to this optimization. At 512 MiB, old/new timings drifted substantially (old adaptive median 7.480 s; new adaptive median 11.879 s) and are inconclusive; the process-read reduction is the direct measured result. Do not infer a 5 GiB result from these tests.

The 512 MiB 0.4.0 serial/adaptive medians were 13.453/11.879 s, with sampled peak working sets 22.70/22.58 MiB and sampled peak private commits 7.94/14.19 MiB. The large file did not cause proportional working-set growth. Adaptive mode uses more committed memory because it has concurrent range and checkpoint work, but remained bounded in these trials. The noise and old/new drift mean these timings are exploratory rather than a stable large-file speed claim.

### Adaptive comparison after re-probe change

The controller now cools down for three one-stream batches after rejecting extra concurrency, refreshes its single-stream rate estimate, then probes two ranges again when enough work remains. A second successful comparison can raise concurrency to four. A failed four-stream comparison steps down to two before the next comparison. The existing eligibility checks, representation validators, exact `206` bounds and four-request per-origin cap are unchanged. This lets later batches reconsider a change in conditions without spawning unlimited requests.

The release paired loopback measurements after this change were:

| Fixture | Serial median (range) | Adaptive median (range) | Time saved | Median useful throughput, serial/adaptive |
| --- | ---: | ---: | ---: | ---: |
| 32 MiB; 150 ms header delay; 8 MiB/s cap per response | 4.344 s (4.324â€“4.370) | 2.653 s (2.627â€“2.663) | 38.9% | 7.37 / 12.06 MiB/s |
| 32 MiB; starts at 16 MiB/s and changes to 4 MiB/s per response after 1 s | 5.177 s (5.163â€“5.229) | 1.207 s (1.177â€“1.228) | 76.7% | 6.18 / 26.52 MiB/s |
| 128 MiB; shared cap rises from 8 to 32 MiB/s after 1 s; each response capped at 16 MiB/s | 8.383 s (8.372â€“8.399) | 5.197 s (5.173â€“5.256) | 38.0% | 15.27 / 24.63 MiB/s |

Each case used five measured alternating trials plus one warm-up per mode. The 128 MiB fixture initially makes two requests share one 8 MiB/s cap, then raises the aggregate cap to 32 MiB/s while each request remains capped at 16 MiB/s. The observed adaptive maximum of four overlapping requests shows that the controller backed down during the shared bottleneck and later re-probed after its cooldown. This validates that specific synthetic transition, not general real-network adaptation. These wins do not mean adaptive mode wins on ordinary WAN workloads. The earlier fixed shared-cap fixture remains effectively a tie. The Save data default remains on, which means one stream. Turning it off sends the validated adaptive choice through the Chrome native-host command; manual CLI selection remains available. Adaptive is not promoted as the universal default.

### Small-file queue and resource samples

One 100-file queue with 1 MiB per file completed in a median 8.565 s (8.049â€“9.092 s, five trials) or 11.68 MiB/s across 100 MiB of useful payload. Sampled peak working set was 30.68 MiB and sampled peak private commit was 16.85 MiB. The process CPU counter median was 47.83 CPU seconds; because this is a many-job run with concurrent worker threads, it is cumulative thread CPU time and not wall-clock time or single-core utilization. The harness does not convert it into a peak CPU percentage.

The isolated native host started and completed its handshake in a median-like single sample of 0.090 s. Its working set stayed at 8.06 MiB and private commit at 1.91 MiB before and after a five-second idle interval; the process CPU counter remained at 0.0 s at the available 100 ns counter resolution. During the interrupted-transfer exercise, peak working set was 12.98 MiB and private commit 4.24 MiB. This is a disposable fixture host, not a live registered host. Extension incremental memory and browser idle CPU were not measured.

### Adaptive force-stop recovery

The isolated recovery fixture now gates its HTTP responses at the requested network-received fraction, lets the engine finish a checkpoint, reads the durable block count once, then force-stops only the test child. This avoids continuous SQLite reads that can interfere with SQLite's writer. Two trials were run at each progress point on a 32 MiB file. Every recovery completed and independently matched SHA-256. Durable bytes were 2 MiB at the 10% network point, 16 MiB at 50%, 22 MiB at 70%, and 30 MiB at 95%; this difference is expected because network-received and durable bytes are different counters. Bytes served again after restart were 1.31 MiB at 10%, 0.125 MiB at 50%, 0.5 MiB at 70%, and 0.5 MiB at 95% per trial. The 10% case exceeded the proposed below-1% retransmission objective on this small file; it is a real limitation, not hidden by the final digest. These process-kill tests do not prove power-loss durability.

### Package, comparison and unmeasured work

The 0.4.0 package contained 19 files and 12,389,650 bytes: `vezru.exe` was 6,263,296 bytes and `vezru-host.exe` was 5,965,312 bytes. The package is separate from the preserved M3 0.3.4 folder. No Rust dependencies were added. The extension smoke used a disposable headless Chrome profile; it covered packaged detection, an actual direct-media handoff to Mini, managed-stream interaction, worker restart, preferences and host-offline behavior. The Mini visual render used the current package at 460Ã—320 in both themes, four manager views, and all three interface-size preferences.

Thin LTO was tested in a separate target directory with one codegen unit. It reduced the CLI from 6,263,296 to 5,697,024 bytes (9.0%). On the same five-run 64 MiB loopback comparison, serial medians were 0.886 s with thin LTO and 0.889 s with the default profile; adaptive medians were 0.693 s and 0.654 s respectively. The adaptive thin-LTO range (0.623â€“0.875 s) was wider and slower at the median. The small build-size reduction does not justify a default change when runtime benefit is absent and adaptive timing regressed in this sample. The production package therefore keeps Cargo's existing release profile. LTO build time was 95 s versus 23 s for the regular release build in this environment.

| Measurement | Chrome | IDM | Vezru serial | Vezru adaptive |
| --- | --- | --- | --- | --- |
| Small-file completion | Unmeasured | Unmeasured | 100 Ã— 1 MiB: 8.565 s median | Unmeasured |
| 100 MiB completion | Unmeasured | Unmeasured | Unmeasured as one file | Unmeasured |
| 1 GiB / 5 GiB completion | Unmeasured | Unmeasured | Unmeasured | Unmeasured |
| Representative 32 MiB loopback | Unmeasured | Unmeasured | 4.344 s | 2.653 s with latency/cap fixture |
| Idle/peak memory | Unmeasured | Unmeasured | See CLI process figures above | See adaptive process figures above |
| Physical reads/writes | Unmeasured | Unmeasured | Unmeasured | Unmeasured |
| IDM/Chrome recovery and installed size | Unmeasured | Unmeasured | Not comparable | Not comparable |

No competitor was installed and no Internet payload was fetched. Use `tools/bench/public-internet.ps1` only with a trusted direct URL, an explicit byte budget and `-ConfirmDataUse`. Example, after review: `.	oolsenchpublic-internet.ps1 -Url 'https://trusted.example/file.bin' -MaxBytes 104857600 -VezruPath .\artifacts\milestone4.6\package\native\vezru.exe -ConfirmDataUse`. Add `-TransferMode Adaptive` or a trusted `-Sha256` when appropriate. The script omits the URL from its JSONL record and uses an isolated temp queue.

Raw samples for the M4.6 comparison and recovery runs are in ignored `artifacts/milestone4-validation/`. The 100-file run is `m46-small-100.jsonl`; before/after read experiments are `m46-preserved-build.jsonl`, `m46-optimized-build.jsonl`, `m46-large-preserved.jsonl` and `m46-large-optimized.jsonl`; after-controller runs are `m46-latency-capped-after.jsonl` and `m46-changing-rate-after.jsonl`; final recovery evidence is `m46-adaptive-recovery-final-v2.jsonl`. The quick benchmark remains suitable for development checks; these five-trial release comparisons are the comprehensive runs performed here. A 1 GiB/5 GiB release benchmark, physical disk measurement, real WAN comparison, and Chrome/IDM comparison remain unmeasured.

## Milestone 4 paired serial and adaptive results

The final test binary was Windows x64 MSVC Release, **6,248,960 bytes**, Rust 1.98.1. The loopback server used deterministic repeating bytes and each fresh isolated output file was independently hashed after timing. Modes alternated within each case. Each row uses five paired measured runs; the raw file also retains a separate preliminary smoke pair for the two-origin case. Ranges are observed minima and maxima, not confidence intervals.

| Fixture | Paired n | Serial median (spread) | Adaptive median (spread) | Median time saved | Median peak working set, serial / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: |
| One 64 MiB file, uncapped | 5 | 1.015 s (0.968â€“1.547) | 0.918 s (0.886â€“1.131) | 9.6% | 22.65 / 22.06 MiB |
| One 32 MiB file, 150 ms header delay and 8 MiB/s per-response cap | 5 | 4.446 s (4.394â€“4.507) | 2.866 s (2.704â€“2.936) | 35.6% | 22.73 / 21.84 MiB |
| Two 32 MiB files total, one shared 16 MiB/s cap | 5 | 4.335 s (4.250â€“4.382) | 4.282 s (4.204â€“4.399) | 1.2% | 25.44 / 22.98 MiB |
| Two 16 MiB files across two origins, 150 ms and 8 MiB/s per response | 5 | 2.385 s (2.334â€“2.427) | 1.560 s (1.511â€“1.572) | 34.6% | 25.69 / 23.46 MiB |

For the 64 MiB run, median process CPU was 0.156 s serial and 0.141 s adaptive. In the delayed 32 MiB case it was 0.125 s and 0.234 s respectively: adaptive used more CPU seconds while reducing elapsed time. Process reads were 67.13 MB serial and 134.24 MB adaptive on 64 MiB. Out-of-order ranges require an ordered whole-file SHA-256 before Windows Attachment Services, followed by the existing post-policy integrity pass. Process writes were 69.49 MB and 69.45 MB. These Windows counters include non-payload work and are not physical disk measurements. There were 64 MiB checkpoint commits in each run and 65 serial payload syncs versus 64 range syncs. The two-origin cap was not shared between those origin servers; both independently returned the expected bytes.

The shared-cap case is effectively a tie; extra requests do not improve completion when the fixture's aggregate bandwidth is already fixed. The uncapped case is a modest result with a wider serial spread. The latency/capped cases are clearer. All primary comparisons served exactly one payload per output file; the adaptive server observed at most four active response handlers, including two jobs on one origin. These results justify an opt-in adaptive mode and a conservative serial default, not an Internet speed claim.

Five additional adaptive-only samples each checked small files, weak ETags, ignored ranges, and unknown response length. The 1 MiB case used one request and no extra body. The weak ETag case used two requests and the fixture served 24 MiB for a 16 MiB result; the first 8 MiB range had no strong validator and was discarded. Vezru now records that fully received 8 MiB as **Duplicate payload discarded** in job details. Ignored-range and unknown-length fixtures each made one request and served exactly 16 MiB, using the safe serial response. Every file passed the independent hash.

The final release's forced-process-stop fixture stopped after 7 MiB had reached staging. Across three repetitions, the 1 MiB policy reused all 7 MiB, the 4 MiB policy reused 4 MiB and refetched 3 MiB, and the 8 MiB policy reused none. The timed 8 MiB policy also reused none after a 0.2 s stall, but reused all 7 MiB after a 1.2 s stall. Every recovered file passed the independent hash. Graceful pause reused all 7 MiB in all three runs: median pause-to-process-exit was 25.1 ms with 1 MiB commits and 47.5 ms with the 8 MiB/1 s policy. These are serial-path kill/pause measurements; adaptive range interruption and queue reopen are covered by the engine test, not by this process-kill script. Raw lines are in `artifacts/milestone4-validation/interrupt-recovery.jsonl`.

The old pre-change control above used the same Windows machine and a fresh 64 MiB loopback job but was run separately: 1.304 s median. The paired serial baseline is a better comparison for adaptive behavior because the two modes share the final build and alternate order. The old-vs-new timing is not a clean optimization effect; cache, antivirus and machine state were not controlled. No live WAN or IDM comparison was run.

### Reproduction

Run from the repository root after a release build. The JSONL file is ignored with build artifacts and contains every sample, including the preliminary smoke pair. Each trial independently verifies output files.

```powershell
cargo build --release --locked --workspace
$vezru = (Resolve-Path .\target\release\vezru.exe).Path
$raw = Join-Path (Get-Location) 'artifacts\milestone4-validation\benchmark-samples.jsonl'
python -I tools\bench\loopback.py $vezru --mib 64 --repetitions 5 --compare-modes --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 32 --latency-ms 150 --rate-mib 8 --repetitions 5 --compare-modes --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 128 --rate-mib 16 --shared-rate-mib 8 --shared-rate-after-mib 32 --rate-change-after-ms 1000 --repetitions 5 --compare-modes --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 32 --jobs 2 --shared-rate-mib 16 --repetitions 5 --compare-modes --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 16 --jobs 2 --origins 2 --latency-ms 150 --rate-mib 8 --repetitions 5 --compare-modes --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 16 --range-mode weak-etag --repetitions 5 --transfer-mode adaptive --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 16 --range-mode ignore --repetitions 5 --transfer-mode adaptive --raw-jsonl $raw
python -I tools\bench\loopback.py $vezru --mib 16 --range-mode unknown --repetitions 5 --transfer-mode adaptive --raw-jsonl $raw
```

## Windows validation toolkit

Run `tools\windows\benchmark.ps1` with no arguments for the menu, or use the same entry point in automation:

```powershell
.\tools\windows\benchmark.ps1 -Suite Quick
.\tools\windows\benchmark.ps1 -Suite Full -Repetitions 5
.\tools\windows\benchmark.ps1 -Suite LargeFiles -SizesMiB 64,128,256,512,1024 -Repetitions 5
.\tools\windows\benchmark.ps1 -Suite Resources -Repetitions 1
.\tools\windows\benchmark.ps1 -Suite Disk
.\tools\windows\benchmark.ps1 -Suite Recovery
.\tools\windows\benchmark.ps1 -Suite Adaptive
.\tools\windows\benchmark.ps1 -Suite Integration
.\tools\windows\benchmark.ps1 -Suite AllLocal
.\tools\windows\benchmark.ps1 -Suite Report
.\tools\windows\benchmark.ps1 -Suite Compare -Baseline .\artifacts\benchmarks\runs\SESSION\summary.json
.\tools\windows\benchmark.ps1 -Suite Clean -DryRun
```

`AllLocal` is synthetic-only. It runs formatting, strict Clippy, offline workspace tests and release build, JavaScript model and video-detector tests, quick loopback transfers, process-stop recovery, disposable Chrome extension smoke and isolated native-host verification. The Chrome test builds the current workspace candidate into that session's `package` directory, so the preserved M3 package and owner registration are not altered.

Each run directory contains a versioned `summary.json`, incrementally appended `samples.jsonl`, spreadsheet-friendly `samples.csv`, logs, and a self-contained `report.html`. The report has no external assets, shows missing values as unmeasured, and is printable. Warm-ups are preserved in raw data but excluded from measured summaries. New generated data is under ignored `artifacts\benchmarks\runs`; the optional cleanup command previews and only removes run directories with a valid Vezru toolkit ownership manifest and no reparse points.

`-Modes Serial`, `-Modes Adaptive`, `-Modes Both`, `-SizesMiB`, `-Repetitions`, `-DurationMinutes`, `-OutputDirectory`, `-Profile Default|LowImpact|Extended`, `-Seed`, and `-DryRun` are available. Quick uses at most two repeats per mode. Full and LargeFiles default to five measured samples. Five is the minimum for the report to call an adaptive objective pass or fail; smaller paired samples are marked inconclusive. The `-Seed` is recorded for session reproducibility; the current deterministic fixture itself does not use random content.

The public Internet workflow is never included in Quick, Full or AllLocal. It requires `-Url`, `-DataBudgetBytes` and `-ConfirmDataUse`, then asks for a second `DOWNLOAD` confirmation when run from the menu. It prints only the hostname in the preview and omits the URL from result records. Its payload limit applies inside Vezru; it cannot account for every provider-billed protocol byte. The external workflow has not been run as part of this validation.

## Initial toolkit run

On 2026-12-30, the final PowerShell Quick suite completed against the existing Release CLI on Windows 23H2 build 22631, an Intel Core i7-1355U system, NTFS and Rust 1.98.1. It used one measured repetition per transfer case plus separate warm-ups (smoke evidence, not statistical evidence). Small and 5 MiB serial/adaptive outputs passed independent SHA-256 checks; a capped/latency loopback case completed; graceful pause/resume reused the staged 7 MiB; cancellation published no file and explicit discard removed its staging. The current suite session is `artifacts\benchmarks\runs\20261230T172539Z-b3dc8765`. It records a 6,263,296-byte release CLI and its SHA-256. The 7 MiB pause and cancel fixtures are recovery checks, not large-file crash coverage.

An earlier sandboxed attempt failed because the sandbox process could not access the private Windows ACLs used by the disposable queue. That failed attempt remains recorded in its own session. The final Quick run used isolated Windows execution and passed. A harness defect initially supplied an invalid 16 MiB checkpoint option to the cancellation case; it was corrected to 1 MiB and the direct cancellation case plus complete Quick suite then passed.

## Measurement boundaries

The toolkit collects application process I/O counters and periodic working-set/private-commit samples from the existing loopback harness. It does not yet collect ETW physical disk activity, separate connection/DNS timing, full memory/CPU timelines for all phases, persistent Chrome incremental memory, or power/thermal telemetry. `Resources` includes an isolated idle-owner measurement sampled every 500 ms for at least 60 seconds, and release transfer trials sample memory every 100 ms. The current transfer trial runs are separate CLI processes; `Stability` does not claim resident native-host leak detection. Native host and Chrome integration runs use a disposable extension package/profile and are not live owner acceptance. These are explicit gaps, never zero-valued passes.

`Compare` pairs only records sharing scenario, requested mode and payload size. It reports incompatible or absent cases rather than treating them as zero. A baseline comparison is descriptive unless workload, build mode, machine, storage, power and background conditions are reasonably comparable. Exact pre-M4.6 512 MiB implementation binaries are not available from this checkout, so the earlier large-file timing drift cannot be replayed as an exact before/after regression test.

## Final acceptance toolkit evidence (2026-12-30)

Added a single PowerShell entry point at `tools/windows/benchmark.ps1` and extended the existing deterministic harness. It provides interactive and non-interactive suites, Release executable fingerprints, isolated run ownership, incremental JSON/CSV records, a self-contained HTML report, and guarded preview-before-delete cleanup. It contains no new production dependencies and does not include benchmark files in the application package.

The current local Full suite passed its 14 cases. It used five measured serial/adaptive pairs at 1, 5, 32, 64, 100, and 512 MiB; the 100-file case used three pairs; and the additional latency, shared cap, changing bandwidth, weak-validator, and ignored-range cases passed independent output hashes. Adaptive 512 MiB median was 11.811 s versus 13.049 s serial (9.5% median time saved, five pairs). A separate ten-pair 512 MiB run had medians 11.947 s adaptive and 13.416 s serial (10.7% saved). Neither reaches the proposed 15% acceleration target in these uncapped conditions. The exact pre-M4.6 binary remains unavailable, so the historical timing increase cannot be called a confirmed regression or cleared by an exact replay.

A five-pair 1 GiB Release run passed. Serial median completion was 25.517 s (25.236â€“28.889 s), adaptive 23.005 s (22.606â€“23.440 s), for 9.8% median time saved. Both read 1,073,783,134 process-logical bytes for a 1,073,741,824-byte payload (about 1.00004Ã—); this is not physical disk I/O. Sampled peak working set was 23.36 MiB serial and 23.87 MiB adaptive. Verification medians were 2.454 s and 2.482 s; publication medians 25 ms and 20 ms. The tested adaptive output had four active HTTP handlers and zero excess server response bytes.

A 60-second isolated engine-owner idle observation sampled every 500 ms measured 8.07 MiB sampled peak working set and 1.85 MiB private commit. CPU time was below the process-counter resolution for this interval. This is the `idle_queue` engine example, not the registered native messaging host; native-host 60-second idle CPU remains unmeasured. The isolated host integration smoke measured about 8.08 MiB working set after five seconds idle and approximately 12.0 MiB during a synthetic transfer.

AllLocal passed 16 cases (Rust formatting, strict Clippy, workspace tests/build, JavaScript model and detector tests, Quick loopback, six adaptive interruption points, cancel/discard, isolated package, disposable Chrome smoke, isolated native host, and report). The separately run Quick suite, Full, Adaptive, LargeFiles 512 MiB and 1 GiB, Resources, and Integration suites also completed their recorded cases successfully. Historical unsuccessful harness attempts remain in their own session folders; they were not deleted or counted as passing.

The generated evidence is retained in ignored `artifacts/benchmarks/runs`, including sessions `20261230T173729Z-b8657067` (AllLocal), `20261230T180928Z-9d8f547a` (Full), `20261230T175935Z-37c24133` (ten-pair 512 MiB), `20261230T182828Z-9768383c` (1 GiB), and `20261230T182652Z-5a160adc` (Resources). Each contains `summary.json`, `samples.csv`, raw JSONL, logs, and `report.html`.

This is local synthetic validation, not competitive or Internet evidence. IDM and Chrome download comparisons, public Internet tests, ETW physical disk attribution, 5 GiB testing, long-duration resident-host stability, live Chrome registration, owner upgrade/rollback, and finalization-boundary fault injection remain unmeasured or owner-only. Adaptive remains opt-in; the small-file and uncapped results do not support promotion. See `docs/status.md` for the release boundary and acceptance gaps.

The final repeated AllLocal rerun after the reporting and sample-counter fixes is `20261230T184833Z-4759aac8`: 16/16 cases passed. It exercised the packaged extension again in a disposable profile and the native host with an isolated test root. Its adaptive crash trials each recovered to an independently matching final digest. On the 32 MiB fixture, server-served bytes beyond one useful payload were 1,376,256 at the 10% stop (4.10%), 65,536 at 25% (0.20%), 131,072 at 50% (0.39%), 524,288 at 70% (1.56%), 917,504 at 90% (2.73%), and 524,288 at 95% (1.56%). The objective of below 1% avoidable retransmission is therefore not met by every checkpoint timing; durable state and received-but-not-durable bytes are tracked separately. The run validates process-stop recovery, not power-loss durability.

The 1 GiB run's paired median improvement was 9.84% (five pairs; individual paired savings 7.12%â€“21.75%). The Full suite's five 512 MiB pairs had median paired savings 9.49%; one pair was 10.88% slower adaptive, demonstrating meaningful timing variation. In the separate ten-pair run, all pairs favored adaptive by 6.35%â€“14.62%. These are synthetic loopback completions with the specified Release binary and current machine; they do not establish Internet or competing-product performance.

## Milestone 4 adaptive controller refinement (0.4.1 candidate)

The current source adds a direct four-versus-two request comparison and a minimum-work gate. Four requests must show at least 5% more aggregate useful bytes per batch than the measured two-request rate; a loss greater than 5% steps down immediately, and two consecutive non-beneficial four-request batches step down to two. A new four-request probe is allowed only when eight complete 8 MiB ranges remain, so there is room for two observations and a later adjustment. This gate avoids four-request probing for the 64 MiB shared-cap fixture after its initial useful 8 MiB response. The initial response itself remains useful payload; no independent speed-test request is sent. The small-file path streams a complete initial range through the existing serial writer and final integrity checks rather than starting a range task set.

### Release Adaptive suite

Reproduce with:

```powershell
cargo build --release --workspace
.\tools\windows\benchmark.ps1 -Suite Adaptive -Repetitions 5
```

The refined candidate session is `artifacts\benchmarks\runs\20261230T204447Z-1ba73d1d`; the self-contained report is `artifacts\benchmarks\runs\20261230T204447Z-1ba73d1d\report.html`. It ran on Windows 23H2 build 22631, Intel Core i7-1355U, 12 logical processors, local NTFS, Release MSVC with Rust 1.98.1. The working tree was modified; the measured executable fingerprint was `4111d1b8ae009a07d512f5e09452c689a2ce9f7466d3960f2177fa97204c2c4d`. There were 11 passed cases, 78 measured transfer samples and 18 warm-ups. The deterministic harness independently SHA-256-checked every completed file. Per-response and shared caps below are intentionally synthetic loopback profiles, not ordinary Internet conditions.

| Scenario | Serial median (range), s | Adaptive median (range), s | Median paired time saved | Adaptive peak requests |
| --- | ---: | ---: | ---: | ---: |
| Uncapped 64 MiB | 0.825 (0.758â€“0.994) | 0.750 (0.663â€“0.844) | 9.1% (pairs âˆ’5.0% to +26.9%) | 2 |
| 32 MiB, 150 ms response delay, 8 MiB/s per response | 4.352 (4.346â€“4.382) | 2.683 (2.637â€“2.721) | 38.3% | 2 |
| 64 MiB, 2.5 MiB/s per response, 5 MiB/s shared cap | 25.868 (25.840â€“25.907) | 13.291 (13.264â€“13.311) | 48.6% | 2 |
| 128 MiB, shared cap increases after 1 s | 8.383 (8.373â€“8.477) | 5.220 (5.196â€“5.256) | 37.9% | 4 |
| Two same-origin jobs, shared cap | 4.230 (4.181â€“4.267) | 4.179 (4.164â€“4.267) | 0.4% | 4 |
| 64 MiB, per-response capacity decreases | 13.321 (13.260â€“13.392) | 7.381 (7.272â€“7.499) | 44.9% | 2 |

The candidate kept the two-request level in the 64 MiB shared-cap case while completing within 0.8% of the immediately previous candidate's median (13.291 s versus 13.185 s). The preceding session `20261230T201927Z-cb71949d` had reached four requests. This is a cross-session observation, not a paired controlled comparison. It is evidence that the simple remaining-work gate avoids a short-lived four-request peak in that workload, not proof that two streams are the global optimum.

The same-origin two-job case remains important: adaptive had a 0.4% median paired time saving while its observed peak was four across two jobs. There is no cross-job shared-bandwidth controller to coordinate this case. The automatic default is therefore not promoted. Explicit Save data still selects one conservative stream; disabling it requests the adaptive engine. No default preference was changed.

### Small-file path and test evidence

`adaptive_small_file_uses_initial_range_without_range_scheduler` is an isolated 3 MiB Rust queue test. It confirms the server receives exactly one clamped `Range: bytes=0-...` request, that the payload is written and independently hashed, and that the normal publication completes. The first mock-server version incorrectly rejected a valid range extending past EOF; the fixture was corrected to clamp the returned end byte. The five-pair 1/5/8/16 MiB performance results are listed in the small and medium-file sweep below.

The 0.4.1 candidate's `samples.csv` export was repaired to convert ordered dictionaries into CSV rows. In the earlier `20261230T201927Z-cb71949d` session, the `summary.json` and raw JSONL contained correct samples but its CSV mistakenly listed collection metadata. Historical files remain intact. The refined session CSV has named sample columns, and the HTML report reads the valid JSON source data.

### Controller limits and promotion decision

The scheduler still uses batch-completion rates rather than timestamped sliding-window useful throughput, and does not estimate negotiation startup cost, feed writer/checkpoint pressure into decisions, or coordinate bandwidth across different origins. The report records requested/effective mode and maximum concurrent HTTP requests, but not a full decision timeline with each scale-up/down reason. The current experiment does not verify whether a server's 2-vs-4 diminishing-return ratio holds on real networks. The network, same-origin, controller and remaining-time decision requirements are consequently only partially validated.

Keep Automatic as an unpromoted 0.4.1 candidate and retain the existing conservative production preference. No public Internet tests, registered live Chrome-host tests, complete adaptive crash-point matrix, or five-pair small-file post-change timing were run in this focused pass. The 0.4.0 pre-change executable remains available at `artifacts\benchmarks\baselines\vezru-0.4.0-pre-adaptive-refinement.exe`; no live package was overwritten. This pass did not begin Milestone 5.

### Large-file candidate session and final AllLocal

Session `artifacts\benchmarks\runs\20261230T210304Z-c3c3db67` ran five counterbalanced serial/adaptive pairs at 512 MiB and 1 GiB. All output hashes passed independently. It used the same 0.4.1 Release fingerprint, Windows 23H2 build 22631, Core i7-1355U and local NTFS. The wide 512 MiB variance (serial 6.201â€“12.423 s, adaptive 4.366â€“10.656 s) makes the paired 14.55% median saving inconclusive; one of five pairs was 33.53% slower adaptive. At 1 GiB, serial median was 24.598 s, adaptive 21.656 s, paired median saving 11.96% (all pairs +10.61% to +18.61%). Logical read amplification stayed near 1.000x and sampled peak working set was 22â€“24 MiB. The HTML report from that session is available next to its `summary.json` and `samples.csv`.

The final candidate `AllLocal` session is `artifacts\benchmarks\runs\20261230T210042Z-faaafa9f` (17/17 passed). It ran workspace checks (52 Rust tests), 3 model tests, 26 detector assertions, 3 Python report tests, quick loopback samples, six isolated 32 MiB adaptive process-stop recoveries, cancellation/discard, package checks, disposable Chrome smoke and native-host integration. Package size was 12,390,162 bytes across 19 files. All six recovered outputs matched the independent hash; discarded/retransferred server payload was 0.20%â€“4.10% by stop point. This does not claim power-loss durability. Its self-contained dashboard is `artifacts\benchmarks\runs\20261230T210042Z-faaafa9f\report.html`.

### Small and medium-file sweep

Session `artifacts\benchmarks\runs\20261230T211827Z-238ef4f8` ran five counterbalanced pairs at 1, 5, 8, 16, 32, 64 and 100 MiB; the 100-small-file workload used three pairs. The additional two-origin, same-origin shared cap, changing-capacity and validator fallback cases also passed. Every output was independently hashed.

| Payload | Serial median, s | Adaptive median, s | Median paired time saved | Adaptive peak requests |
| --- | ---: | ---: | ---: | ---: |
| 1 MiB | 0.248 | 0.238 | âˆ’16.02% (range âˆ’20.75% to +27.01%) | 1 |
| 5 MiB | 0.317 | 0.368 | âˆ’12.50% (range âˆ’19.74% to +1.78%) | 1 |
| 8 MiB | 0.382 | 0.440 | âˆ’15.03% (range âˆ’20.67% to +2.64%) | 1 |
| 16 MiB | 0.614 | 0.588 | +4.30% (range +3.09% to +26.39%) | 2 |
| 32 MiB | 0.976 | 0.865 | +11.50% (range âˆ’0.81% to +19.83%) | 2 |
| 64 MiB | 0.909 | 0.799 | +11.47% (range +4.23% to +20.78%) | 2 |
| 100 MiB | 1.452 | 1.065 | +26.66% (range +25.34% to +26.79%) | 4 |
| 100 queued 1 MiB files | 10.021 | 9.767 | +0.03% (3 pairs, range âˆ’0.89% to +5.41%) | 2 |

The 1/5/8 MiB adaptive path stayed at one HTTP request, yet 5 and 8 MiB were slower in the paired results. The fast path avoids constructing the range-worker scheduler when the initial useful range contains the full payload, but it still requests a bounded byte range to learn length and validators. These measurements do not show that the full request-negotiation overhead has been removed. The 16â€“64 MiB gains are modest and noisy; 100 MiB and latency/rate-limited workloads show larger synthetic gains. These are observations from this session, not universal performance estimates.

## Milestone 4A adaptive controller validation (2026-12-31)

The 0.4.1 pre-change executable was preserved and fingerprinted at `artifacts/benchmarks/baselines/vezru-0.4.1-m4a-baseline.exe` (`4111d1b8ae009a07d512f5e09452c689a2ce9f7466d3960f2177fa97204c2c4d`). Final candidate fingerprint is `197ef2d3eb717d23f38ce81e520bd32b5565cacc8ec4afa43eaa5cc6be744a27`; size 6,296,064 bytes. All results below use Release builds, deterministic local HTTP fixtures on `127.0.0.1`, fresh isolated queue/destination directories, alternating serial/adaptive order, separate warm-ups, and independent final SHA-256. They do not represent Internet performance.

### Final full AdaptiveIntelligence run

Session: `artifacts/benchmarks/runs/20261231T052819Z-5e841c43`.

- 20 validation cases passed; 0 failed or blocked.
- 220 measured samples and 38 warm-up samples.
- 326 decision events: 66 initial serial, 54 two-request probes, 5 four-request probes, 18 saturation steps down, 4 diminishing-return events, plus range-boundary/pressure/cooldown observations.
- All fixture results independently matched the expected digest.
- Per-response capped 64 MiB: median serial 8.554 s, adaptive 6.232 s, median paired saving 27.61% across 5 pairs.
- Saturated shared capacity 64 MiB: 4.723 s versus 4.641 s, paired median saving 1.65% across 5 pairs.
- Same-origin competing 2-job workload: 4.344 s versus 4.317 s, effectively flat (-0.01% paired median) across 5 pairs; peak observed concurrency was 4. Aggregate completion alone does not establish per-job fairness.
- Dynamic-capacity 128 MiB: 5.799 s versus 5.460 s, paired median saving 5.51% across 5 pairs; peak requests 4.
- Uncapped 64 MiB: 1.833 s versus 1.509 s, paired median saving 14.67% across 5 pairs (slightly under the 15% objective).

Subsecond small-file measurements have broad paired ranges. A separate same-binary 10-pair run at 1/5/8 MiB saved -2.54%/-2.34%/-6.55% (serial/adaptive medians 0.317/0.317 s, 0.446/0.439 s, 0.558/0.589 s). The final full run measured +7.45%/+4.17%/+9.27% saved with paired ranges -50.82..+38.14%, -19.91..+36.17%, and -12.50..+23.26%. The 8 MiB outcomes conflict, so that objective is inconclusive. Avoid using percent alone for these subsecond cases; the full-run absolute median differences were small.

### Large-file runs

512 MiB session `artifacts/benchmarks/runs/20261231T051420Z-fe22eb2c`: 10 pairs, serial median 15.45 s (14.85â€“18.72), adaptive 13.52 s (13.29â€“14.13), paired median saving 11.25% (8.59â€“27.77%). Adaptive sampled peak working set median 22.3 MiB; logical read amplification 1.00006x; maximum observed HTTP concurrency 2.

1 GiB session `artifacts/benchmarks/runs/20261231T052048Z-17f9db1e`: 5 pairs, serial median 30.86 s (25.47â€“34.27), adaptive 21.54 s (20.36â€“27.52), paired median saving 20.06% (11.11â€“30.54%). Adaptive sampled peak working set median 22.8 MiB; logical read amplification 1.00004x; maximum observed HTTP concurrency 2. Every final file matched the independently known digest. Timing conditions included battery operation and uncontrolled cache/background scanner state; no cause is assigned to historical timing drift.

### Interpretation and constraints

A global queue-owner semaphore caps active HTTP requests at four, while the per-origin cap remains four. This is a resource bound, not a demonstrated global bandwidth optimizer. Four-request probes are disabled with competing queue jobs or downstream backpressure; current evidence does not establish per-job fairness across several different origins. The controller uses completed-batch useful-byte rates with a three-sample median, not a continuous packet-rate speedometer. Request startup is composite dispatch-to-headers latency; DNS/TCP/TLS are not measured separately. Storage pressure is based on observed downstream/checkpoint wait, not physical disk telemetry.

`VEZRU_ADAPTIVE_TRACE=1` opts in to bounded decision output on a local adaptive, Save-data-off run. Example: `python -I tools/bench/loopback.py .\target\release\vezru.exe --mib 64 --repetitions 5 --compare-modes --adaptive-trace --scenario "local capped profile" --decision-jsonl .\artifacts\benchmarks\runs\<session>\decisions.jsonl --raw-jsonl .\artifacts\benchmarks\runs\<session>\samples.jsonl`. No public endpoint is used by this command.

The benchmark wrapper now passes its case name into each loopback sample. Samples carry scenario, trial, execution order, build fingerprint and units, so paired reports do not merge unrelated same-size workloads. Report generation is presentation status, not a validation case; legacy pseudo-cases named `HTML report` are excluded from case totals. `python -I tools/bench/test_report.py` verifies pairing and totals. Current final dashboard is `artifacts/benchmarks/runs/20261231T052819Z-5e841c43/report.html`.

Do not promote Automatic based on these loopback measurements. Save data remains enabled by default and is unchanged. Milestone 4 remains open; no Internet data was used. Storage-latency fault injection, comprehensive crash boundaries, live registered Chrome and real-network behavior remain unvalidated.

The separate final-candidate `Adaptive` suite session `artifacts/benchmarks/runs/20261231T054810Z-67f5fc2a` passed 10/10 cases (78 measured, 18 warm-up samples). High latency/per-response cap paired median saving was 15.68%; shared cap with limited range runway 36.55%; shared capacity improving mid-transfer 35.25%; same-origin shared cap 1.41%; decreasing response bandwidth 14.67%. Ignored-range, weak-validator and unknown-length cases fell back to one request with no excess server body. Unknown-length fallback was slower by 22.64% paired median in three noisy subsecond pairs despite no duplicate payload.

#### Weak-validator fallback follow-up

The preceding weak-validator statement was incorrect. Session `20261231T060629Z-408e36bd` included the case and measured 8 MiB of discarded initial range followed by a 16 MiB full response. The correction closes that partial response immediately after detecting the weak validator. Rebuilt candidate SHA-256: `0416da836289d3940c694e6c56cd1665b22592ec858b66fa5a724c4492a3790b`. Corrected Adaptive session `20261231T061428Z-897fd2bc` passed all 10 cases and independently verified hashes. Across three measured weak-validator adaptive trials, the server successfully wrote 262,144, 1,048,576 and 262,144 excess bytes respectively (application duplicate accepted-byte count 0); early close prevents consuming the rest of the 8 MiB probe, but cannot recall response bytes already in flight. This is reduced, not zero, payload overhead. The `060629` session used the pre-rebuild executable and is retained as pre-fix evidence. No network outside loopback was used.

Final packaged Integration session `artifacts/benchmarks/runs/20261231T062318Z-f7f1fdef` used the corrected fingerprint and passed all four validation cases. Its isolated package contains 19 files and 12,448,018 bytes. The disposable Chrome smoke verified rendered overlays and popup behavior; the isolated native-host fixture verified framing, recovery and queue behavior. This does not verify the owner's live registration or Chrome profile. The final workspace checks passed format, strict Clippy, debug/release workspace tests (57 each), release build, three JS model tests and five report tests. The video detector fixture that constructs `*.test.invalid` frames was omitted to avoid any risk of attempted non-loopback traffic. The loopback fixture now reports concurrent HTTP requests separately from concurrent range requests, so an abandoned range overlapping its non-range fallback is not mislabelled as parallel range acceleration. A focused post-correction weak-validator transfer was classified `adaptive-single-range`, with one range request, one non-range fallback request and 524,288 bytes of server-observed in-flight excess.

The final corrected-accounting Adaptive dashboard is `artifacts/benchmarks/runs/20261231T063000Z-d158ef78/report.html` (10/10 smoke cases). It uses one measured pair per scenario; use `artifacts/benchmarks/runs/20261231T061428Z-897fd2bc` for three-pair comparison evidence and keep its effective-mode values interpreted with the updated concurrent-range field from the focused regression record. The smoke dashboard is not sufficient for statistical performance claims.

Eight additional 32 MiB adaptive forced-stop trials (two each at 10/50/70/95%) all recovered durable coverage and final hashes. Duplicate server payload was 131,072â€“524,288 bytes per 32 MiB file (0.39â€“1.56%); the under-1% target therefore failed at some stop points. Details are `artifacts/benchmarks/runs/20261231T052819Z-5e841c43/recovery.jsonl`. The final Adaptive dashboard includes a selected-baseline comparison with exact-fingerprint historical session `20261230T204447Z-1ba73d1d`; the comparison is cross-session, with uncontrolled power/cache/security conditions.

## Milestone 4A.1 completion pass (2026-12-31)

The final isolated Release CLI candidate is `artifacts/benchmarks/baselines/vezru-0.4.1-m4a1-final-candidate2.exe`, SHA-256 `a4c4e8ea538188eab2d67ea0f9b02f99acb0438feece72a082becc44cae0c6b5` (6,393,344 bytes). The original 0.4.1 binary (`4111d1b8...04c2c4d`, 6,262,784 bytes) and previous M4A binary (`0416da83...2a3790b`, 6,292,480 bytes) remain preserved. The intermediate first candidate is retained separately and is not the final fingerprint.

The controller now records a bounded monotonic throughput window (9 points maximum, sampled every 250 ms) based on newly checkpoint-accepted coverage, separately from raw received and uncheckpointed bytes. The window feeds later concurrency decisions; batch medians remain an auxiliary fallback. For an eligible initial partial response, a completed 1 MiB verified block plus startup/remaining-work gates can start a second disjoint range while the initial 8 MiB range remains in flight. In a controlled 32 MiB / 150 ms / 8 MiB/s per-response profile, five pairs on the final candidate measured median serial 4.474 s and adaptive 3.013 s (median paired saving 32.99%; each pair saved 32.06%â€“33.42%). Request 2 started at about 446 ms; the preceding candidate started it after the first 8 MiB response, around 1.14 s. Compared with the original binary's adaptive median of 2.963 s in the same session, the final adaptive median was 1.7% slower. This is synthetic loopback evidence only.

A first five-pair 1/5/8 MiB session was noisy and missed the no-more-than-5%-regression target for 1 and 8 MiB. A separate 15-pair 1/8 MiB follow-up was near neutral (median paired saving about 1.4% and 1.1%, respectively). Preserve both; the small-file objective is inconclusive because short transfer times varied substantially by session. The benchmark dashboard session `artifacts/benchmarks/runs/m4a1-toolkit-final` contains 20 passed harness cases, 92 measured serial/adaptive samples and 38 separate warm-up samples; most non-small scenarios have one pair and are smoke evidence, not statistical performance conclusions.

Final-candidate process-stop recovery used a 32 MiB isolated fixture at 10%, 50%, 70%, and 95%: 4/4 recovered and all independent SHA-256 checks passed. Server-observed excess was 327,680 / 131,072 / 524,288 / 524,288 bytes (0.98%, 0.39%, 1.56%, 1.56%). This remains above the below-1% objective for two interruption points and does not prove power-loss durability. Final isolated Integration passed in session `artifacts/benchmarks/runs/m4a1-integration-final4`: 19 files, 12,653,556 bytes, disposable Chrome and host fixtures. The host fixture sampled 8.1 MiB idle and 12.0 MiB during its stalled-transfer case. These are not live registration tests.

The initial comparison that exposed the high-latency slowdown showed request 2 dispatched only after the first 8 MiB range finished. The corrected final candidate probes after one accepted checkpoint. Range work still uses bounded batches, so this does not establish fully rolling scheduling, complete global bandwidth estimation, or storage-latency fault-injection coverage. Cross-origin shared-capacity fairness and controlled slow-writer/checkpoint fixtures were not measured in this pass. Physical disk activity remains unmeasured; process logical I/O is not physical I/O. No public network or external download was used.


### Final-candidate large-file measurements

The final 0.4.1 candidate was also measured on five paired loopback trials each at 256 MiB, 512 MiB, and 1 GiB in `artifacts/benchmarks/runs/m4a1-large-final` (Release, one warm-up per mode, fresh queue/destination, independent SHA-256). Median serial/adaptive completion was 3.143/2.639 s at 256 MiB (median paired saving 14.60%, paired range -23.01% to +29.93%); 12.435/11.583 s at 512 MiB (9.39%, paired range -6.40% to +14.78%); and 21.186/18.994 s at 1 GiB (9.67%, paired range -0.76% to +17.37%). The 512 MiB serial spread was 10.03–13.69 s, so the environmental timing drift remains visible; the adaptive median was lower but not every pair won. Sampled adaptive working-set medians were 22.0, 22.1, and 23.3 MiB. Logical read-amplification medians were 1.000108x, 1.000062x, and 1.000038x. All expected hashes passed; physical disk activity was not measured. These results complete the local 256/512/1024 MiB paired matrix but do not establish Internet performance.

## Rolling adaptive range replenishment (Task 1, 2026-12-31)

The adaptive transfer path in `crates/engine/src/queue/transfer.rs` now retains a bounded `JoinSet` across controller measurement epochs. As a range worker finishes, the transfer owner dispatches the next eligible disjoint range immediately when the controller still allows capacity. It no longer waits for every range in the current batch before replenishing a released slot. The controller remains authoritative: scale-down stops future dispatch while useful in-flight ranges drain; cancellation, errors, pause, representation invalidation and completion keep the existing owner/drain/finalize flow. Active work is not split or abandoned. The four-request global and per-origin bounds are unchanged.

The existing opt-in trace now includes worker-completed and replacement-dispatched events with anonymous job/range IDs, offsets, timestamps, active/remaining work, and controller decision. The benchmark fixture can delay a chosen byte interval after its first MiB, then rebase rate throttling after the delay (so a stall does not create an artificial catch-up burst). Its report metric counts a rolling replacement only when an intervening range finishes and replacement work starts before the targeted delayed range completes.

Focused reproduction:

```powershell
.\tools\windows\benchmark.ps1 -Suite RollingScheduler -Repetitions 5
```

The suite is loopback-only, uses a 128 MiB deterministic payload and 150 ms response delay, caps each response at 8 MiB/s, and stalls the 8–16 MiB interval for 5 seconds after its first MiB. Each fresh sample is independently SHA-256 checked. A `RollingScheduler` pass requires all five measured adaptive trials to show replacement dispatch during the stall. The output stores `summary.json`, `samples.jsonl`, `samples.csv`, `decisions.jsonl` and `report.html` in the normal ignored benchmark run directory.

Final suite session: `artifacts/benchmarks/runs/m4a1-rolling-final3` (10 measured mode samples = five serial/adaptive pairs; warmups are separate). Candidate SHA-256 `8794baf6443545406a49cca6eafd5f7f3d2ec627f185a81a3c054b30a1c3ab0b`, 6,398,464 bytes. Serial median completion was 21.560 s (21.506–21.914); adaptive was 10.439 s (10.410–10.491); median of the five paired time savings was 51.59% (51.50–52.13). All hashes passed. Each adaptive run reached four concurrent range requests, recorded four rolling replacements during the targeted stall, and observed zero duplicate server payload. Adaptive sampled working-set values were 21.70–22.22 MiB. Logical I/O values in the raw records are process-attributed logical I/O; physical disk activity was not measured.

An identical-fixture comparison to the preserved previous M4A.1 executable is in `artifacts/benchmarks/runs/m4a1-rolling/summary.json`, with the five counterbalanced pair records in `cross-build-pairs.jsonl`. Baseline hash `a4c4e8ea538188eab2d67ea0f9b02f99acb0438feece72a082becc44cae0c6b5`; candidate hash `8794baf6443545406a49cca6eafd5f7f3d2ec627f185a81a3c054b30a1c3ab0b`. Baseline adaptive median was 12.752 s, candidate adaptive median 10.434 s, and median paired improvement was 18.01% across five pairs (range 17.24–18.34; five candidate wins). The baseline had zero measured rolling replacements during the stalled-range interval; the candidate proved them in all five pairs. This conclusion applies to this controlled uneven-range fixture, not all network conditions.

One exploratory controller assessment revealed that a four-request minimum-work gate counted only unclaimed ranges. Rolling dispatch can move useful work into active ownership, so that count could falsely reject a four-request probe. The gate now counts both eligible unclaimed ranges and active range work. A marginal one-to-two result also requires two consecutive non-beneficial windows before stepping down; a sustained >=10% regression still steps down immediately. This avoided reacting to one noisy window without weakening harmful-regression response.

Final-candidate regression evidence: the `Recovery` suite passed graceful pause recovery and four adaptive process-stop recoveries (32 MiB each at 10/50/70/95% stop targets), all with correct independent final hashes. The `Integration` suite passed isolated package validation, disposable packaged-Chrome smoke and isolated native-host protocol/queue fixture. Final offline Rust formatting, strict Clippy, debug and Release workspace tests (66 each), Release workspace build, six Python report tests and three JS model tests passed. These checks do not certify power-loss durability or live owner Chrome/native-host registration. Recovery's server-observed retransmission was 327,680, 1,114,112, 1,572,864 and 1,572,864 bytes; this is retained as an observed limitation, while all recovered content was correct.

This closes the rolling-range replenishment implementation and validation task only. Cross-origin bandwidth optimization, controlled storage-latency fault injection, the broader final acceptance matrix, and owner acceptance remain outside this task. Save data remains enabled by default, Automatic is not promoted, Milestone 4 remains open, and no Milestone 4B or Milestone 5 implementation was started.

## Global coordination Task 2 (2026-12-31)

Task 2 evidence is isolated under `artifacts/benchmarks/runs/m4a1-task2/`. The exact Task 1 baseline is `baseline-task1-rolling.exe` (6,398,464 bytes; SHA-256 `8794baf6443545406a49cca6eafd5f7f3d2ec627f185a81a3c054b30a1c3ab0b`). The final Task 2 Release candidate is `candidate-global-coordination-final.exe` (6,464,512 bytes; SHA-256 `22d34a362108112e70cd330672a3035ce6d0f8a6858d22eb7fe6a9c15a9e228c`). No production dependency was added.

The local multi-origin fixture was calibrated using direct loopback clients: independent 8 MiB/s origin limits measured 8.011 and 8.029 MiB/s, 16.022 MiB/s aggregate. The shared-cap fixture uses one common limiter for both distinct loopback ports. The final candidate's post-fix traced smoke records are `post-fix-smoke.jsonl`: one serial/adaptive pair, serial 8.466 s, adaptive 4.641 s, two adaptive jobs each capped at two concurrent ranges, aggregate peak four HTTP requests, no duplicate server payload, and both independent SHA-256 checks passed. Scale-up probes began at 289 and 293 ms. Calibration and transfer used synthetic local payload only.

The last completed five-pair counterbalanced Task 1 comparison before the final early-rate estimate change is `cohort-cross-build/paired-summary.json` and `paired-samples.jsonl`. Cross-origin shared-cap adaptive completion improved 0.52% median paired (four wins, one loss). Cross-origin independent adaptive completion regressed 9.33% median paired (zero wins, five losses), while serial controls were within 0.02% median. A final-candidate five-pair rerun was attempted but did not complete or persist samples; it is not counted. Thus the prior regression is reproduced evidence for the earlier Task 2 candidate, and the final candidate's paired result is inconclusive despite the traced early-probe change and smoke completion.

The four-queued-job production-path validation from the prior coordinator candidate is retained in `four-job-validation/samples.jsonl`. The queue admitted two jobs at a time (the configured active-job limit remains unchanged); all file hashes passed, but one comparable four-job trial's Jain completion-rate fairness index was 0.897, slightly under the 0.90 objective. This does not claim four simultaneously admitted jobs or a universal wall-clock fairness bound. Existing request limits stayed at four global and four per canonical origin; when jobs compete, each job's request allocation remains bounded at two. The FIFO permit broker prevents a continuously replenishing job from jumping eligible waiters at each permit release.

Final-candidate checks after the last source change: `cargo fmt --all -- --check`, strict offline Clippy, debug workspace tests (74 passed), Release workspace tests (74 passed), and Release workspace build all passed. Fixture/report Python tests had passed earlier in this task; no live Chrome, registered native host, public endpoint or physical-disk measurement was used. Process I/O figures remain logical I/O only.
# Task 2 fixture correction — 2026-12-31

The historical `--origin-rate-mib` option in `tools/bench/loopback.py` was
implemented as a per-response budget. Its timing state was keyed by the HTTP
handler instance, so each new Range response received another limiter. Earlier
reports called this an aggregate per-origin cap. That label was incorrect;
the archived records and timing remain historical evidence for the actual
per-response semantics and must not be compared to an aggregate-origin cap.

Fixture version 2 names the models explicitly:

- `--rate-mib`: cap each HTTP response independently.
- `--origin-cap-mib`: one aggregate budget shared by every response to the
  selected origin; repeated Range requests and replacements retain the same
  budget.
- `--shared-rate-mib`: one aggregate budget shared across all fixture origins.
- These can be combined; the tightest active budget applies. The legacy
  `--origin-rate-mib` spelling remains per-response for compatibility and is
  recorded as `legacy-per-response-per-origin` in raw metadata.

The limiter uses monotonic scheduled reservations with a 256 KiB bounded burst
per budget. Shared state is retained for the whole fixture lifetime and chunk
reservation is made under a lock while waiting and writing occur outside it.
Calibration exercises concurrent 1/2/4 request distributions and checks both
steady-state tolerance and the configured rate envelope. Two independently
configured 8 MiB/s origin aggregate caps calibrate to about 16 MiB/s total;
four 8 MiB/s per-response caps can approach 32 MiB/s. This explains the
historical 27.58 MiB/s observation without implicating Vezru's coordinator.

The paired runner writes a session manifest before trials, flushes each sample
and attempt event, fingerprints both executables and rejects incompatible
resume settings. A lifetime-held session lock prevents two resumed processes
from writing one session concurrently. Duplicate trial keys fail validation.
Each child uses a unique raw file so an interrupted attempt remains separate
from a retry. Use the same executable paths, fixture version, scenarios, seed
and repetition count with `--resume`; it will not silently merge a different
configuration.

### Combined limiter pacing correction (2026-12-31)

The first layered implementation could reserve a shared slot before a
response's local per-response/origin pacing time arrived. Those future
reservations could sit ahead of already eligible responses in the shared
queue. Fixture v2 now reserves and waits for the local response/origin budgets
first, then enters the shared budget queue. Local reservations remain atomic
with each other; no lock is held while sleeping or writing. A deterministic
four-stream test and the live concurrent calibration verify the combined
4 MiB/s per-response, 8 MiB/s per-origin, 12 MiB/s cross-origin profile.
Balanced two- and four-request distributions reached 12.02 and 12.01 MiB/s;
both stayed within the 12 MiB/s plus 256 KiB shared burst envelope. This is
fixture pacing behavior, not a production download-engine change.
# Task 2 final correction note (2026-12-31)

The historical `--origin-rate-mib` setting was implemented with a limiter
keyed to an individual response. It therefore represented a per-response cap,
even though the name and some report text implied an aggregate per-origin cap.
Single-response calibration could not reveal the error. Four concurrent
8 MiB/s responses could approach 32 MiB/s, which explains the historical
27.58 MiB/s observation; it is not evidence that the downloader exceeded two
true 8 MiB/s origin budgets. Fixture v2 preserves the old alias semantics and
adds explicit `--origin-cap-mib` and `--shared-rate-mib` aggregate budgets.

Fixture v2 calibration passed concurrent 1/2/4-request checks for per-response
8 MiB/s, aggregate 8 MiB/s per origin, and aggregate 12 MiB/s across origins.
The burst allowance is 256 KiB per limiter. A layered per-response + origin +
shared restriction stayed under the configured envelope but reached only about
9.6 MiB/s of a configured 12 MiB/s during the calibration window. Treat this
combined mode as a safe upper bound, not as a calibrated performance profile.
The underlying rate-wait interaction was not corrected in this pass.

The paired runner now writes a manifest before runs, fsync-appends each result,
keeps warm-ups separate, protects sessions with a lock, records interrupted
attempts, rejects duplicate trial keys, validates binary/fixture/configuration
compatibility on resume, and retries transient Windows manifest replacement
errors. The regression tests are `test_paired_loopback.py`.

Task 2 probe measurements use an explicit overlapping cohort: every owner in a
cohort shares the same pre-probe aggregate rate, useful-byte counter and
monotonic start time. Each owner must still show individual improvement as
well as aggregate improvement. An exclusive-probe experiment was measured and
reverted because it introduced a 13.48% median paired regression on the
independent per-response profile. The final common-baseline implementation
keeps overlapping probes attributable without delaying a second job's early
parallel request.

The final Task 2 evidence is in
`artifacts/benchmarks/runs/m4a1-task2/task2-final-paired/`. The final binary
fingerprint is recorded in `candidate-task2-final.exe` and
`final-manifest.json`. Three final five-pair comparisons cover shared,
per-response and aggregate-origin caps. This evidence does not cover the full
3/4-job, late-arrival, mixed-strategy and dynamic-bandwidth matrix; Task 2 is
not declared closed on this evidence.

The final controller also distinguishes a marginal probe result from a harmful one. A small aggregate dip no greater than 5% does not immediately reduce concurrency; the existing two-window one-versus-two assessment decides whether to step down. The final delayed-range trace recorded a `DiminishingReturns` event with concurrency retained at two. On five final-hash trials, median completion was 14.06 s adaptive versus 21.58 s serial; the preserved Task 1 binary measured 13.75 s adaptive under the same fixture.

## Storage-pressure feedback

Adaptive range downloads now observe the existing payload write and checkpoint-acknowledgement path. The feedback window stores at most five monotonic samples. A sample is the composite time from starting the block write through the queue's checkpoint acknowledgement; it does not claim physical device throughput. Three samples at or above 100 ms spanning at least 400 ms indicate moderate pressure. Three samples at or above 300 ms spanning at least 600 ms indicate severe pressure. Five consecutive samples below 50 ms clear pressure. These thresholds avoid reacting to a single delayed write and use hysteresis during recovery.

Moderate pressure prevents scale-up beyond two requests and severe pressure targets one request. Existing useful requests are allowed to finish, while the rolling scheduler stops refilling beyond the pressure-limited target. Each worker owns at most one 1 MiB range block and waits for its acknowledged checkpoint before progressing. At the current four-request ceiling, active range-block allocations are therefore bounded at 4 MiB across jobs; the pending-byte counter describes those same resident blocks and is not additive. HTTP library/socket buffers and the serial writer path are separate and are not claimed in this bound. The production build has no fault-injection controls; deterministic delay injection is compiled only into tests.

The production-path loopback regressions `adaptive_storage_pressure_is_bounded_suppresses_work_and_recovers`, `one_slow_storage_operation_does_not_trigger_concurrency_reduction`, and `two_jobs_make_progress_through_shared_checkpoint_pressure` exercise sustained delay, a single delayed operation, recovery, two concurrent jobs, final SHA-256, and peak block-buffer accounting. Test-only fault configuration cannot be selected by the normal CLI or native host.
# Persistent Task 2/3 acceptance

The fail-closed acceptance runner stores each session under
`artifacts/benchmarks/runs/task23-acceptance/<session-id>/`. Start a session
with `.\tools\windows\benchmark.ps1 -Suite Task23Acceptance -AcceptanceAction New`,
run or resume it with `-AcceptanceAction Run` / `Resume -AcceptanceSession
<session-id>`, inspect it with `Status`, and generate the JSON and printable
HTML decision with `Report`. The Python entry point is
`python -I tools/bench/acceptance.py <new|run|resume|status|report> ...`.

Sessions atomically persist their manifest, append test attempts with flushes,
retain command output, and fingerprint the preserved binaries, Rust source,
fixture source and runner source. Compatible completed common checks are
reused; changed inputs invalidate affected work. The runner does not expose a
manual PASS/skip command. It exits 0 only when all applicable mandatory
requirements have evidence, 1 for an executed check failure, 2 when mandatory
acceptance remains incomplete, and 3 for invalid evidence or runner failure.
An initial run of the 2026-12-31 session ended incomplete and is retained in
the attempt history. The session was resumed, the remaining cases were
executed, and the final manifest below is authoritative.

### Authoritative refresh — 2027-01-01

The earlier completion paragraph above documents a superseded incomplete run.
The same persistent session was resumed and completed after adding the solo
global-probe attribution regression test and current-build evidence collectors.
Its current manifest reports 43/43 PASS and exit code 0. The final CLI is
`artifacts/benchmarks/runs/task23-acceptance/20261231T204524Z-cc4f8e63/candidate-task3-final-solo-probe-fixed.exe`
with SHA-256
`b1a558851de6d2b9f25e66cee6a264b063172c55716b728ccc67e30a88bc66c8`.
The latest report is `acceptance-report.html` and its machine-readable source
is `acceptance-report.json`.

Five exact-build counterbalanced profiles each contain five serial and five
adaptive pairs: `t2-07-final-vs-task1`, `t2-07-final-solo-probe`,
`t2-13-cross-shared-solo-probe`, `t2-14-cross-independent-solo-probe`, and
`t2-06-100-solo-probe`. All measured candidate payload hashes passed. The
corrected single-job diagnostic records a global probe as inconclusive with
one active job and retains two-request rolling operation. For Task 2 versus
the final candidate, the adaptive median paired improvements were +0.46%
(rolling), +0.22% (shared-cap origins), +0.50% (independent per-response
origins), and -3.36% (100 small files). The small-file slowdown remains within
the 5% comparison objective. The offline suite also passed formatting, strict
Clippy, 90 engine unit tests, 11 HTTP integration tests, 3 host unit tests and
1 CLI integration test in Debug and Release, plus 48 Python tests. The
recovery-after-pressure test uses a per-response loopback rate cap so
parallelism has repeatable measurable benefit after storage recovers; three
targeted repetitions and both final Rust profiles passed. The earlier flaky
uncapped fixture attempt remains visible in `runner.log`.

The 100-file adaptive profile recorded 84.28 s median process CPU for Task 3
versus 69.30 s for Task 2 (+21.6%) across five measured runs each. Its paired
completion timing remained within the 5% objective; sampled working set was
31,764,480 B versus 31,789,056 B, and process logical reads/writes were nearly
unchanged. CPU attribution was not isolated. This is a non-blocking resource
limitation, not a claim of physical-disk I/O or a benchmark pass on CPU.

### Task 4 acceptance — active candidate and continuation

Task 4 session `20270101T140907Z-f12add9e` records the initial candidate
`a4a0fc76dbde5b88cfcc5b1b0c8f4ce526eb3560b3274fb8b089b248061bb1fb` and the
fixture-v6 D01–D20 matrix, 1/5/8 MiB comparisons, CPU pairs and 256/512/1,024
MiB pairs. The acceptance runner preserves failed attempts and requires exact
candidate and fixture identities. Do not combine those rows with the later
Task 4 candidate.

Payload accounting then changed the production queue record and trace schema.
The authoritative candidate for that source is
`artifacts/benchmarks/runs/task4-acceptance/20270101T162202Z-4600e639/candidate-task4.exe`,
SHA-256 `cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759`,
6,488,576 bytes. Its isolated package is `package-task4-final/`; the
extension-inclusive zip is `task4-package.zip`. The complete Task 4 behavioral
and performance matrix has not been executed against this changed binary.
Focused accounting/migration tests, strict offline Clippy, formatting and
Release build passed. Full integration tests use Vezru's private staging ACL
and should run with the owner's approved elevated local test token. No public
network is used.

Resume the persistent suite with:

```powershell
$env:CARGO_NET_OFFLINE = 'true'
python -I tools/bench/acceptance.py resume 20270101T162202Z-4600e639
python -I tools/bench/acceptance.py status 20270101T162202Z-4600e639
python -I tools/bench/acceptance.py report 20270101T162202Z-4600e639
```

The runner may reuse only compatible evidence. Evidence from
`20270101T140907Z-f12add9e` belongs to a different candidate and must not be
reported as final-candidate validation.

## Task 4 final paired profiles

Final Task 4 comparisons use fixture v6 and the preserved exact candidate fingerprint cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759. The persistent session is artifacts/benchmarks/runs/task4-acceptance/20270101T162202Z-4600e639/. It contains ten-pair process-CPU comparisons on the 100-file workload (against Task 2 and accepted Task 2/3), ten-pair 64 MiB uncapped profiles, five-pair delayed rolling comparisons, five-pair 256/512/1024 MiB profiles, eight small-file sizes, and fifteen-pair uncapped and 100 ms latency profiles at 1/5/8 MiB. A predeclared second fifteen-pair 8 MiB uncapped profile is retained as a confirmatory session because the first profile had wide spread. Each paired session separates warm-ups, persists rows after each completed trial, verifies candidate identity and payload hashes, and uses loopback fixtures only.

The candidate-to-Task 2 100-file adaptive median was 16.619 s versus 17.076 s and process CPU was 69.008 s versus 73.133 s (median paired improvements 3.06% and 6.54%, respectively). The 256/512/1024 MiB adaptive medians were 5.178/10.260/21.146 s against 5.242/10.162/20.533 s. Full paired values, CPU user/kernel split, resource counters, dynamic traces, and acceptance statuses are recorded in the session JSON/JSONL/CSV and printable HTML report. These are synthetic local loopback measurements, not Internet performance predictions; process I/O counters are logical, not physical disk activity.
# Task 4 accepted-baseline follow-up (2027-01-01)

The persistent Task 4 session added a second, 15-pair confirmation for the
accepted Task 2/3 executable versus the Task 4 candidate on adaptive 5 MiB
downloads. Across both compatible fixture-v6 sessions (30 pairs), median
paired improvement was -7.90% (Task 4 slower), with 10 wins and 20 losses.
The published-file completion metric showed the same direction. This fails
the 5% small-file regression objective for this accepted-baseline comparison.
The Task 2 baseline comparisons remain within the objective. No production
correction has yet been justified by the collected phase timings: transfer
time differed by only a few milliseconds while verification and Windows
publication timing varied substantially. The acceptance runner therefore
fails closed; this result is not represented as a pass or as an environmental
excuse. Raw evidence is in `artifacts/benchmarks/runs/task4-acceptance/20270101T162202Z-4600e639/`.

# Consolidated Milestone 4B follow-up (2027-01-01)

Session `artifacts/benchmarks/runs/milestone4b/20270101T194602Z-72010589/` used the preserved Task 4 executable (SHA-256 `cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759`, 6,488,576 bytes). The persistent acceptance result is fail-closed: 109 PASS, 2 FAIL, 1 INCONCLUSIVE among 112 mandatory assertions, exit code 1. The outstanding failures are the accepted-baseline adaptive 5 MiB performance requirement A26.02 and its consolidated counterpart B4B-05.02; dependent aggregate gate A43.01 is INCONCLUSIVE. No root cause for the single-file timing regression was established, so no speculative production change was made.

A separate diagnostic batch profile compared the exact accepted Task 2/3 and Task 4 executables on 20 files of 5 MiB per trial, with 15 counterbalanced pairs, two warm-ups, and fixture v6. Baseline and candidate medians were 4.0413861 s and 4.0941679 s; median paired improvement was -0.7735566% (7 wins, 8 losses; range -25.1179% to +11.5357%). All 600 output hashes matched. This batch result is diagnostic only and does not replace or pass the single-file A26.02 requirement. Its paired CPU result was highly variable and is not treated as a CPU acceptance pass.

The final serialized offline regression run passed formatting, strict Clippy, Debug and Release workspace tests, Release build, and 66 Python tests. An earlier parallel Rust run exposed a storage-pressure test failure under concurrent local filesystem load; it is retained in the session log, the runner was changed to serialize Rust test cases, and the final serialized run passed. The session also records a two-job pressure-time interruption/reopen check with final hashes, plus permit-generation cleanup coverage. No production source changed in this consolidated follow-up.

Reproduce/report with `python -I tools/bench/acceptance.py status 20270101T194602Z-72010589` and `python -I tools/bench/acceptance.py report 20270101T194602Z-72010589`. These measurements are local loopback and logical process-I/O observations; they do not represent public-network performance or physical disk activity.

# Final offline Milestone 4 session (2027-01-02)

The consolidated fail-closed offline session is `artifacts/benchmarks/runs/milestone4-offline/20270101T232546Z-04d7d789/`. The exact preserved production Release candidate is 6,488,576 bytes, SHA-256 `057eda73a74ee82f6107469bd75f6a9dad25211a3246efd022274914130bffff`.

On the 15-pair final 5 MiB comparison, baseline median was 242.602 ms and candidate median was 234.044 ms. Median paired improvement was 2.087% (9 wins, 6 losses); the deterministic bootstrap 95% interval was −5.680% to +10.316%. Since the lower bound crosses the −5% regression threshold, A26.02/B4B-05.02 remain inconclusive. The historical 30-pair 7.90% regression is preserved and is not replaced by this confirmation.

All six 32 MiB adaptive process-stop samples recovered to the expected SHA-256. Retransmission was 0.9766%, 3.3203%, 3.3203%, 4.6875%, 2.7344% and 4.6875% at 10%, 25%, 50%, 70%, 90% and 95% interruption. Five samples miss the existing below-1% objective. A smaller checkpoint experiment reduced retransmission but made the selected 32 MiB adaptive profile approximately 4.7–10.4 times slower, so it was not adopted. The production correction only generalized missing-range reconstruction to observed verified intervals; default checkpoint size remains 1 MiB.

The final run imported 18 AllLocal cases, 112 Rust tests per profile, 72 Python tests, 3 JavaScript model tests and 26 video fixture assertions. The complete current Python suite passed under the elevated local token required by the private staging ACL. Only three PowerShell public-wrapper tests were run against loopback. The 33-case budget matrix, 20-state upgrade matrix, larger recovery matrix and 30-minute same-process stability session remain incomplete. The session therefore exits 1 and does not claim Milestone 4 closure.

The compact review export is `artifacts/benchmarks/runs/milestone4-offline/20270101T232546Z-04d7d789/Vezru-Milestone4-Offline-Review.zip`. Archive members use relative paths and have an internal SHA-256 inventory. The isolated package measured 12,860,404 bytes across 19 files. No public Internet, live profile/registration, actual installation, or IDM measurements were performed.

# Consolidated offline final session update (2027-01-02)

Session `20270102T005145Z-568cee7b` records 16 PASS, 3 FAIL, 13
INCONCLUSIVE and one owner-deferred live item; exit code 1. Candidate SHA-256
is `057eda73a74ee82f6107469bd75f6a9dad25211a3246efd022274914130bffff`.
The single-file 5 MiB objective remains inconclusive: the historical accepted
Task 2/3 comparison is still 30 pairs at 7.90% regression; A/A variance was
wide; the new 15-pair comparison isolates the pre-change Task 4 candidate
from the final candidate and cannot replace the required baseline.

Recovery retransmission was measured per interruption point. The 32 MiB
10/25/50/70/90/95% cases were 0.9766/3.3203/3.3203/4.6875/2.7344/4.6875%.
Larger exact-candidate cases were 128 MiB at 10%: 0.6836%; 128 MiB at 90%:
0.2441%; 256 MiB at 50%: 1.2451%; and 512 MiB at 90%: 0.3906%. Every
recovered output passed independent SHA-256. Two larger and five 32 MiB
points miss the below-1% target. Reducing checkpoint size was rejected after
measured 32 MiB adaptive runtime increased by approximately 4.7–10.4 times.
The production correction only generalized recovery gap reconstruction to
verified stored intervals; checkpoint size and durability ordering remain
unchanged.

Resident validation kept one isolated native-host test fixture alive for
1,801 seconds. It recorded 179 samples and 29 independently verified local
1 MiB transfers. Its protocol does not expose active worker, permit or
pending-payload counts. The recovery harness gate timeout was extended to
180 seconds for deliberately throttled 512 MiB fixtures; this is test-only.
All 76 Python tests pass. The suite includes only local tests for public
benchmark wrapper validation; it does not exercise a public endpoint or a
shared persistent multi-worker budget. The complete 33-case budget matrix,
finalization interruption matrix, full upgrade matrix and native Chrome/IDM
comparison remain incomplete or unexecuted. No public network use occurred.

The consolidated command is `python -I tools/bench/acceptance.py status
20270102T005145Z-568cee7b`; the report is generated with the corresponding
`report` subcommand. The compact archive is
`artifacts/benchmarks/runs/milestone4-offline/20270102T005145Z-568cee7b/Vezru-Milestone4-Offline-Review.zip`.


The compact review archive includes raw larger-file recovery results, the final 76-test Python log and a deterministic ZIP inventory. SHA-256: c2f4846aa1c39897cfda1c06088bb63901cb06693602403f613baaab1bf164e1. Repeated exports with unchanged inputs produced the same digest.

## Milestone 4 final-candidate continuation (2027-01-02)

Session `20270102T085639Z-9a6e4271` freezes Release candidate SHA-256 `d4d7987cbe173df804cc75d6d31708cbc9dab7a90cceb345d4f04832796aee17`. It includes a storage reservation collision guard: a second live reservation with the same job ID is rejected rather than replacing the first lease. The new engine regression test passed. Formatting, strict offline Clippy, Debug and Release workspace tests passed (113 each); Python tests passed (76 before the final acceptance-consistency test, then the affected acceptance module passed 42); the budget wrapper loopback tests passed 4/4 against the final executable; the Chrome video detector passed 26 assertions. No public Internet or live installation was used.

The mandatory accepted Task 2/3 baseline 5 MiB comparison used its verified `b1a558…66c8` executable and the exact frozen candidate for 30 counterbalanced adaptive pairs. Median times were 227.283 ms / 219.395 ms, with a 3.373% paired median improvement, 17 wins and 13 losses. Bootstrap 95% interval for paired improvement was −3.63% to +7.65%; therefore the 5% non-inferiority bound is met by this profile, while a 5% improvement is not established. Median paired phase deltas (candidate minus baseline) were transfer +0.5 ms (95% interval −8 to +6), verification −5 ms (−12.5 to +4.5), and publication 0 ms (−1 to +1). Raw per-sample timings, integrity hashes, CPU and resource counters are retained in `20270102-recovery-policy/5m-final-candidate-30pair/`.

Against Task 2 fingerprint `1973843f…e442aab`, the 100 × 1 MiB profile completed 10 counterbalanced pairs. Candidate/baseline median wall time was 12.449/12.800 s (1.94% paired improvement); process CPU was 26.625/28.750 s (5.89% paired improvement). The process CPU paired distribution is wide (−26.97% to +17.42%); this is a measured profile, not a universal performance claim. Raw results are under `20270102-recovery-policy/cpu-100x1m-final/`.

The isolated 0.4.0 to final 0.4.1 rehearsal passed preservation of one completed file and one queued record, reopening after upgrade, restoring the disposable pre-upgrade snapshot, and re-upgrading. It exercised one synthetic state only; U02–U20 remain individually outstanding. The B01–B33 matrix remains incomplete: only wrapper input/exact/oversize/redaction loopback evidence is available, and shared aggregate budget exhaustion, redirect/retry/fallback/resume cases need separate matrix execution. Deterministic finalization barriers, competitor test doubles/native Chrome comparison, package integration on the new binary, and exact-candidate resident stability remain unexecuted. The earlier 30-minute resident run is retained as historical evidence but is not promoted to exact-candidate evidence after the reservation change.

The consolidated result remains fail-closed and Milestone 4 is not formally accepted. Live Chrome registration/profile checks and IDM results remain owner-controlled; no live work or Milestone 5 work was performed.


