# Vezru | Milestone 4 • Faster downloads with verified results

## Assignment for Codex in VS Code

Work in the existing Windows Vezru repository. **Clean the workspace first.** Verify that the existing product still works. Then implement Milestone 4, measure the results and make a release recommendation. Execute the work in order in this session. If I explicitly request “cleanup only”, stop after Phase 0.

Keep the original master prompt `Vezru-Codex.md` unchanged. Its Milestone 4 section and reliability requirements apply. This is the current assignment. Ignore the master's historical “implement milestone 1 now” instruction. The shipping UI is the Chrome toolbar popup and one compact Mini manager. Preserve the accepted 0.3.4 behavior, including automatic detection, direct-file review, informational controls for unsupported streams and no manual scan controls. Do not restore the full manager.

Priorities in order are correct files, recovery, responsiveness, low memory and disk use, then speed. Keep this work applicable to all supported direct HTTP(S) downloads. Leave media extraction, stream assembly, playlists, external media tools and independent background operation for later milestones.

## Phase 0 • Clean up before touching the engine

### 0.1 Establish what belongs to this project

1. Identify the actual Git root and Cargo workspace. Read applicable AGENTS.md files, the master prompt, README, current status and build/test scripts. Inspect Git status, tracked, staged, untracked and ignored files. If Git is unavailable, use the verified project root and be conservative about ownership. Do not clean a parent Downloads folder, sibling projects or the entire VS Code workspace.
2. Record the current revision if available, changes already present, release path, installed package layout and checks actually available. Record a baseline for tests or packaging that depend on old inputs before moving them. Keep the record outside the source tree. The previous report of 40 Rust tests, 3 JS model tests and 26 detector assertions is historical evidence, not a substitute for a current run.
3. Identify the master by content and location, preserving its canonical file and any distinct revisions. If its identity is unclear, protect all candidates. Do not treat old milestone prompts as active instructions. Never sweep by file extension or by age.

### 0.2 Decide file by file

| Item | Action |
| --- | --- |
| Master prompt and this current brief | Keep one authoritative copy of each accessible in the project. Leave the original master in place. |
| Completed milestone handoffs, superseded prompts, pasted audits, duplicate design bundles, old mockups and one-off captures | Archive verified obsolete copies outside the repository. Examples may include Vezru-Plan, Vezru-Milestone-3, Vezru-3.1.2 and Vezru-3.1.3. Inspect contents and references first. |
| `reference_state.json`, `reference-state.json` and variants | Search tracked and untracked code, scripts, test runners, screenshot tools, packaging, CI and docs. Check dynamic paths and directory globs. If unused, archive. If used, retain a canonical test-only fixture in the appropriate test folder, update consumers and rerun them. Check that the production package excludes fixtures. Compare contents before consolidating copies. |
| Historical implementation notes | Carry still-needed behavior, safety rules and open acceptance checks into existing maintained docs before archiving redundant notes. Keep unique technical documentation. |
| Old logs, scratch output and generated reports | Archive only clearly identified project-owned leftovers. Keep useful regression baselines, golden images and non-reproducible evidence. |
| Active project and user data | Protect all source, Cargo files and lockfiles, tests, CI, scripts, icons and brand sources, licenses, setup and recovery docs, AGENTS.md, README, current status, Git metadata, useful editor configuration and any user work. |

The previous unpacked extension path was `artifacts\milestone3\package\extension`. Verify it against the real build script. The word “milestone3” is not evidence of obsolescence. Preserve the loaded path, extension identity, registered native-host executable and registration files. Keep the whole live package intact during cleanup. Leave queue databases, staging, downloads, credentials, signing material, registry and live Chrome profiles untouched. Never use broad deletion commands, Git clean/reset, Cargo clean or a blanket removal of docs, artifacts, JSON or Markdown.

### 0.3 Perform a reversible cleanup

- Show a short candidate list and rationale, then act on unambiguous old project materials. Preserve staged, modified, unknown and unrelated work. Include clearly obsolete untracked handoff files. Do not follow symlinks, junctions or reparse points during cleanup.
- Use one uniquely named, local sibling archive outside the repository, such as `Vezru-Archive/pre-M4-<timestamp>/`. Preserve relative paths. If that location is unsuitable, use a private local directory outside the repo and managed downloads. Never overwrite an archive. Do not upload anything.
- Save a manifest in that archive with original path, archived path, size, SHA-256, Git status and reason. Copy, verify the archived hash and recheck the unchanged source before removing that exact original. Ensure recovery of tracked and untracked files. Keep a short restore command or tested instructions with the manifest. On a mismatch or locked file, leave the original alone and report it. Do not move sensitive data into the archive.
- Repair affected links, script paths and documented entry points. Keep narrowly scoped ignore rules for repeatable local output only. Avoid adding a permanent cleanup script, new milestone report, backup tree or screenshots to the repo. Do not stage, commit, push or rewrite history.

### 0.4 Verify the cleanup before proceeding

