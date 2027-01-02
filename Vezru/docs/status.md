# Vezru development status

## Milestone 4 final adaptive controller pass - 0.4.1 candidate

- The Release candidate is 0.4.1 (CLI fingerprint `4111d1b8ae009a07d512f5e09452c689a2ce9f7466d3960f2177fa97204c2c4d`). The pre-refinement 0.4.0 executable remains preserved at `artifacts/benchmarks/baselines/vezru-0.4.0-pre-adaptive-refinement.exe`; no live package or installation was replaced.
- Adaptive now records a measured two-request batch rate and requires four requests to improve on that rate by at least 5%. A harmful four-request result steps down immediately; two consecutive non-beneficial four batches also step down. A four-request experiment is only started with at least eight whole ranges left, allowing two complete observations and time to react. Small files whose first useful range response contains the whole payload use the normal serial writer and verifier without constructing range tasks.
- This is evidence-backed but intentionally limited control logic, not a global bandwidth scheduler. The queue still lacks cross-origin shared-bandwidth coordination, direct storage-pressure feedback and adaptive request-startup cost estimates. A same-origin shared-cap case still observed four requests across two jobs with effectively unchanged total time, so Automatic promotion is blocked.
- Release `Adaptive` suite `20261230T204447Z-1ba73d1d` passed 11 cases. Its 78 measured transfer samples plus 18 warm-ups all had independent hashes. Five-pair medians: 64 MiB uncapped serial 0.825 s vs adaptive 0.750 s (9.1% median-of-pairs saved; individual range -5.0% to +26.9%, not stable enough for a 15% claim); high-latency/per-response cap 4.352 vs 2.683 s (38.3%); 64 MiB per-response plus shared cap 25.868 vs 13.291 s (48.6%; adaptive max 2 requests); shared cap improving mid-transfer 8.383 vs 5.220 s (37.9%; max 4); same-origin competing jobs 4.230 vs 4.179 s (0.4%; max 4); decreasing per-response capacity 13.321 vs 7.381 s (44.9%; max 2). Three-pair validator/ignored-range/unknown-length fallback cases also passed. These are loopback results, not WAN claims.
- The earlier 0.4.1 candidate suite `20261230T201927Z-cb71949d` exposed a 64 MiB shared-cap case reaching four streams at 13.185 s. The refined candidate kept that workload at two streams and completed in 13.291 s, a 0.8% slowdown in that cross-session comparison while halving the observed request peak. This supports the conservative gate but is not a paired same-run comparison.
- Final AllLocal session `20261230T210042Z-faaafa9f` passed 17/17 cases. It covered 52 Rust tests, 3 JavaScript tests, 26 detector assertions, 3 report-generator tests, synthetic quick transfers, six adaptive process-stop recovery points with matching final SHA-256, cancellation/discard, a separately packaged 0.4.1 extension (19 files; 12,390,162 bytes), disposable Chrome smoke, and isolated native-host integration. The earlier AllLocal attempt had a transient Cargo failure and a PowerShell stderr false-negative; both failed attempts remain in their own sessions.
- Large-file session `20261230T210304Z-c3c3db67` passed five serial/adaptive pairs each at 512 MiB and 1 GiB. 512 MiB median-of-pairs time saved 14.55% (individual pair range -33.53% to +29.77%); the raw serial/adaptive medians (6.262/8.280 s) obscure that variability. 1 GiB saved 11.96% by paired median (24.598/21.656 s medians; pair range +10.61% to +18.61%). Sampled peak working sets were about 22.6/22.4 MiB at 512 MiB and 23.4/23.8 MiB at 1 GiB. Logical read amplification stayed about 1.00006x and 1.00004x respectively; write amplification was about 1.04x. Cached loopback, process counters, and uncontrolled security/background activity limit interpretation. Adaptive had one strongly slower 512 MiB pair, so this is not stable evidence for default promotion.
- The benchmark PowerShell CSV exporter had serialized each ordered sample dictionary as collection metadata (`Count`, `Keys`, etc.). `Write-Session` now converts each sample to a `PSCustomObject` before export; the candidate run's `samples.csv` has proper named columns and all 96 rows. Python report tests pass. Historical affected CSV files were preserved; their `summary.json` and `samples.jsonl` remain the source records.
- Workspace validation after the current engine edits: formatting passed, strict Clippy passed, 52 Rust tests passed, release workspace build passed, and deterministic small-file and controller tests passed. Candidate packaging, JavaScript suites, disposable Chrome checks and isolated native-host integration passed in the final AllLocal run. The normal Save data preference remains enabled by default; no automatic-mode default was promoted. Decision: retain the conservative default (Outcome C) pending broader scheduler, recovery, integrated Chrome/host and real Internet evidence. No Milestone 5 work began.

## Milestone 4.6 - final performance and reliability pass

- Current package: **0.4.0**, built at `artifacts/milestone4.6/package/` (19 files, 12,389,650 bytes; CLI 6,263,296 bytes; native host 5,965,312 bytes). The preserved M3 package remains at `artifacts/milestone3/package/extension/` at version 0.3.4. No live Chrome profile, registry registration, production queue, download folder, or M3 package was changed.
- The adaptive NTFS path no longer reads the staged file once before Windows Attachment Services and then again afterward. The post-policy pass now verifies the durable 1 MiB block hashes and computes the ordered whole-file SHA-256 together. The non-NTFS conservative pre-publication digest remains because rename recovery has different crash evidence. On the 64 MiB adaptive benchmark, process reads fell from 128.02 MiB to 64.02 MiB; the 512 MiB case fell from 1,024.03 MiB to 512.03 MiB. These are process counters, not physical-disk reads. Completion timing was noisy across builds and is not attributed to this change.
- Adaptive control now rechecks after a three-batch serial cooldown, refreshes its serial rate estimate, and uses a two-range probe before increasing to four. A failed four-range comparison steps down to two. Existing range validation, strong representation identity and the per-origin ceiling remain. Five paired 32 MiB loopback trials after the change saved 38.9% in the 150 ms/8 MiB/s-per-response fixture and 76.7% in a synthetic per-response rate-change fixture. In five paired 128 MiB trials where a shared cap rose from 8 to 32 MiB/s after one second, adaptive saved 38.0%; its observed peak of four concurrent requests confirms that it backed off under the shared bottleneck and later re-probed. Save data remains enabled by default and forces one stream; turning it off selects adaptive mode through the native host. This is opt-in acceleration, not a universal default.
- Final Rust validation: formatting passed, strict Clippy passed, all **48 workspace tests** passed, and the release workspace build passed. The package was built after the final Rust change. JavaScript model tests passed (3); browser video detector tests passed (26 assertions, 100-player setup 84.9 ms); packaged Chrome smoke passed in a disposable profile; Mini rendered Transfers, one-transfer details, Folders and Settings in both themes at 460Ã—320 and all three size settings. Native-host integration passed with isolated loopback fixtures for origin isolation, framing/owner lock, direct submission, 70% process interruption and recovery, actual adaptive request submission, pagination, duplicate prevention, and independent final hashes.
- Adaptive process-stop recovery: 8 of 8 32 MiB loopback trials passed independent SHA-256 after stops near network progress of 10%, 50%, 70%, and 95%. Durable progress was recorded separately (2, 16, 22, and 30 MiB respectively). Retransferred payload was 1.31 MiB, 0.125 MiB, 0.5 MiB, and 0.5 MiB per trial at those points. The small 10% fixture exceeded the proposed <1% retransmission target. Process termination is not a power-loss test.
- The first packaged extension smoke attempt hit a transient timeout opening Mini after a trusted direct-video click; an immediate rerun passed, including the click-to-review handoff. The first Mini-render attempt used the renderer's preserved-M3 default path; it was rerun against the explicit 0.4.0 package and passed. Initial adaptive recovery-harness attempts either polled SQLite too aggressively or targeted a 95% durable point that the block checkpoint granularity could only report at completion; the final gated harness avoids concurrent DB polling and reports received and durable progress separately. Final 8/8 matrix passed.
- Idle isolated native host measured 8.06 MiB working set and 1.91 MiB private commit across a 5-second idle interval, with 0.0 seconds added CPU at the Windows process-counter resolution. Chrome incremental memory, physical disk activity, 1 GiB/5 GiB workloads, real Internet results, IDM/Chrome comparisons, storage hardware diversity, and live owner installation remain unmeasured.
- `tools/windows/vezru.ps1 -Action Register` preserves the existing extension ID, queue/staging/destination paths, custom folders and approved category overrides unless explicitly changed. It refuses a mismatched extension ID. The owner must keep the existing unpacked extension directory path to preserve its Chrome ID, back it up, copy the new package into that same path, review `-Action Register -WhatIf`, then register with the same ID. No registration was performed here. README includes the reversible owner workflow; the rollback is the saved folder backup and previous native host package/config.
- The release is **engineering-validated but not fully accepted**. The adaptive strategy remains opt-in until real WAN, changing-capacity, interruption and Chrome-host owner checks are complete. No M5 work started. Full measurements and exact reproduction commands are in [benchmarks.md](benchmarks.md).

## Milestone 3.1.3 final corrective pass - extension 0.3.4

