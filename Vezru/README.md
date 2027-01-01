# Vezru

Vezru is a Windows download manager with a Chrome interface and a persistent Rust queue. Follow the [Windows and Chrome setup guide](docs/milestone-3.md) for local packaging, the exact extension ID, registration preview, acceptance and rollback. The CLI remains available for troubleshooting and the [PowerShell resume exercise](docs/resume-demo.md).

Compact interface sizes, the Mini manager, automatic video detection and approved folder settings are described in the [Milestone 3.1 notes](docs/milestone-3.1.md). For Chrome site access, supported media states and browser diagnostics, see [video detection and troubleshooting](docs/video-detection.md). Reload the unpacked extension after building to use those changes.

Milestone 3.1.3 makes the resizable Mini window the only download manager. The toolbar popup remains for page actions. An older `manager.html` bookmark redirects into Mini; it no longer opens a full manager tab. See the [3.1.3 validation and migration notes](docs/milestone-3.1.3.md) for the native-host offline fix and package checks.

The [in-process engine interface](docs/engine-interface.md) describes the prepared API and security boundary for a future browser adapter.

Milestone 4.6 final validation is packaged as **Vezru 0.4.0** in `artifacts/milestone4.6/package/`. The preserved M3 package stays at `artifacts/milestone3/package/extension/`; do not load the M4 package from a different unpacked path if you need to preserve your current Chrome extension ID. See [the benchmark and recovery report](docs/benchmarks.md) for results and [development status](docs/status.md) for the owner acceptance boundary.

The source workspace now contains an unpromoted **0.4.1 adaptive-controller candidate**. It was built and tested in disposable benchmark and Chrome environments; it did not replace the 0.4.0 package or live installation. Save data remains enabled by default. See the final adaptive pass in [benchmarks and measurements](docs/benchmarks.md) before choosing whether to try the candidate manually.

## Build

Use stable Rust with the MSVC target and Visual Studio C++ Build Tools. From this directory:

```powershell
cargo build --release --workspace
```

## First local download

Open two PowerShell terminals in this `Vezru` directory.

Terminal 1:

```powershell
cargo run -p vezru-cli -- fixture
```

The fixture binds only to `127.0.0.1` on an ephemeral port. Keep it running. It prints a URL, expected byte count and expected SHA-256.

Terminal 2. Paste the values from Terminal 1 when prompted.

```powershell
$vezruUrl = (Read-Host "Paste the fixture URL").Trim()
$vezruHash = (Read-Host "Paste the expected SHA-256").Trim()
cargo run -p vezru-cli -- get --dir=.\Vezru-Test "--sha256=$vezruHash" $vezruUrl
```

The CLI should report 1,048,576 bytes, the saved path, and `Checksum matched`. Confirm the first download independently with `Get-FileHash -LiteralPath .\Vezru-Test\vezru-fixture.bin -Algorithm SHA256`. If the filename already exists, Vezru keeps it and reports the new file's actual path. Use that path to check the hash. Stop the fixture with Ctrl+C.

If a release executable is already available, start it with `fixture` in Terminal 1 and replace `cargo run -p vezru-cli --` in Terminal 2 with the PowerShell invocation of that executable. The current workspace CLI is at `target\release\vezru.exe`; the packaged 0.4.0 CLI is at `artifacts\milestone4.6\package\native\vezru.exe`.

For a real direct file URL, omit `--sha256` if you do not have a trusted expected digest. A computed digest is only a fingerprint unless it matches an independently supplied expected digest. A regular video webpage is not a direct MP4 URL; video page extraction is a later milestone.

## Interruptions and Windows policy

`get` submits or follows one persistent job. It does not run unrelated jobs or unpause a matching paused job. Ctrl+C requests a pause when the Windows console handler is available. `--dir` overrides the Windows Downloads `Vezru` subfolder. The global `--state-dir` option selects an isolated queue for testing.

If an HTTP/1 response has no explicit framing and the server closes the connection, Vezru keeps the bytes in staging and requires a trusted SHA-256 before accepting such a transfer. Inspect the job with `status ID`. Links for unfinished jobs are protected with current-user Windows DPAPI. The queue retains completed history and clears the link from the record.

Use a local NTFS destination for the Windows build. Vezru passes the intended filename and source to Windows Attachment Services before publishing and follows Windows origin marking policy. For a direct internet download, inspect an origin mark with `Get-Content -LiteralPath 'SAVED_FILE_PATH' -Stream Zone.Identifier`. The loopback fixture's zone can differ from an internet source. The CLI accepts local test URLs. The later Chrome interface will default to public HTTP(S) destinations with a separate fixture mode.

## Staging and saving

New jobs use a separate hidden staging directory on the destination volume. On the state drive this defaults to `staging` under `%LOCALAPPDATA%\Vezru\queue` or the supplied `--state-dir`. On a different drive, supply an existing writable `--staging-root` on that drive outside all chosen destination folders. Queue records remain on a fixed NTFS drive. Vezru rejects overlapping layouts and confines each job to its selected drive. Older NTFS jobs are migrated when their recorded staging identity and durable bytes can be checked.