Recheck Git status, review the diff and search for broken references. Verify the master is unchanged and the archive can be read. Verify a restore to a temporary directory against the recorded hashes. Rerun the affected Rust, extension, fixture and packaging checks in isolation. Use an alternate output directory or a disposable checkout containing the actual working changes when a build would overwrite live files. Confirm the existing user-facing build path remains valid.

Give a brief cleanup summary with the archive path, file count, bytes moved, preserved exceptions, fixture decision, restore instructions and validation results. Fix any regression caused by cleanup or restore the affected originals before proceeding. Keep ambiguous files and continue if they do not block validation. If the project root cannot be established or the cleaned baseline cannot be validated, explain the exact blocker before changing the transfer engine.

## Phase 4.1 • Measure the existing engine first

Use the current serial transfer path as the control. Trace the existing scheduler, HTTP client, block hashes, checkpoint ordering, queue ownership, file publication and Chrome progress messages. Identify the cost of requests, useful transfer, verification and final saving separately. Reuse the existing benchmark and fixture infrastructure where present.

Build a reproducible release-mode harness before adding acceleration. Use deterministic synthetic files with independently known lengths and SHA-256 values, a repeatable server configuration and isolated queue/destination roots. Keep test-only local networking isolated from production URL policies. Bind test servers locally and limit temporary disk use. Never require personal downloads, metered internet or a public speed-test service. Save pre-change serial measurements and exact settings outside the source tree. Keep a repeatable serial mode in the new build for paired comparisons.

| Scenario | What to establish |
| --- | --- |
| Small file and many small files | Startup cost, queue overhead and whether extra requests were avoided |
| Large file on a fast link | CPU, disk and verification overhead |
| High latency and a per-request rate cap | Whether concurrent ranges improve useful throughput |
| Shared total bandwidth cap | Whether adding requests wastes resources or slows completion |
| No range support, unknown length, weak or missing validator | Safe single-stream behavior |
| Two jobs on the same origin and on different origins | Fair scheduling, limits and responsiveness |
| Disconnect near 70%, process kill, restart and pause/resume | Durable progress reused, duplicate bytes and final integrity |
| Changed file, invalid range, throttling, slow disk and failed saving | Safe fallback, backoff and recovery without corrupt publication |

Pick practical sizes and repeatable rates for the machine. Include a fast smoke mode and a representative full run. Identify sizes, rates, delays, failure points, seeds and cache conditions in results. Do not label smoke runs as benchmark evidence.

## Phase 4.2 • Add safe adaptive range downloading

Implement behind a reversible feature switch, initially disabled by default. Use the same Rust queue and transfer engine for CLI, host and extension. Keep one scheduler owner and the existing simultaneous-job limits. Reuse pooled clients where security policy permits.

1. Begin with one useful transfer. Avoid an extra preflight on every file. Consider splitting only sufficiently large resources with a known total, stable resolved resource identity, strong ETag, identity encoding and demonstrated byte-range support. HEAD or Accept-Ranges alone is insufficient. Preserve the cheap serial path for ineligible cases.
2. Document how the first serial request hands off to disjoint ranges. Prefer a useful bounded first range where justified or a clean handoff at a durable block boundary. Avoid downloading the same tail twice. Count discarded and duplicate bytes honestly. A server ignoring an initial range may still supply a valid complete serial response if it is safe to use from byte zero.
3. Use single byte ranges and a strong If-Range validator for follow-up requests. Require matching 206 status, requested interval, total length, resource identity, consistent validator, representation and exact received byte count before accepting a range. Guard arithmetic and conversions, including the inclusive HTTP end versus internal exclusive end. Reject malformed, unexpectedly encoded, truncated, oversized or multipart responses.
4. Handle ignored ranges, 416, redirects, authorization failure, expired links and a changed object of identical length explicitly. Never append a full response into a partial range. Invalidate affected leases, stop stale writes and revalidate before reuse. Do not mix resources based on matching ETags alone. Apply existing destination, network and redirect policy to every request.
5. Try two concurrent requests when enough work remains. Grow only with repeated evidence of improved **unique useful bytes per second** and an estimated completion-time benefit. Cap at four active transfer requests per origin across all jobs, including initial requests and retries. Respect any stricter existing limit. Count requests separately from transport connections. Share capacity fairly and release it promptly on pause or cancellation.
6. Use a cooldown and measurable decision thresholds to prevent constant switching. Scale down on a plateau, stalls, throttling, memory or disk pressure. Respect Retry-After, shared origin backoff and existing retry budgets. Never evade rate limits. When returning to one worker, preserve safe coverage and finish outstanding holes without redownloading verified blocks where possible.