- Confirmed root cause of the missing YouTube floating control: `video.js` classified the visible player as a browser stream and made an overlay record, but `place()` hid every record whose media kind was not `direct`. The packaged detector therefore could report the correct title and stream type to the popup while withholding its overlay. Version 0.3.4 decouples visible-player overlay rendering from direct-download eligibility.
- Direct videos show the download arrow and retain the existing revalidation/New download confirmation flow. Blob and streaming players show an informational control; activation explains that the source is not yet supported and never submits the blob or page URL to the Rust queue. Styles stay isolated in the closed shadow root.
- Removed the popupâ€™s More/Rescan menu, Retry detection and Try again controls, along with the `rescanVideos` worker command and `vezruRescan` message. Automatic detection, SPA/player lifecycle updates and internal worker-restart recovery remain.
- Packaged Chrome smoke tests pass with temporary profile and local fixtures: direct and browser-stream overlays, 32px rendered dimensions and hit testing, safe stream interaction, dynamic insertion, replacement/removal, SPA route, hidden preference, detection disable/re-enable, excluded site, worker restart recovery, popup with host offline, direct New download review and Mini navigation. Detector fixture tests pass 26 assertions. Screenshot links: [direct overlay](../artifacts/milestone3.1.3/packaged-video-overlay.png), [stream overlay](../artifacts/milestone3.1.3/packaged-video-stream.png), [stream interaction](../artifacts/milestone3.1.3/packaged-video-stream-interaction.png), [cleaned popup](../artifacts/milestone3.1.3/packaged-popup-video-dark.png).
- One 0.3.4 isolated live run loaded a public YouTube watch player (`readyState` 4, `blob:` source) and reported one overlay plus an unsupported stream row in the popup. A later attempt to capture detailed live geometry stalled during site loading. Live detection/overlay creation was observed once; detailed live hit-testing and a YouTube screenshot remain unverified. The owner should reload `artifacts\milestone3\package\extension` and confirm the control in their current Chrome session.

## Milestone 4 Phase 0 - workspace cleanup