NTFS publication creates a no-overwrite hard link. The FAT32 and exFAT rename path is restricted to literal loopback fixtures until volume and origin-policy acceptance testing is completed. FAT32 rejects files larger than 4,294,967,295 bytes. Internet downloads that need origin marking require NTFS.

If all bytes were durably recorded before a save failure, `retry ID` attempts local verification and saving. `restart ID` releases progress and starts over. If a replacement link cannot prove identity, Vezru preserves the existing bytes until an explicit restart decision. `orphans` lists untracked staging candidates for inspection. `cleanup ID` retries cleanup of a completed job, while `discard ID` removes an unfinished job's owned staging.

## Useful commands

Use `add URL --dir FOLDER` to queue without starting, `run` to process eligible jobs, and `list` or `status ID` to inspect them. `pause` and `resume` preserve progress for revalidation. `retry` preserves coverage, while `restart` explicitly releases it for a fresh transfer. `cancel` stops scheduling and retains staging. `discard` removes owned staging and `clear-history` leaves completed files in place. Existing `queue ...` spellings remain available. `run --once` limits a run to one attempt per eligible job.

`run --interactive` accepts `pause ID` or `cancel ID` inside the active queue owner. `run --checkpoint-mib 4` or `8` enables the measured alternatives. Add `--checkpoint-max-ms 1000` to flush after a one-second pending-data window. The default remains 1 MiB. See [the benchmark results](docs/benchmarks.md) for the throughput and recovery tradeoff.

Adaptive HTTP ranges are an opt-in developer experiment: `run --transfer-mode adaptive` enables them, while the normal run stays serial. `run --save-data` forces one stream and protects validated progress when a replacement response cannot be proven to match. The extension's **Save data** setting sends this choice through the existing native host. In job details, **Duplicate payload discarded** is shown only when Vezru fully received and can count a rejected probe body.

## Milestone 4.6 owner upgrade

This upgrade is manual and reversible. Do not use **Load unpacked** to select the new package directory if you want the same Chrome extension ID: the unpacked ID is tied to the loaded path because this manifest does not embed a public key. In Chrome, open `chrome://extensions`, copy the existing extension ID and note the exact folder shown for the current Vezru extension. Close the Mini window, then use the same folder as `$currentExtension` below. These commands create a backup before copying the 0.4.0 package over that same path:

```powershell
$project = (Resolve-Path .).Path
$package = Join-Path $project 'artifacts\milestone4.6\package'
$currentExtension = (Resolve-Path (Read-Host 'Paste the current Vezru extension folder path')).Path
$backup = Join-Path $env:USERPROFILE ("Vezru-extension-backup-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $backup | Out-Null
Copy-Item -Path (Join-Path $currentExtension '*') -Destination $backup -Recurse -Force
$nativeInstall = Join-Path $env:LOCALAPPDATA 'Vezru\NativeHost'
if (Test-Path -LiteralPath $nativeInstall) { Copy-Item -LiteralPath $nativeInstall -Destination (Join-Path $backup 'NativeHost') -Recurse -Force }
Copy-Item -Path (Join-Path $package 'extension\*') -Destination $currentExtension -Recurse -Force
```

Check the saved ID in `chrome://extensions`, then preview host installation. Use the same ID from that page. The register command preserves the configured queue, staging, destination and approved folder paths, and refuses a different saved extension ID.

```powershell
$extensionId = (Read-Host 'Paste the existing 32-letter Chrome extension ID').Trim()
.\tools\windows\vezru.ps1 -Action Register -ExtensionId $extensionId -WhatIf
```

Review the preview. If the host package path and same ID are correct, run the command again without `-WhatIf`, then click **Reload** for Vezru on `chrome://extensions`. Open Mini and confirm the connection indicator is online. Turning **Save data** off selects validated adaptive ranges through the existing native host; the setting is on by default. The hosted 0.4.0 `vezru.exe` can also be used directly for CLI tests.

To roll back, restore the extension files from `$backup` into the same loaded folder and click **Reload**. If the native host was already installed, its backup is in `$backup\NativeHost`; copy those saved files back into `%LOCALAPPDATA%\Vezru\NativeHost`. The registry manifest points to that stable per-user host path. Do not run `Unregister` for rollback because it removes registration. No owner registration or live-profile change was performed during M4.6.

For public Internet measurements, use `tools\bench\public-internet.ps1` only after choosing a trusted direct URL and explicit byte budget. The script requires `-ConfirmDataUse`; it is separate from local automated tests.

```powershell
cargo run -p vezru-cli -- --help
cargo run -p vezru-cli -- get --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

## Windows benchmark toolkit

For guided local performance, recovery, resource, and package checks, run `.\tools\windows\benchmark.ps1` from this repository. It opens a menu; use `-Help` for reproducible non-interactive commands. Quick and AllLocal use loopback fixtures only. Real Internet tests require an explicit URL, cumulative byte budget, and confirmation. Session reports and raw samples are kept under ignored `artifacts\benchmarks\runs`; see [benchmark instructions and current evidence](docs/benchmarks.md).