Use [RFC 9110, If-Range](https://www.rfc-editor.org/rfc/rfc9110.html#section-13.1.5) and [range requests](https://www.rfc-editor.org/rfc/rfc9110.html#section-14) for protocol semantics. Vezru's conservative integrity requirements still apply.

## Phase 4.3 • Preserve recoverability and low resource use

- Lease non-overlapping bounded intervals with job, attempt and generation identity. Reject late callbacks both before writing and before checkpointing. Stop or drain in-flight writes before reassigning offsets or changing representation. Never let a previous attempt overwrite new data.
- Use a bounded writer with explicit offsets into one privately staged payload. Avoid a full-file merge copy. Bound queued bytes, buffers, tasks and outstanding work across all jobs. Keep blocking disk operations away from the UI and asynchronous scheduler. Measure memory at peak concurrency.
- Reuse the current durable block and checkpoint design where possible. Synchronize data before committing corresponding coverage. Store compact versioned interval or block state. Test migration with copies of legacy paused and interrupted jobs. A partial file with holes can have the expected length. Require exact coverage of the entire representation before publication.
- Validate saved blocks as required by the existing recovery rules. Compute final SHA-256 in file order, compare trusted digests when supplied and avoid redundant passes when safe. Do not combine per-block digests as if they were the file digest. Measure verification cost separately. Never skip necessary validation to improve a benchmark.
- Preserve clean destination folders until completion, approved roots, Windows security handling, filesystem limits, collision-safe no-overwrite publication and Retry saving without another payload download. Preserve the distinction between receiving 100% and finishing verification and saving.
- Exercise pause, cancellation, retry, restart, process termination around checkpoints and publication, stale leases, gaps, overlaps, out-of-order completion, partial writes, overflow, corrupted staging, low disk space and drive removal. Verify the resulting bytes independently and prove invalid results cannot be published.

## Phase 4.4 • Keep the interface small

Keep the compact manager and toolbar. No new dashboard, speed gauges, rescan controls or permissions. Add only the performance controls needed by the master prompt.

- Provide a persistent **Save data** option in existing Downloads settings. Limit speculative requests, preserve validated progress and ask before abandoning substantial reusable progress. Define the threshold. If no UI is connected, persist a needs-attention state. Never wait while holding a queue lock.
- Show a short, measured reason in transfer details when relevant, such as “Using one stream because two were no faster.” Show actual duplicate payload bytes when known. Keep unique progress, reused bytes, duplicate bytes and other discarded traffic distinct. Avoid double-counting parallel workers or guessing network causes.
- Keep speed and ETA stable, coalesce updates, preserve keyboard focus and test both themes. Keep the native bridge backward compatible where possible. Provide a developer switch for serial versus adaptive benchmarking without cluttering the normal UI.

## Phase 4.5 • Compare and decide

Run the same scenarios with the original baseline, current serial control and adaptive mode. Rotate or counterbalance mode order. Run at least five measured repetitions per benchmark case per applicable mode and keep all attempts, including failures. Separate warm-ups. Use comparable machine, power, browser, server, disk, cache, antivirus, protocol and fixture conditions. Never disable security tools. Measure a representative real Windows release build where available.

Record request-to-usable-file elapsed time, transfer and finalization time, useful throughput, successful and failed attempts, digest correctness, retries, duplicate and discarded payload bytes, CPU seconds, peak private working set, idle memory, disk reads and writes, request and connection counts where observable, and installed package size. Distinguish unavailable measurements from zero. Separate server costs from the client and Chrome's baseline from incremental extension and host usage.

Report median and spread, raw sample count, failure rate and paired time differences. Compute time saved against serial as `100 × (serial time − adaptive time) / serial time`. Include slower cases. Treat expected rejection of bad responses as a safety result, not a speed win. Avoid tail-latency claims from small samples.

Write a reproducible manual comparison for Chrome, IDM, Vezru serial and Vezru adaptive using identical URLs, versions, machine, destination disk, server conditions and completion criteria. Do not install IDM or change the owner's Chrome profile. Label external competitors unmeasured unless actually tested. Do not claim Vezru is faster without comparable evidence.

**Release decision.** Define acceptable performance and resource regressions before tuning. Retain serial as default if evidence is incomplete, benefits are inconsistent or costs exceed the defined limits. Consider adaptive defaults only for proven workloads. Any corruption, unsafe publication, lost durable progress or broken cancellation blocks promotion. Correct it and rerun affected cases. Document how to disable acceleration and safely resume existing jobs.

## Final checks and handoff

Run the actual project equivalents of the following, plus the JavaScript, detector, packaged Chrome, Mini, recovery and benchmark suites. Test both switch states. Avoid replacing the live installation while testing.

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

Keep the repository tidy. Maintain the existing `docs/status.md` and one `docs/benchmarks.md` for methodology, environment, summary tables, safety evidence, limitations, decision and reproduction commands. Keep raw runs in one dedicated ignored output location. Update existing setup or engine documentation only as required. Avoid separate per-phase handoffs.

Finish with a short plain-English report covering cleanup and restoration, the actual code changes, before/after numbers, failures, tests passed or blocked, any unverified Windows cases, the chosen default and exact PowerShell commands for me to reproduce the results. Explain one Rust concept from the implementation. State whether Milestone 4 is ready for owner acceptance. Stop before Milestone 5.