- Verified the Git root (`Vezru-Starter`), current branch/revision, dirty/untracked/ignored state, Cargo workspace, build script and installed package path. The working tree already contained uncommitted source, lockfile, README and documentation edits; none were staged. Preserved those changes, `Vezru-Codex.md`, `Vezru-Milestone-4.md`, current docs, all source/tests, the `artifacts/milestone3/package` installation and historical benchmark/capture evidence.
- Archived 14 superseded prompt, handoff, old UI reference and legacy full-manager visual-runner files, totaling 4,267,000 bytes, to `C:\Users\HP\Downloads\Vezru-Archive\pre-M4-20261230-143500`. `manifest.json` records exact original and archive paths, size, SHA-256, Git status and reason. All archive copies passed a restore-to-temp hash check. Restore by copying an item under `files\Vezru\` to the matching original project path; the manifest has each mapping. No staging or commit was done.
- Consolidated the active visual fixture at `tools/visual/fixtures/reference-state.json`; the model and Mini runners use the canonical path. The old full-manager renderer was archived after its obsolete route and 720px layout assertions conflicted with the Mini-only product. Current Mini and packaged-popup suites are retained. The production package copies only explicitly listed extension assets and excludes the fixture.
- Post-cleanup checks passed: formatting, strict Clippy, 40 Rust tests, 3 model tests, 26 detector assertions, responsive popup/Mini renders, release workspace build and packaged smoke. A disposable rebuild produced version 0.3.4 and excluded the visual fixture; its Chrome smoke and Mini render passed. The latest synthetic 100-player detector setup emitted 100 candidates in 126.6 ms; this is setup timing, not transfer performance. Master and Milestone 4 brief hashes still match the preflight record.
- The legacy renderer exposed a pre-existing Mini width issue when a test viewport was forced to 360px although the Mini CSS width is 440px. The 460x320 production-style Mini renderer passes. Revisit the narrow-window case in Phase 4.4; no transfer engine files were changed during cleanup.

## Milestone 4 - adaptive ranges, integrity, and measured release choice

- Phase 4.1 captured five-run release serial controls before engine changes. The original 64 MiB median was 1.304 s (49.08 MiB/s), with a 22.48 MiB median peak working set. Controls covered eight small jobs, response latency and rate caps, a shared cap, weak ETags and unknown lengths. Every file matched an independent SHA-256.
- Phase 4.2 adds opt-in byte ranges to the existing queue owner. It uses an initial bounded range rather than HEAD, verifies exact `206` bounds and total, a strong ETag, resolved URL identity and identity encoding, and limits active requests to four per origin across jobs. The user-facing engine remains serial by default; CLI `--transfer-mode adaptive` enables the experiment, while extension `Save data` selects one stream.
- Phase 4.3 writes disjoint intervals into one private staged payload and records each synchronized 1 MiB block. Recovery validates those block hashes and reuses verified islands around a gap. A test interrupts a 40 MiB range transfer, closes and reopens the queue, resumes in Save data mode, and independently checks the final digest. A weak-validator test proves the 8 MiB fully received probe is counted as discarded when a second full request is required. Source-replacement requests never send the old URL's `If-Range` validator.
- Phase 4.4 exposes persistent `Save data` in Mini Settings, passes it through the existing native bridge, and displays known discarded probe bytes in transfer details. Serial/adaptive selection remains a CLI developer switch, not an extra extension control. Progress continues to distinguish durable, recovered and newly received bytes.
- Phase 4.5 used the release CLI, deterministic loopback bodies and independent SHA-256 on every sample. Five paired runs show 9.6% median time saved for one uncapped 64 MiB file, 35.6% for a 32 MiB file with 150 ms response latency and an 8 MiB/s per-response cap, and 1.2% for two files under one shared 16 MiB/s cap. Two jobs split across two origins showed 34.6% median time saved under the same per-response latency/rate fixture. The high-latency gains are repeatable in these fixtures; the uncapped gain is modest and the shared-cap case is a tie. Serial stays the default.
- Adaptive mode served exactly the fixture payload in the primary comparisons. The weak-ETag case served 1.5Ã— payload (one 8 MiB probe plus the used 16 MiB response); the engine now reports the fully received discarded 8 MiB. Range-ignore and unknown-length fixtures each used one request and exactly one payload. Full ordered hashing adds about one payload of process reads for out-of-order ranges; this remains an explicit cost. No physical disk counter, WAN result, or IDM comparison is claimed.
- Final validation: formatting, strict Clippy, 46 Rust tests, three JS model tests, 26 browser detector assertions, packaged extension smoke, and both-theme Mini renders passed. The tested Chrome package was rebuilt by `tools/windows/vezru.ps1 -Action Build` in a disposable project copy; it did not overwrite the owner's working package. The exact release package is retained at `artifacts/milestone4-validation/package`; it has 19 files / 12,370,167 bytes, including the 6,248,960-byte CLI executable. The package smoke covered automatic registration, direct and browser-managed media, extension worker restart, disabled detection/button preferences, an offline host, New download review, and Mini routing. The renderer covered transfers, single-download details, Folders and Settings, all three interface sizes, and both themes.
- Visual evidence is retained at ignored `artifacts/milestone4-validation/screenshots/`: [Mini transfers dark](../artifacts/milestone4-validation/screenshots/mini-transfers-dark.png), [Mini transfers light](../artifacts/milestone4-validation/screenshots/mini-transfers-light.png), [Mini settings dark](../artifacts/milestone4-validation/screenshots/mini-settings-dark.png), [Mini settings light](../artifacts/milestone4-validation/screenshots/mini-settings-light.png), [discarded payload detail](../artifacts/milestone4-validation/screenshots/mini-single-dark.png), [packaged popup](../artifacts/milestone4-validation/screenshots/packaged-popup-dark.png), and [packaged video control](../artifacts/milestone4-validation/screenshots/packaged-video-overlay.png).
- Release acceptance still needs the owner to reload the unpacked package and exercise Save data with the installed native host. Public internet behavior, real exFAT/FAT32 and removable-drive interruption remain outside this loopback evidence. Adaptive forced process termination was not run separately; adaptive disconnect, durable interval recovery after queue reopen, and serial forced-stop recovery were tested. No M5 work started.
- Raw benchmark and recovery samples are retained in ignored `artifacts/milestone4-validation/`. Full environment, spreads and reproduction commands are in [benchmarks.md](benchmarks.md).

## Milestone 3.1.3 - one compact manager and detector recovery

- At the initial 3.1.3 manager migration, the package was version 0.3.3. The subsequent corrective pass above updates it to 0.3.4. Mini is the only manager UI and remains a movable, resizable popup window with its saved bounds and 460x320 default. Transfers, single-job details, Library, Folders, Settings, search, queue controls, retry and recovery actions, approved folder operations, themes, size preferences and diagnostics are routed into that window. The toolbar popup retains page actions and one **Open manager** entry.
- The old `manager.html` is a compatibility redirect. It asks the worker to open or focus Mini and only closes its own tab after the request. The duplicate `mini.js` UI was removed; `mini.html` uses the shared `ui.js` and worker bridge. Stored legacy manager preferences are left alone and are no longer consulted for routing.
- Packaged Chrome testing exposed two port-startup failures: the worker attempted to connect to the native host before attaching its view command listener, and a stale assignment to undeclared `managerTab` threw for popup-window pages. The worker now attaches the listener first, handles synchronous host startup failure as an offline state, and no longer writes the unused tab variable. The test with no registered host now opens a clicked direct video into the existing New download review, preserving explicit confirmation.
- Video detector probes now replay current visible candidates after a worker restart, so the worker can reconstruct candidate state from existing page detectors. Reinjecting the packaged detector leaves exactly one overlay. The generic unavailable-page state no longer exists in the popup; access, disabled, excluded, starting, and no-response conditions have separate outcomes.
- Validation: formatting and strict Clippy pass; all 40 workspace tests pass after rerunning the Windows subprocess integration suite outside the filesystem sandbox; release package build passes. Disposable Chrome tests pass against the built package for automatic script registration, one overlay, idempotent reinjection, candidate recovery after forced service-worker termination, a direct-video popup result with the native host offline (and no unavailable/connection-error detector status), explicit New download handoff, one popup manager action, legacy settings redirect, and both-theme 460x320 Mini queue/single/Folders/Settings layouts. The Mini renderer checks compact, standard and large size preferences. The video suite passes 26 assertions; its deterministic 100-player fixture produced 100 unique candidates in 92.3 ms in headless Chrome.
- Screenshots: [Mini queue dark](../artifacts/milestone3.1.3/mini-transfers-dark.png), [Mini queue light](../artifacts/milestone3.1.3/mini-transfers-light.png), [single transfer dark](../artifacts/milestone3.1.3/mini-single-dark.png), [Folders light](../artifacts/milestone3.1.3/mini-folders-light.png), [Settings dark](../artifacts/milestone3.1.3/mini-settings-dark.png), [Settings light](../artifacts/milestone3.1.3/mini-settings-light.png), [packaged overlay](../artifacts/milestone3.1.3/packaged-video-overlay.png), [detected-video popup](../artifacts/milestone3.1.3/packaged-popup-video-dark.png), [manager popup](../artifacts/milestone3.1.3/packaged-popup-dark.png), and [packaged New download review](../artifacts/milestone3.1.3/packaged-new-download-dark.png). `reference-state.json` is used only by the deterministic visual harness, never loaded by the production package.
- The final 0.3.3 isolated YouTube test was attempted, but YouTube did not finish loading in Chrome within 45 seconds, so this run could not validate live Home/watch/Shorts behavior. An earlier 0.3.2 package run loaded public YouTube watch pages with permission granted and found visible `blob:` playback; the popup reported a browser stream as unsupported, while hidden Home preloads were ignored. That earlier result is useful diagnosis, not proof for 0.3.3. The exact screenshotâ€™s page path and installed version were unavailable, so its historical root cause cannot be conclusively attributed. The actionable reproduced causes were the missing reply during synchronous native-host startup failure and the undeclared Mini `managerTab` exception, both fixed and regression-tested in 0.3.3.
- Owner checks remain for a real registered native host, ordinary toolbar popup interaction, Chrome site access on their own YouTube account/session, Windows scaling and saved-window positioning. No real profile, registry or personal downloads were changed.

## Milestone 3.1.2 - automatic detection and compact settings

- The previously packaged rescan command returned `videoEnabled is not defined`. It destructured `videoSites` from storage but read undeclared `videoEnabled`; the worker returned the exception as a generic Disconnected reply. The old package was the same 0.3.1 build as the source. A disposable Chrome reproduction now records that actual reply.
- The current implementation replaces the site allowlist with one HTTP(S) dynamic detector registration and a centralized worker preference policy. Fresh defaults are automatic detection, floating controls and popup list on; explicit legacy `videoEnabled: false` remains off. The toolbar popup captures its target when opened, and restricted extension pages do not show website controls.
- Settings and Folders now use compact segmented controls, switches and approved-folder actions. The host bridge adds ID-only open/change/reset operations; browser UI cannot supply arbitrary filesystem paths. Folder mappings persist to host configuration and affect future downloads only.
- Validation: `cargo fmt --all -- --check`, strict workspace Clippy, 40 workspace tests, and Windows release package build passed. Browser validation ran 26 synthetic detector assertions and a disposable-profile smoke test of the freshly packaged extension, including an eligible active-tab rescan; the render suite checked manager responsiveness and both themes. Real Chrome site-access choices, registered-host picker and actual folder changes remain owner acceptance items.
- Screenshots are in `artifacts/milestone3.1.2/`, including real packaged Settings and Folders pages in both themes, popup views, and visible overlay captures. Folder rows in the packaged captures use isolated synthetic approved-folder records while the native host is intentionally unregistered.

## Milestone 3.1.1 - video detection reliability

- Investigation found the source and previous package copies of `video.js`, `worker.js` and `app.css` matched, so the tested package was not stale. Two implementation faults explained the missing button: approving a site registered a detector only for later navigations and did not inject it into the already-open tab; the control relied on manager CSS that was never loaded into website documents. The in-page button was also inserted into player DOM, where clipping and stacking contexts could hide it.
- Extension version 0.3.1 injects on the active tab after the user's origin-specific grant, registers future matching frames, classifies detected media separately from direct download availability, and uses a closed shadow-root control with fixed viewport positioning. The popup can rescan and explain permissions, pending sources, embedded frames, HLS/DASH, blob streams and unsupported media without a native host connection. The download action still opens the existing New download form and queue.
- Added explicit preferences, a user-triggered embedded-origin grant path, immediate active-script shutdown on permission removal, per-document candidate validation, diagnostics, and progress-safe popup reconciliation after MV3 worker restart. Direct source URLs remain ephemeral and are not logged or stored in candidate diagnostics.
- Final checks: 27 isolated Chromium assertions (run with `node tools/visual/video-detection.test.mjs`), packaged MV3 smoke coverage including trusted overlay selection and popup behavior while the host is disconnected, JS syntax checks, three existing model tests, and release extension packaging. A single synthetic 100-player run delivered all candidates in 99.1 ms. Captures are in `artifacts/milestone3.1.1/`.
- Not verified against a live commercial player, a real Chrome cross-origin permission prompt, every third-party player overlay, DRM, true browser zoom at multiple Windows DPI settings, or standalone video-element fullscreen. The test pages use synthetic URLs and do not fetch media. Manual Chrome acceptance is documented in [video detection and troubleshooting](video-detection.md).

## Milestone 3 progress

- The old V3 reference bundle is preserved in the reversible pre-M4 archive. The canonical test-only JSON now lives under `tools/visual/fixtures`; production packaging excludes it. All three PNGs were inspected before the earlier extension UI implementation. Chrome 159 is available for disposable-profile checks.
- Baseline Windows formatting, strict Clippy, 35 tests and release build passed. The owner's existing NTFS acceptance remains separate from isolated automation.
- The shared queue now supports durable deferred jobs and submission receipts. The packaged MV3 extension uses one native connection and a separate fixture adapter for visual tests.
- Final Windows formatting, strict Clippy, 37 workspace tests, release packaging, native process recovery and the registration dry run passed. Three JavaScript tests and the disposable Chrome package smoke check passed. Six rendered captures are in `artifacts/milestone3`.
- The Chrome-to-registered-host flow, live context-menu transfer and Explorer reveal await owner acceptance. Start with the [isolated setup and handoff](milestone-3.md). No registration or browser profile changes were made.

## Milestone 3.1 progress

- Compact CSS sizing and a synced interface size preference are implemented. The Mini manager shares the existing extension worker and native bridge. Auto-open is opt-in. Per-site optional video permission and direct-video overlay discovery use the existing New download confirmation route.
- The native engine now performs bounded HEAD metadata lookup through its public resolver and validates each redirect. Unknown sizes remain unknown.
- Formatting, strict Clippy, release workspace build, 40 tests, three JavaScript tests and disposable Chrome responsive/render/smoke checks passed. The renderer's compact narrow viewport overflow was fixed.
- The native Windows folder picker now appends durable custom destination IDs without replacing prior approvals. Real dialog acceptance, real-site video permissions, engine-backed Mini transfer actions and Windows scaling/owner acceptance remain unverified. See [Milestone 3.1 notes](milestone-3.1.md).

## Milestone 2 refinement progress

- Pre-refinement source and public documentation checkpoint: `154f966`. Personal development files remain local.
- The owner identified `Vezru-Plan.txt` as the Milestone 2 refinement plan. Its copy is preserved in the reversible pre-M4 archive; it was supplemental to the master prompt and the then-current implementation request.
- Baseline and comparison use deterministic loopback traffic and disposable queues. See [benchmarks.md](benchmarks.md).
- Milestone 2.1 merged the `get` and queue worker paths. Flat commands and `queue ...` aliases use the same owner lock. The workspace passed formatting, strict Clippy and 23 tests, including the CLI parity test. The Windows release build passed.
- Milestone 2.2 put new staging outside the destination, added durable end-of-body evidence and local finalization, and added NTFS legacy migration. Formatting, strict Clippy, 27 tests and Windows release build passed. Tests used disposable NTFS folders with the normal Windows token because the restricted sandbox token cannot access the private staging DACL. FAT-family publication is loopback-only and has no real-media test evidence.
- Milestone 2.3 added opt-in checkpoint batching, timed sync during stalls, graceful stop and a bounded blocking attachment and verification path. Formatting, strict Clippy, 28 tests and the release build passed. Measurements support keeping the 1 MiB durability default. The normal verification path avoids one full-file read while retaining post-policy integrity checks.
- Milestone 2.4 adds an in-process engine owner, structured command acknowledgments and snapshots, replay and generation checks, bounded progress updates, paginated history, and separate public-address and loopback-fixture policies. Final formatting, strict Clippy, **35 Windows tests**, the workspace release build, and the idle-owner example release build passed. Tests cover live pause/reconnect, SQLite and worker write failures, the no-replace handle primitive, shared cooldowns, and a full body interrupted before durable end evidence. Without an independent digest the last case preserves bytes and asks for review. See [engine-interface.md](engine-interface.md) and [benchmarks.md](benchmarks.md).
- Before Chrome integration, complete the [owner acceptance check](resume-demo.md). Real exFAT/FAT32 and removable-drive removal, actual full-disk and power-cut tests, and live internet origin-policy checks remain open. FAT-family publishing is restricted to literal loopback fixtures. Ambiguous final ownership on FAT-family media stays in attention.

## Milestone 2 Â· Windows queue and resume

The Windows CLI keeps the existing `get` command and adds a persistent `queue`. One scheduler owns transfers and SQLite writes. Two jobs can run at once, with one stream per job. SQLite comes from Windows, and link text is protected with current-user DPAPI. The queue clears saved links after completion or cancellation. The destination is tied to an approved directory identity. Publishing records the intended path and Windows file identity before linking the verified staged file into place.

Queue checkpoints pair a synchronized block with its SHA-256. Recovery checks the recorded prefix against the staging file. The engine sends `Range` and `If-Range` only for the recorded resource with a strong ETag. An unsafe range response triggers a clean restart or an attention state. The full file is hashed in order before publishing. Paused and canceled jobs remain stopped across restarts. Running with `--once` exposes each attempt for the fixture. Normal runs use bounded retries and honor host cooldowns.

### Windows verification

| Loopback exercise | Durable at interruption | Reused | Fetched on final attempt | Independent hash |
| --- | ---: | ---: | ---: | --- |
| Stable file, connection closed at 70% | 7,340,032 | 7,340,032 | 3,145,728 | Matched |
| Changed file, same size, new ETag | 7,340,032 | 0 | 10,485,760 | Matched the new file |
| Vezru process force-stopped at 70% | 7,340,032 | 7,340,032 | 3,145,728 | Matched |

The automated suite retains the Milestone 1 tests and adds queue recovery, validator changes, ignored and invalid ranges, corrupt and uncommitted bytes, owner locking, duplicate commands, pause and cancel, simulated storage exhaustion, a missing destination, and publication recovery with a same-content unrelated file. Publication crash boundaries were simulated with durable intents and on-disk files. Real power loss, real disk exhaustion, and internet server behavior remain untested.

Formatting, strict Clippy, all 23 workspace tests and the release build passed with the Windows MSVC toolchain and cached locked dependencies. The release executable used for verification is `$env:TEMP\vezru-milestone2\vezru.exe`.

The [two-terminal PowerShell exercise](resume-demo.md) is ready for the owner's hands-on check. Chrome integration begins after this check.

## Milestone 1 Â· tests, release build and manual download passed

The engine streams to a unique same-volume staging directory with backpressure. It validates framing and known sizes, compares an optional trusted SHA-256, reports progress, and publishes without replacing an existing file. The CLI provides `get`, `--help`, and a loopback fixture. The Windows engine uses Attachment Services on a staged file with the intended name, checks its bytes again after the service returns, and holds directory handles while writing and publishing to avoid following reparse points.

### Environment evidence

- Windows, x86_64, PowerShell; Rust `1.98.1` stable MSVC, Cargo `1.98.1`, target `x86_64-pc-windows-msvc`.
- Git `2.47.0.windows.2`; the repository was initialized after the initial preflight.
- Visual Studio 18 Build Tools and x64 `link.exe` are present.
- Dependencies were resolved after the owner ran Cargo with `CARGO_NET_OFFLINE=false`; Cargo generated `Cargo.lock` and downloaded the dependency set.

### Checks

- `cargo fmt --all -- --check` passed after the final source edits.
- `cargo clippy --workspace --all-targets -- -D warnings` passed after the final source edits.
- `cargo test --workspace --locked --offline -j 2` passed all 15 tests with `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_CODEGEN_UNITS=1`, and `CARGO_TARGET_DIR` set to `vezru-target-check` under the Windows temporary directory. Default settings intermittently hit sharing violations on generated object files. The files were unlocked by the time the failed commands exited.
- `cargo build --release --workspace --locked --offline -j 2` passed with `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`, and a fresh temporary target at `vezru-target-m1`.

### Open risks and untested behavior

- The Windows attachment check was exercised with the benign loopback fixture. Live internet zone classification, a real quarantine, HTTPS downgrade on a live TLS connection, abrupt process termination, and real disk exhaustion were not exercised. Automated tests inject a write failure after some bytes reach staging.
- HTTP/1 framing uses reqwest's parser. Its HTTP backend gives Transfer-Encoding precedence over Content-Length and can normalize headers before the engine sees them. The engine rejects ambiguous close-delimited data for publishing unless it matches a trusted digest, and leaves that data in staging for deliberate cleanup.
- Uploads and downloads on removable or network filesystems were not tested. Use local NTFS for this Windows build. Resume and durable queue state belong to Milestone 2.

### Windows download check

The owner used the release executable to download the loopback fixture to `C:\Users\HP\Vezru-Test\vezru-fixture.bin`. The file measured 1,048,576 bytes. An independent `Get-FileHash` check matched the fixture SHA-256 `1c59b8670027384143781a8a8bff2f3b44bd8818d0f53b13b064c2375a1afe38`. The first command with a space in the directory was rejected during CLI argument parsing. The successful retry used `--dir=.\Vezru-Test`.

The updated release CLI passed a second loopback download with an absolute PowerShell path containing spaces and Unicode using `"--dir=$vezruDestination"`. The byte count and independent SHA-256 matched. Windows Attachment Services added a `Zone.Identifier` stream with `ZoneId=3` and the fixture origin. A separate download directed at a junction returned a filesystem error and left the junction target empty.

The owner's Milestone 1 hands-on check passed. The next milestone adds a persistent queue and safe resume with strong validators and durable checkpoints.

## Milestone 4 final acceptance toolkit

The reusable Windows validation toolkit is implemented at `tools/windows/benchmark.ps1`. It extends the existing loopback and recovery harnesses rather than replacing the engine. The default local flow uses isolated, owned run directories and test queues. Cleanup previews the identified toolkit sessions and requires typing `CLEAN`; it refuses paths outside its owned root and reparse points. No live Chrome profile, registration, production queue, personal download or preserved M3 package was modified.

Current local evidence (2026-12-30):

- AllLocal passed 16 cases, including formatting, strict Clippy, workspace tests/release build, JS/model and detector tests, package smoke, disposable Chrome profile, isolated native-host test, loopback transfers, process-stop recovery and cancel/discard.
- Full passed its 14 cases. Five paired Release trials covered 1/5/32/64/100/512 MiB serial and adaptive downloads. The 512 MiB medians were 13.049 s serial and 11.811 s adaptive (9.5% saved). In the 100-small-file case, the three-pair medians were 19.133 s serial (18.731â€“19.342 s) and 18.894 s adaptive (18.455â€“18.919 s), with 1.47% median paired time saved; the higher values are maxima, not medians. These are loopback results from this machine, not Internet performance.
- A separate ten-pair 512 MiB run measured 13.416 s serial and 11.947 s adaptive medians (10.7% saved). A five-pair 1 GiB run measured 25.517 s serial and 23.005 s adaptive medians (9.8% saved). At 1 GiB both modes recorded 1,073,783,134 logical read bytes (about 1.00004Ã— payload); adaptive maximum active HTTP handlers was four. Sampled peak working set stayed around 23â€“24 MiB.
- A 60-second isolated engine-owner sample reported 8.07 MiB sampled peak working set and zero CPU seconds at available process-counter resolution. This is not a live native-host idle measurement. The disposable integration host was sampled for five seconds at about 8.08 MiB idle and about 12.0 MiB in transfer.
- Release package: 19 files, 12,389,650 bytes; `vezru.exe` 6,263,296 bytes and `vezru-host.exe` 5,965,312 bytes. The preserved M3 package remains 0.3.4.

Adaptive acceleration remains opt-in: current clean uncapped loopback cases improve less than the 15% objective, while the latency/rate-capped cases show larger potential wins. No IDM or Chrome comparative result exists. The historical pre-M4.6 binary is unavailable, so the reported 512 MiB timing drift cannot be exactly replayed. Physical disk I/O, real Internet, 5 GiB, complete publication crash boundaries, long-lived host leak behavior, live registered Chrome acceptance and owner upgrade/rollback remain unverified. Missing evidence is not a pass. Milestone 4 is not fully accepted until those owner/hardware-dependent checks are reviewed; Milestone 5 has not begun.

The final AllLocal repeat after harness fixes is `20261230T184833Z-4759aac8`, 16 passed and no failed cases. The adaptive crash fixture independently verified all six recovered files. It counted 65,536â€“1,376,256 bytes of server retransmission (0.20%â€“4.10% of 32 MiB) depending on the interruption point; thus the below-1% recovery objective is not achieved at every point. Process-stop tests do not prove power-loss durability.

## Milestone 4A adaptive intelligence â€” candidate validation, 2026-12-31

This is a separate refinement record. It does not close Milestone 4 and does not promote Automatic. Save data remains on by default in the extension; Save data on requests conservative serial operation, while Save data off requests adaptive ranges subject to eligibility. Application and extension version remain 0.4.1.

The exact pre-change 0.4.1 CLI is preserved at `artifacts/benchmarks/baselines/vezru-0.4.1-m4a-baseline.exe` (SHA-256 `4111d1b8ae009a07d512f5e09452c689a2ce9f7466d3960f2177fa97204c2c4d`). Final candidate: `target/release/vezru.exe` (SHA-256 `197ef2d3eb717d23f38ce81e520bd32b5565cacc8ec4afa43eaa5cc6be744a27`, 6,296,064 bytes). Isolated production-style package: `artifacts/benchmarks/runs/20261231T052716Z-f39f9a00` (19 files, 12,455,186 bytes). The installed package was not changed.

`crates/engine/src/queue/transfer.rs` now starts eligible adaptive work at one request, retains a three-sample median per concurrency regime, measures composite dispatch-to-headers startup, gates one-to-two and two-to-four probes on remaining work and estimated return, and uses bounded cooldown after poor four-request probes. Four-request probing is suppressed while multiple queue jobs compete or downstream write/checkpoint pressure is observed. A queue-owner-wide four-permit semaphore also bounds aggregate requests; the existing four-per-origin cap remains. Opt-in decision events require `VEZRU_ADAPTIVE_TRACE=1`, adaptive mode and Save data off; no URLs, query strings or filesystem paths are emitted. The complete-first-range small-file path now commits job state once rather than twice before writing.

Exact-candidate AdaptiveIntelligence session `artifacts/benchmarks/runs/20261231T052819Z-5e841c43`: 20/20 validation cases passed, 220 measured samples and 38 warm-ups, 326 decision events and independent SHA-256 success for every fixture output. Per-response capped 64 MiB saved 27.61% paired median (5 pairs); uncapped 64 MiB saved 14.67%; dynamic capacity 128 MiB saved 5.51%; same-origin two-job aggregate was effectively flat at -0.01%; saturated shared capacity saved 1.65%. Adaptive stayed at one request for small complete-first-range files and observed two requests on ordinary large-file trials. These are synthetic loopback results only.

Small-file results are noisy. In the final full run, paired median savings were 7.45% at 1 MiB, 4.17% at 5 MiB and 9.27% at 8 MiB. A separate 10-pair run of the same executable measured -2.54%, -2.34% and -6.55%, respectively (negative means adaptive was slower). The final 8 MiB result conflicts across sessions, so the <=5% regression objective remains inconclusive; no integrity or durability operation was weakened.

The final-candidate 512 MiB session `20261231T051420Z-fe22eb2c` completed 10 pairs, all hashes passed: serial median 15.45 s, adaptive 13.52 s, paired median saving 11.25% (range +8.59% to +27.77%). The 1 GiB session `20261231T052048Z-17f9db1e` completed five pairs: serial 30.86 s, adaptive 21.54 s, paired median saving 20.06% (range +11.11% to +30.54%). Median sampled adaptive working set was 22.3 MiB and 22.8 MiB respectively; process logical read amplification was 1.00006x and 1.00004x. The current runs were on battery; power/thermal/cache/scanner state was not controlled, so timing shifts from historical sessions have no established cause.

Report totals now exclude the historical `HTML report` pseudo-case; report generation uses `report_status`. Current suite, CSV and dashboard show the same 20 passed validation cases. Raw JSONL values were preserved and enriched with scenario, trial, execution-order, build-fingerprint and unit metadata using the ordered summary records. The loopback harness now writes this metadata directly for future runs.

Offline checks on the final candidate: fmt passed; strict Clippy passed; debug workspace tests 57/57; release workspace tests 57/57; JavaScript model tests 3/3; Python report tests 5/5; isolated package/Chrome/native-host Integration passed. Packaged Chrome used a disposable profile, loopback fixture and disabled background networking; native host used an isolated fixture, not live registration. The separate detector test that creates an external-looking `*.test.invalid` iframe was skipped to honor the no-external-attempt rule. Physical disk activity, controlled storage-latency testing, full job fairness, real Internet, live owner registration, and comprehensive crash-boundary validation remain open. Automatic remains unpromoted; Milestone 4 remains open.

### Additional adaptive suite and recovery follow-up

Final-candidate `Adaptive` session `artifacts/benchmarks/runs/20261231T054810Z-67f5fc2a`: 10/10 cases passed; 78 measured samples, 18 warm-ups. High-latency plus per-request cap saved 15.68% paired median (5 pairs, 4.398 s to 3.712 s); decreasing per-response capacity saved 14.67% (13.462 s to 11.444 s); the shared aggregate limited-runway profile saved 36.55% (26.067 s to 16.542 s); same-origin shared-cap jobs saved 1.41% (4.271 s to 4.202 s) with four peak requests. Weak-validator, ignored-range and unknown-length fixtures completed with one request and no duplicate server payload. Unknown-length fallback was slower in this run (paired median -22.64%, three pairs) despite no duplicate body; this is a small, noisy scenario and remains an efficiency limitation.

Eight final-candidate 32 MiB forced-process-stop recoveries are in `artifacts/benchmarks/runs/20261231T052819Z-5e841c43/recovery.jsonl` (two each at 10%, 50%, 70%, 95%). All eight recovered to full durable coverage and matched independent SHA-256. Per-run duplicate server payload was 131,072 bytes at 50%, 262,144 at 10%, and 524,288 at 70%/95% (0.39%â€“1.56% per 32 MiB file). Aggregate was 2,883,584 bytes across 256 MiB sent during recovery (~1.07%). This is process-termination evidence only, not power-loss testing; the under-1% objective is not met at every stop point.

The Adaptive report now compares against historical exact-fingerprint baseline session `20261230T204447Z-1ba73d1d`; this is a cross-session comparison and environmental conditions were not controlled. Its selected-baseline panel is in `artifacts/benchmarks/runs/20261231T054810Z-67f5fc2a/report.html`.

### M4A weak-validator fallback correction

The earlier statement that the weak-validator fixture had no excess server payload was incorrect. The suite exposed that an 8 MiB initial partial response was drained and discarded before a safe full transfer (24 MiB served for a 16 MiB output). The engine now closes an unusable partial response as soon as its headers show that the response cannot establish a safely reusable representation. The special single-range path still reuses the response when it independently contains the complete small file and has identity encoding; larger objects still require a strong validator before parallel range use. This does not mix representations or weaken checks.

The corrected release candidate is `target/release/vezru.exe`, SHA-256 `0416da836289d3940c694e6c56cd1665b22592ec858b66fa5a724c4492a3790b` (6,292,480 bytes). Local Adaptive session `artifacts/benchmarks/runs/20261231T061428Z-897fd2bc` passed all 10 cases. In the 16 MiB weak-validator trials, the fixture server observed 262,144â€“1,048,576 excess bytes (average 349,525 bytes) while the engine's duplicate accepted-byte count remained zero; the rest of the 8 MiB probe is no longer drained. The residual is response data already in flight/buffered when the connection closes, not useful or durable payload. Synthetic server logs now handle this expected early close quietly. This reduces but does not eliminate unavoidable in-flight traffic.

Final corrected-accounting dashboard: `artifacts/benchmarks/runs/20261231T063000Z-d158ef78/report.html` (10/10 cases; this one-pair run is smoke evidence, not a statistical performance claim). Its weak-validator sample was labelled `adaptive-single-range`, with one in-flight range request and no concurrent range workers. The focused post-accounting sample and raw JSONL are in `artifacts/benchmarks/runs/20261231T062318Z-f7f1fdef/weak-validator-classification.jsonl`.

The preceding session `20261231T060629Z-408e36bd` ran before rebuilding the modified source and therefore tested the older executable; preserve it as pre-fix evidence only. The corrected engine focused test passed with elevated access to its disposable private staging directory. Final packaged Integration session `artifacts/benchmarks/runs/20261231T062318Z-f7f1fdef` then passed 4/4 cases with the `0416da...` executable: 19-file/12,448,018-byte package, disposable packaged Chrome smoke and isolated native-host protocol/queue fixture. Full final checks passed formatting, strict Clippy, debug and release workspace tests (57 each), release build, three JS model tests and five report tests. No defaults, saved preferences, installation, live profile, registration or production queue changed.

## Milestone 4A.1 completion pass (2026-12-31)

A new opt-in early second-range probe now begins after a 1 MiB checkpoint on eligible large transfers, avoiding the previously measured wait for an entire initial 8 MiB range. It uses disjoint, validated ranges and keeps existing checkpoint and publication checks. A bounded 250 ms monotonic throughput sampler now uses new checkpoint-accepted coverage; raw and uncheckpointed bytes remain separate. Failed four-request probes have time, useful-work, and batch cooldowns. When more than one job is active, each job is capped at two requested ranges under the existing global four-permit budget. The Mini manager now falls back to navigating the existing tab when its view subscriber is not yet connected, preventing direct-download draft loss after worker restart.

Final candidate: `artifacts/benchmarks/baselines/vezru-0.4.1-m4a1-final-candidate2.exe`, SHA-256 `a4c4e8ea538188eab2d67ea0f9b02f99acb0438feece72a082becc44cae0c6b5`. Debug and Release workspace tests passed 64 each; strict Clippy and formatting passed. The local AdaptiveIntelligence dashboard records 20 passed harness cases, 92 measured samples and 38 warm-ups; only the three small sizes receive ten measured pairs in that run. Five-pair 32 MiB high-latency results showed 32.99% median paired saving. Four final-candidate forced process-stop recovery points passed. The final isolated Chrome/native-host integration passed after correcting the Mini subscription race. Browser tests used disposable profiles with DNS mapped to loopback.

M4A is not closed. Automatic remains unpromoted and Save data remains enabled by default. Remaining M4A validation includes rolling range replenishment, demonstrated cross-origin shared-bandwidth coordination/fairness, controlled writer/checkpoint pressure tests, larger final-candidate paired benchmarks, comprehensive failure-boundary recovery, and owner acceptance. No M4B or M5 implementation began.


The final-candidate 256 MiB, 512 MiB and 1 GiB paired loopback runs have now completed (five pairs each). See `docs/benchmarks.md` and `artifacts/benchmarks/runs/m4a1-large-final/report.html`. The 512 MiB result retains a wide serial spread and one 256 MiB adaptive loss; these are reported rather than filtered.

### Rolling range replenishment task (2026-12-31)

The adaptive scheduler now replenishes completed range slots while unrelated ranges remain active. In the isolated 128 MiB delayed-range suite, the final candidate proved this ordering in 5/5 measured adaptive trials; each saw four replacement ranges while the targeted 8–16 MiB response was stalled. Against the preserved M4A.1 executable in five counterbalanced identical-fixture pairs, the candidate reduced median adaptive completion from 12.752 s to 10.434 s (18.01% median paired improvement). The final suite also had five serial/adaptive pairs, with 51.59% median paired adaptive saving on this intentionally uneven high-latency/capped profile. These figures are loopback fixture results only.

The exact final candidate is `artifacts/benchmarks/runs/m4a1-rolling/candidate-rolling-final.exe`, SHA-256 `8794baf6443545406a49cca6eafd5f7f3d2ec627f185a81a3c054b30a1c3ab0b`. Workspace debug and Release tests passed (66 each), as did formatting, strict Clippy, Release build, report tests, model tests, final-candidate recovery and isolated Integration. Recovery produced correct hashes at each tested stop point; server-observed retransmission is documented in `docs/benchmarks.md` and remains above 1% at some points.

Task 1 is complete. This does not close Milestone 4 or start Milestone 4B: cross-origin bandwidth coordination, controlled storage-pressure fixtures, broad competing-job fairness and full recovery boundary coverage remain separate work. Production default and preferences were not changed.

### Milestone 4A Task 2 — global coordination (2026-12-31)

The queue owner now uses a FIFO, work-conserving request coordinator rather than relying on a global semaphore alone. It grants only when global, per-origin and competing-job limits all permit the request, so a rolling job's replacement request joins behind eligible waiters instead of reserving an origin permit invisibly. Request permits, waiters, job registrations and probe ownership are released through scoped cleanup on completion, failure, pause/cancellation paths and dropped futures. When an active peer has useful progress but no periodic rate publication yet, the coordinator can estimate a conservative baseline from at least one verified 1 MiB block over at least 250 ms since registration; smaller or newer samples cannot start the comparison.

The coordinator compares each probe against both the job's useful rate and aggregate useful progress over a common interval. Probe measurements are invalidated when the registered job set changes. Independent jobs may join a bounded probe cohort; each job may own at most one probe. The fixture and exact-candidate trace show two independent 8 MiB/s origins calibrating to 16.02 MiB/s aggregate and scaling to two ranges each. In the final candidate traced smoke run, both probes began at 289–293 ms (the preceding Task 2 candidate had begun at 511–760 ms), and the 64 MiB × 2 adaptive transfer completed in 4.641 s versus 8.466 s serial; both output hashes passed. This is a one-pair smoke observation, not a final statistical claim.

The five-pair counterbalanced Task 1 comparison for the preceding coordinator candidate remains in `artifacts/benchmarks/runs/m4a1-task2/cohort-cross-build/paired-summary.json`: shared cross-origin adaptive completion improved 0.52% median paired; independent-origin adaptive completion regressed 9.33%. A post-fix five-pair run was attempted but did not finish or persist its result; therefore the final binary's independent-origin paired objective remains inconclusive. The exact final candidate is `artifacts/benchmarks/runs/m4a1-task2/candidate-global-coordination-final.exe`, SHA-256 `22d34a362108112e70cd330672a3035ce6d0f8a6858d22eb7fe6a9c15a9e228c` (6,464,512 bytes). Its full offline debug and Release workspace suites each passed 74 tests, strict Clippy and formatting passed. Four queued jobs were exercised through the production queue in five trials on the prior coordinator binary; it admitted two at a time under the unchanged queue limit and measured Jain completion-rate fairness 0.897 in the representative trial. This is just below the 0.90 target and is not evidence for four simultaneously admitted jobs.

Save data default and preference routing remain unchanged. Task 2 implementation is present, but cross-origin performance significance on the exact final binary and broader late-arrival/cancellation fairness measurements remain limitations. No browser, live registration or Internet test was run.
# Task 2 final correction work (2026-12-31)

The local fixture audit found that historical `--origin-rate-mib` state was
per HTTP response, not shared by an origin. The old calibration used one
response per origin and therefore did not detect that a multi-range download
multiplied the configured rate. The historical 27.58 MiB/s result was
consistent with four 8 MiB/s response budgets; it is not evidence for two
aggregate 8 MiB/s origin budgets. Fixture version 2 now exposes separate
per-response, aggregate-per-origin and aggregate-cross-origin limits, shares
budgets over Range replacements, and calibrates them under concurrent load.

The paired runner now writes each completed trial durably, separates child
attempt files, holds a cross-process session lock, rejects duplicate sample
keys, checks resume fingerprints and fixture semantics, and records abandoned
attempts when resuming. A concurrent-run failure during this correction pass
was preserved in the earlier `corrected-final-pairs` directory; it is
diagnostic evidence and its duplicate rows are intentionally excluded from
statistics. The clean session is `artifacts/benchmarks/runs/m4a1-task2/
corrected-final-pairs-v2/`; its manifest and raw sample log determine whether
the final paired comparison completed.

The Task 2 Rust coordinator and its production limits were not changed by this
correction pass. The source change in this pass is benchmark tooling and
documentation only, so the tested coordinator executable remains the preserved
Task 2 binary SHA-256 `22d34a362108112e70cd330672a3035ce6d0f8a6858d22eb7fe6a9c15a9e228c`.
The historical 9.33% cross-origin regression is not a valid aggregate-cap
comparison: its fixture used per-response semantics. The corrected per-request
scenario provides the comparable follow-up. Final Task 2 closure remains
conditional on the clean five-pair comparisons and the separately identified
fairness/lifecycle evidence in the completion record.

## Task 2 final probe-cohort correction (2026-12-31)

Final decision traces showed two jobs starting aggregate probes within a few milliseconds. An attempted exclusive-owner correction avoided overlap but added a measured 13.48% median paired regression on the independent per-response profile, so that candidate was not retained. The final coordinator instead uses one shared cohort baseline: overlapping owners compare against the same aggregate rate, useful-byte snapshot and monotonic start. Each owner still must show an individual rate gain, and aggregate throughput must improve. The final cohort regression test asserts that concurrent owners have the same baseline and start time.

The final source-build candidate SHA-256 is recorded in `artifacts/benchmarks/runs/m4a1-task2/candidate-task2-final.exe`; it differs from the previously preserved Task 2 executable because this correction changed production coordinator code. The final five-pair cap-semantics comparisons, rolling test and recovery suite use this new fingerprint.

The original bandwidth discrepancy was a fixture semantics defect: the legacy `origin-rate-mib` budget was keyed per response. Fixture v2 adds distinct per-response, aggregate per-origin and cross-origin aggregate controls. The layered combination initially underused its shared cap because local pacing reservations could sit ahead of ready traffic in the shared reservation queue. The fixture now waits for local eligibility before reserving shared capacity. Concurrent 2- and 4-request-per-origin calibration reached 12.017 and 12.013 MiB/s under a 12 MiB/s common cap, with the 256 KiB burst envelope satisfied. A 64 MiB transfer with this limiter also independently verified its final hash.

Final-candidate coordinator regressions now exercise three and four simultaneously eligible jobs, four waiting jobs behind the global budget, a rolling job requeueing behind those waiters, healthy-origin service while a job is per-job limited, peer completion invalidating a probe, probe-owner cleanup and 1,000 register/acquire/release/unregister cycles. A final ordinary four-job queue run retained the two-job admission setting and verified all hashes (Jain completion-rate fairness 0.928). A 100-file 1 MiB synthetic queue completed in 19.77 seconds, all hashes matched and peak request occupancy was two. The additional combined-cap profile has five counterbalanced Task 1/final-candidate pairs; the final candidate adaptive median was 6.022 s versus 6.072 s for Task 1 (median paired improvement 0.47%).

The preserved benchmark candidate remains SHA-256 `229ee49308c429a072bacbb22d610e8b93da85e5266c9f075bfc3f8f31811a20`. A fresh offline Release rebuild had a distinct full-file hash because its CodeView/PDB identifier changed; its `.text`, `.data`, `.pdata` and `.reloc` sections match the preserved candidate byte-for-byte. Do not substitute the rebuilt file's fingerprint into samples made by the preserved candidate. The updated manifest records both identities and the code-section comparison.

Task 2 now has the required production-coordinator service and cleanup tests, calibrated combined limiter behavior, final-candidate queue/recovery evidence, and corrected report fingerprint validation. The consolidated register and dashboard are generated under `artifacts/benchmarks/runs/m4a1-task2/task2-final-candidate-paired/`. The browser detector test ran with a disposable profile, all hostnames mapped to loopback and background networking disabled. No live registration or profile was used.

The final controller correction distinguishes a harmful probe result (at least a 5% regression in the aggregate or owner rate) from a marginal result. A marginal result now continues through the existing two-window saturation test instead of immediately scaling down. In the delayed-range trace, the former 2.3% sample dip was marginal; final-hash trials kept rolling refill active. The final 128 MiB paired medians were 21.58 s serial and 14.06 s adaptive, with five of five replacement observations. The preserved Task 1 binary on the same current fixture measured 13.75 s adaptive, so the final candidate is about 2.3% slower, within the 5% comparison target.

### Task 2 final correction and closure evidence (2026-12-31)

The layered limiter underuse was a fixture pacing defect: local response/origin reservations could queue for the shared limiter before being locally eligible. `tools/bench/loopback.py` now waits for local eligibility before reserving shared capacity. Concurrent combined-cap calibration reached 12.017 and 12.013 MiB/s under a 12 MiB/s common ceiling (2 and 4 requests per origin); the 256 KiB shared burst envelope passed. The exact final candidate was measured in five counterbalanced combined-cap pairs: adaptive median 5.925 s versus Task 1 6.060 s (median paired improvement 1.57%, 5/5 wins); serial medians were 8.528 versus 8.552 s. The earlier 9.6 MiB/s combined result is superseded by this corrected calibration.

The final offline run passed 84 debug Rust tests and 84 Release Rust tests, formatting, strict Clippy, Release workspace build, 23 Python benchmark tests, 3 JavaScript model tests, and 26 isolated video-detector assertions. Existing exact-candidate rolling and recovery evidence remains applicable; the final candidate executable is SHA-256 `1973843f09a070ca1fab2ac3dd5d48cc5352836dfe0517f30e6d2c249e442aab` (6,464,512 bytes). The 100-file synthetic queue completed in 19.765 s with all hashes correct and sampled peak working set 31.6 MiB. The slow-origin profile completed both files with valid hashes; a 32 MiB x 2 dynamic shared-cap rise and decrease profile also completed with valid hashes and captured accept/reject probe events.

The consolidated evidence is generated at `artifacts/benchmarks/runs/m4a1-task2/task2-final-candidate-paired/`. It contains 103 raw records across separate binary fingerprints and four cap profiles; no summaries pool records across fingerprints. Section hashes for `.text`, `.rdata`, `.data`, `.pdata` and `.reloc` match between the historical 229 candidate and the exact 197 candidate used by the final combined comparison. Browser integration was not launched because external networking could not be reliably prevented. Two scope limitations remain: transfer strategy is currently a queue-wide option, so concurrent mixed serial/adaptive jobs cannot be configured through the existing queue API; and the complete heterogeneous size/held-out fairness matrix was not executed. Therefore this evidence does not claim every F01–F14 scenario is complete, and Task 2 remains open pending those mandatory validation cases.

Follow-up exact-fingerprint checks: `final-rolling-exact197/` ran five serial and five adaptive 128 MiB delayed-range trials on SHA-256 `1973843f09a070ca1fab2ac3dd5d48cc5352836dfe0517f30e6d2c249e442aab`; all five adaptive trials observed replacement dispatch during a delayed range and independently verified hashes. The same exact executable passed `final-recovery-exact197/`: graceful pause/reopen and process termination at 10%, 50%, 70% and 95%, with all final hashes correct. Existing paired Task 1 rolling comparison used the 229 candidate; its executable sections match the 197 candidate, but a fresh same-session Task 1 paired rolling comparison was not run. The final candidate adaptive rolling median was 15.20 s in the new session; cross-session comparison to earlier Task 1 measurements is inconclusive.

## Task 3 storage-pressure implementation (2026-12-31)

Adaptive range workers now report a bounded, per-transfer five-sample window of monotonic payload-write plus checkpoint-acknowledgement latency. Moderate pressure requires three samples of at least 100 ms spanning 400 ms; severe pressure requires three samples of at least 300 ms spanning 600 ms. Five samples below 50 ms clear pressure. Pressure transitions invalidate aggregate probe measurements. Moderate state suppresses scale-up and caps the target at two; severe state targets one and stops rolling refill beyond that target. In-flight ranges drain under existing ownership and checkpoint rules.

The test-only storage fault hook injects delays around real disposable staging writes and checkpoint acknowledgements and records peaks. It is behind `cfg(test)` and is unavailable to the production CLI/host. New engine tests cover one delayed operation, sustained pressure and recovery with independent hash verification, a bounded sample history/buffer guard, and two jobs completing under shared checkpoint pressure. These tests passed in the final Debug and Release workspace runs. The final Task 3 Release executable is recorded separately at `artifacts/benchmarks/runs/m4a1-task3/candidate-task3-final.exe`; it is not the preserved Task 2 executable.

Final offline checks: workspace Debug tests 91 passed; Release tests 91 passed; strict Clippy and formatting passed; Python benchmark tests 23 passed; JavaScript model tests 3 passed; offline video detector fixtures 26 assertions passed. The new five-pair healthy uncapped comparison had a short-run adaptive median 19.0% slower (4/5 losses), while the longer latency-constrained profile was within 0.5% (five pairs). This gap is not closed: the uncapped profile needs a targeted trace or longer stable workload before attributing the observed slowdown, and the comprehensive heterogeneous Task 2 plus S01-S16 storage matrix was not run. Accordingly Task 2 and Task 3 are not declared closed by this status update.

Uncapped short-transfer follow-up: a second five-pair 64 MiB run did not reproduce the initial adaptive slowdown. Its median paired change was -0.68%, but the individual paired range was -17.02% to +20.79% with 2 wins and 3 losses. The latency-constrained five-pair adaptive profile measured -0.43% (1.10 percentage-point range). The first uncapped run remains in raw evidence at -19.04% and is not discarded. Given the spread, performance attribution for uncapped 64 MiB remains INCONCLUSIVE rather than being called a confirmed defect or a clean pass.
# Persistent Tasks 2/3 acceptance status

The acceptance runner is available as `Task23Acceptance` in the Windows
benchmark entry point. Its current durable session is recorded under
`artifacts/benchmarks/runs/task23-acceptance/20261231T193314Z-2ab86b6f/`.
The runner completed offline formatting, strict Clippy, debug and Release
workspace tests, Release build, and 42 Python benchmark/runner tests. It
reports INCOMPLETE (exit 2) because the multi-job performance and remaining
storage transition/lifecycle cases are not yet evidenced; this is deliberate
fail-closed behavior.

The storage fault fixture now supports an explicit asynchronous write gate.
The gated stall test verifies application-owned payload bounds while blocked,
then releases the writer and checks full completion and SHA-256. It passed in
the final Release suite and three targeted Debug repetitions. This test-only
mechanism is compiled out of production builds. Final exact candidate identity
is recorded in the session manifest and is 6,470,656 bytes.

## Persistent Task 2/3 acceptance refresh — 2026-12-31

Session `artifacts/benchmarks/runs/task23-acceptance/20261231T204524Z-cc4f8e63/`
is the current authoritative fail-closed record. It identifies the exact
preserved Task 3 candidate as SHA-256
`df95e35fde782dfb8ec30211c0153dbbb020b6e6efc4b0ed0a4ef3f1f97f0485`.
The full offline Debug and Release workspace suites passed (83 engine unit,
11 HTTP integration, 3 host unit and 1 CLI integration test in each profile),
as did strict Clippy, formatting, Release build and 45 Python tests.

The final manifest has 37 PASS and 6 PENDING requirements. T2-02 (late-arrival
end-to-end first-useful-byte evidence), S10 (job-specific pressure), S11
(heterogeneous sizes under pressure), S12 (pause while pressure is active),
S13 (cancel while pressure is active) and S15 (restart/recovery during
pressure) remain mandatory and pending. The acceptance command returns exit 2;
Tasks 2 and 3 are not ready for owner acceptance. The owner-only NTFS staging
ACLs remain intact; local benchmark and test execution required the owning
Windows security context because the restricted token cannot access those
directories.

Added validations include the 128 MiB rolling comparison (five paired
adaptive comparisons, all final-candidate runs observed rolling replacement,
median paired change -1.30%), an adaptive queue mixing parallel, weak-validator
safe serial fallback and small single-range downloads, and a storage write
failure after pressure detection that left 19 MiB durable and published no
file. The storage recovery test now records pressure detection, reduction,
recovery, a reconsidered probe and measured subsequent throughput improvement.

## Final Task 2/3 acceptance refresh — 2027-01-01

The earlier status above records the first persistent-suite attempt and is
superseded by the completed refresh in
`artifacts/benchmarks/runs/task23-acceptance/20261231T204524Z-cc4f8e63/`.
The fail-closed runner completed with exit code 0 and all 43 applicable
requirements PASS. The exact tested production CLI is
`candidate-task3-final-solo-probe-fixed.exe`, SHA-256
`b1a558851de6d2b9f25e66cee6a264b063172c55716b728ccc67e30a88bc66c8`
(6,479,872 bytes). Task 1 and Task 2 baselines remain preserved with their
original fingerprints.

The final probe correction makes a global aggregate probe inconclusive when
the owner is the only registered job. Solo throughput changes are evaluated
by the per-job controller and can no longer be mislabeled shared saturation.
A deterministic regression test covers probe result and ownership cleanup.
An opt-in exact-candidate diagnostic recorded `GlobalProbeStarted` at 467 ms
and `GlobalProbeInconclusive` at 2,319 ms with one registered job; the 128 MiB
file passed SHA-256 and retained two-request rolling operation.

The runner refreshed five paired profiles (rolling versus each preserved
baseline, shared-cap origins, independent per-response origins, and the
100-file queue), with five pairs in each serial/adaptive mode. The exact
candidate's median paired change versus Task 2 was +0.46% on rolling adaptive,
+0.22% on shared-cap adaptive, +0.50% on independent-origin adaptive, and
-3.36% on the 100-file adaptive profile. All candidate files were verified.
The 100-file result is within the 5% objective but is a measured slowdown.
The initial attempt at the rolling pair preserved partial trials and resumed
without duplicating them. Fixture v2 was unchanged.

Final validation passed formatting, strict Clippy, offline Debug and Release
workspace tests (90 engine unit tests, 11 HTTP integration tests, 3 host unit
tests and 1 CLI integration test in each profile), offline Release build and
48 Python benchmark/acceptance tests. The recovery case uses a per-response
loopback cap to guarantee a repeatable acceleration opportunity after writer
recovery; three targeted repetitions and the final Debug/Release suites passed.
The log retains the earlier flaky assertion failure as an incomplete attempt.
The same 100-file evidence measured median process CPU of 84.28 s versus
69.30 s for Task 2 (+21.6%), while paired completion stayed within 5%; sampled
working set and logical I/O were nearly unchanged. CPU attribution was not
isolated, so this is a documented non-blocking resource limitation. Evidence
is in `runner.log`,
`acceptance-report.json`, `acceptance-report.html`, the five paired session
directories, and `t2-08-resource-comparison.json` plus its CSV export. Resource
evidence is from synthetic local transfers; process counters are logical I/O,
not physical-disk measurements. Task 2 and Task 3 are ready for owner
acceptance.

### Final offline Milestone 4 follow-up — 2027-01-02

The consolidated offline session is
`artifacts/benchmarks/runs/milestone4-offline/20270101T232546Z-04d7d789/`.
Its preserved Release candidate is 6,488,576 bytes, SHA-256
`057eda73a74ee82f6107469bd75f6a9dad25211a3246efd022274914130bffff`.
This candidate includes interval-based missing-range reconstruction so
verified recovery blocks need not be exactly 1 MiB. The default checkpoint
policy remains unchanged. A smaller-block experiment eliminated retransmit
bytes in its test profile but increased 32 MiB adaptive completion from
0.438–0.501 s to 2.332–4.563 s, so it was rejected.

The final-candidate 5 MiB run has 15 paired measurements: baseline median
242.602 ms, candidate median 234.044 ms, paired improvement 2.087%, 9 wins
and 6 losses. Its deterministic bootstrap interval is −5.680% to +10.316%,
which crosses the −5% non-inferiority boundary. A26.02 and B4B-05.02 remain
INCONCLUSIVE; the older 30-pair 7.90% regression remains preserved. The
dependent A43.01 gate remains closed.

All six exact-candidate 32 MiB process-stop recovery hashes passed, but five
of six points retransmitted more than the existing 1% objective. The offline
suite therefore exits 1, not ready. The same run imports the final AllLocal
results (18 cases), 72 Python tests, 112 Rust tests per profile, three JS
model tests and 26 video fixture assertions. The Python run was repeated with
the elevated local token required by the private staging ACL. Budget and
upgrade evidence remain limited to loopback wrapper checks and one isolated
snapshot rehearsal. A 30-minute resident-process run and larger process-stop
matrix were not run.

The compact independent review export is
`artifacts/benchmarks/runs/milestone4-offline/20270101T232546Z-04d7d789/Vezru-Milestone4-Offline-Review.zip`.
Its archive inventory is internally SHA-256 checked. The package measured
12,860,404 bytes across 19 files. Public Internet, live profile/registration,
live installation and IDM testing were not performed.

### Task 4 work — 2027-01-01

Task 4 implementation has begun; formal acceptance is not claimed. The
accepted Task 2/3 candidate and the first Task 4 candidate remain preserved.
The first Task 4 candidate is 6,479,872 bytes, SHA-256
`a4a0fc76dbde5b88cfcc5b1b0c8f4ce526eb3560b3274fb8b089b248061bb1fb`. Its
10-pair 100-file adaptive CPU comparison against Task 2 measured a −0.58%
median paired CPU improvement, with wide run-to-run spread; the historical
unpaired +21.6% CPU difference was not reproduced as a stable paired
regression. Five pairs each at 256, 512 and 1,024 MiB completed with verified
payloads and completion-time medians within 4% of Task 2. The fixture v6
D01–D20 matrix passed after using the elevated local test token required by
Vezru's existing private staging ACL. The Task 1/Task 2/Task 3 acceptance
evidence is retained unchanged.

Task 4 then added persisted network, retry-recovery, discarded and pending
payload counters to queue record version 7 and numeric payload-accounting
events to opt-in adaptive traces. Version 6 records default these counters to
zero. Focused accounting and migration tests pass; strict Clippy, formatting
and an offline Release build pass. The new exact candidate is 6,488,576 bytes,
SHA-256 `cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759`,
preserved in `artifacts/benchmarks/runs/task4-acceptance/20270101T162202Z-4600e639/`.
The complete Task 4 suite has not yet run against this new fingerprint.
Session `20270101T140907Z-f12add9e` remains historical evidence for the
previous candidate and is not evidence for the new fingerprint.

### Task 4 final acceptance update — 2027-01-01

The persistent Task 4 acceptance session `20270101T162202Z-4600e639` completed with runner exit code 0 and 90/90 mandatory assertions passing for the exact 6,488,576-byte candidate `cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759`. The accepted Task 2/3 candidate and Task 1 baseline remain preserved. The suite ran offline; browser fixtures used disposable profiles and loopback-only host mapping.

The 10-pair 100-file adaptive comparison against Task 2 showed a 6.54% median paired CPU improvement and 3.06% median paired time improvement. The separate historical +21.6% CPU result was not reproduced. A second 10-pair comparison against the accepted Task 2/3 binary found a 3.13% median paired CPU improvement and -0.19% paired time change. Small-file 1, 5 and 8 MiB comparisons passed the 5% paired objective after a predeclared 15-pair confirmatory 8 MiB run; the initial 8 MiB sample varied widely. Five-pair 256/512/1024 MiB comparisons completed with all payload hashes verified.

The final printable report, machine-readable acceptance result, raw paired samples, dynamic decision traces, resource/package measurements and CPU investigation are under `artifacts/benchmarks/runs/task4-acceptance/20270101T162202Z-4600e639/`. The outcome is READY FOR OWNER ACCEPTANCE; formal Task 4 or Milestone 4A closure remains the owner's decision. Milestone 4B has not started.
# Task 4 acceptance status update (2027-01-01)

Task 4's final-candidate acceptance session remains open for owner review.
The expanded accepted Task 2/3 baseline comparison found a 5 MiB adaptive
small-file regression: -7.90% median across 30 fixture-v6 pairs. The
acceptance runner records A26.02 as failed and A43.01 as incomplete, so the
suite returns exit code 2. Earlier 90/90 evidence predates this additional
comparison and is retained as historical evidence, not used to override the
current result. Candidate SHA-256 remains
`cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759`.

### Consolidated Milestone 4B acceptance — 2027-01-01

The authoritative combined session is `20270101T194602Z-72010589`. It
completed with **FAILED, exit code 1** for the exact 6,488,576-byte candidate
`cf8815a00f8291ca8d2d885a785da9eb4a7f6b14d11a453ddb09b682803a8759`.
The final register contains 112 mandatory assertions: 109 PASS, 2 FAIL,
1 INCONCLUSIVE and no pending or invalidated entries. A26.02 and B4B-05.02
fail the 5 MiB adaptive objective. A43.01 remains inconclusive because that
objective is not met. The prior paragraph's exit-code-2 statement is
superseded: the fail-closed runner returns 1 when a mandatory assertion
fails.

All final offline checks passed: formatting, strict Clippy, Debug and Release
workspace suites, Release build, and 66 Python tests. Each Rust profile
passed 94 engine tests, 11 HTTP integration tests, 3 native-host tests and 1
CLI test. Rust tests are serialized in this acceptance session because one
parallel Debug run misclassified healthy per-job storage under simultaneous
large staging-test load; the isolated check and final serialized Debug and
Release runs passed.

The exact-candidate two-job gated interruption test reopened both jobs with
5–6 MiB and 4–5 MiB durable, measured 1–2 MiB peak pending payload and
verified both final hashes. A 20-file, 5 MiB batch diagnostic completed 15
pairs: 4.041 s baseline versus 4.094 s candidate, -0.77% median paired
improvement, 7 wins and 8 losses; all 600 files were hash verified. This
diagnostic does not replace the failed single-file objective. The two
single-file serial controls improved by 4.32% and 11.21%; adaptive controls
regressed by 14.71% and 7.35%. Phase timings vary by session, so no production
root cause is claimed.

The complete manifest, logs, raw paired samples, generated CSV exports,
phase analysis and printable dashboard are under
`artifacts/benchmarks/runs/milestone4b/20270101T194602Z-72010589/`.
Milestone 4A's final Task 4 gate and Milestone 4B are not ready for owner
acceptance.

# Final consolidated offline follow-up (2027-01-02)

Authoritative offline session: `20270102T005145Z-568cee7b`. The preserved
production candidate is `057eda73a74ee82f6107469bd75f6a9dad25211a3246efd022274914130bffff`
(6,488,576 bytes). The fail-closed result is exit code 1: 16 PASS, 3 FAIL,
13 INCONCLUSIVE and 1 owner-deferred live item. The mandatory failures are
F07 (no recovery policy met both retransmission and runtime objectives), F09
(larger recovery cases miss retransmission limits) and F11 (specific exact
candidate recovery points exceed the below-1% objective). A26.02 and
B4B-05.02 remain inconclusive because the new 15-pair comparison is against
the pre-change Task 4 executable, not the accepted Task 2/3 baseline; A43.01
remains closed.

The same native-host test fixture stayed alive for 1,801 seconds in one PID.
It completed and independently verified 29 local 1 MiB transfers, remained
queue-responsive, and recorded 179 resource samples at approximately ten
second intervals. Samples include CPU, working set, private commit, handle
count and thread count. Active worker/permit counts are not exposed by this
fixture. The recovery harness's 512 MiB gate deadline was raised from 30 to
180 seconds after the throttled fixture could not reach its 90% point within
the old deadline; the 512 MiB retry recovered and hashed successfully.

Large recovery observations: 128 MiB at 10% retransmitted 917,504 bytes
(0.6836%); 128 MiB at 90% retransmitted 327,680 bytes (0.2441%); 256 MiB at
50% retransmitted 3,342,336 bytes (1.2451%); 512 MiB at 90% retransmitted
2,097,152 bytes (0.3906%). All final hashes matched. Together with the six
32 MiB cases, this confirms that the existing below-1% objective is not
satisfied for every interruption point.

The complete Python suite now has 76 passing tests. The packaged AllLocal
suite remains 18/18 with 21 samples. The complete public budget accounting
matrix, finalization barriers, 20-state upgrade matrix and comparable native
Chrome/IDM execution remain incomplete. No public requests were made.

The verified review export is
`artifacts/benchmarks/runs/milestone4-offline/20270102T005145Z-568cee7b/Vezru-Milestone4-Offline-Review.zip`.
The independent archive check found 46 members, no ZIP corruption and no
workspace-root string in member contents. See the final session manifest for
its SHA-256 and the individual requirement outcomes.


The compact review archive includes raw larger-file recovery results, the final 76-test Python log and a deterministic ZIP inventory. SHA-256: c2f4846aa1c39897cfda1c06088bb63901cb06693602403f613baaab1bf164e1. Repeated exports with unchanged inputs produced the same digest.

## Final-candidate continuation

New session `20270102T085639Z-9a6e4271` records candidate SHA-256 `d4d7987cbe173df804cc75d6d31708cbc9dab7a90cceb345d4f04832796aee17`. A duplicate active storage reservation now fails closed and has a passing engine test. Current validations passed: formatting, strict Clippy, Debug and Release Rust suites (113 tests each), final-candidate budget wrapper loopback (4 tests), acceptance consistency (42 tests), and video detector (26 assertions). A 30-pair accepted-baseline 5 MiB comparison and 10-pair Task 2 CPU comparison completed. One synthetic upgrade/rollback/re-upgrade rehearsal passed. The complete budget, upgrade, finalization, competitive, package integration and exact-candidate resident matrices remain open; the session must not be treated as Milestone 4 acceptance.


