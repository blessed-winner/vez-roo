# Vezru

Vezru is a Windows download manager with a Rust CLI and a persistent queue. See the [PowerShell resume exercise](docs/resume-demo.md) for the 70% disconnect and changed-source checks.

The [in-process engine interface](docs/engine-interface.md) describes the prepared API and security boundary for a future browser adapter.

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

If a release executable is already available, start it with `fixture` in Terminal 1 and replace `cargo run -p vezru-cli --` in Terminal 2 with the PowerShell invocation of that executable. The latest Windows verification build is at `$env:TEMP\vezru-target-m1\release\vezru.exe`.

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

```powershell
cargo run -p vezru-cli -- --help
cargo run -p vezru-cli -- get --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```
