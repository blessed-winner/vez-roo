# Milestone 2 PowerShell check

Open two PowerShell windows in the `Vezru` directory. Build once with `cargo build --release --locked --workspace`.

## Terminal 1

```powershell
$vezru = (Resolve-Path .\target\release\vezru.exe).Path
& $vezru resume-fixture
```

Keep this window open. Both fixture URLs advertise a 10 MiB file. On the first request to each URL the server sends 7 MiB and closes the connection. The stable URL continues to serve the original file. The changed URL serves a different file of the same size on the next request. The fixture prints both final SHA-256 values.

## Terminal 2

Start with an isolated queue and destination.

```powershell
$vezru = (Resolve-Path .\target\release\vezru.exe).Path
$vezruDemo = Join-Path $env:TEMP ("Vezru-M2-Demo-" + [guid]::NewGuid().ToString("N"))
$vezruState = Join-Path $vezruDemo 'queue'
$vezruFiles = Join-Path $vezruDemo 'files'
$stableUrl = (Read-Host 'Paste Stable URL').Trim()
$stableHash = (Read-Host 'Paste Stable SHA-256').Trim()
& $vezru queue "--state-dir=$vezruState" add $stableUrl "--dir=$vezruFiles" "--sha256=$stableHash"
Get-ChildItem -LiteralPath $vezruFiles -Force -Recurse
& $vezru queue "--state-dir=$vezruState" run --once
Get-ChildItem -LiteralPath $vezruFiles -Force -Recurse
```

Job 1 should show `Attention` and `Durable: 7340032 / 10485760`. Both folder listings should be empty, including hidden entries. `--once` makes one attempt per eligible job so you can inspect the interruption before Vezru retries.

```powershell
& $vezru queue "--state-dir=$vezruState" resume 1
& $vezru queue "--state-dir=$vezruState" run --once
(Get-FileHash -LiteralPath (Join-Path $vezruFiles 'stable.bin') -Algorithm SHA256).Hash -eq $stableHash
```

Expect `Complete`, `Reused: 7340032`, `Fetched this attempt: 3145728`, `Checksum matched`, and `True` from PowerShell.

## Repeat with the changed source

```powershell
$changedUrl = (Read-Host 'Paste Changed URL').Trim()
$changedHash = (Read-Host 'Paste Changed final SHA-256').Trim()
& $vezru queue "--state-dir=$vezruState" add $changedUrl "--dir=$vezruFiles" "--sha256=$changedHash"
& $vezru queue "--state-dir=$vezruState" run --once
& $vezru queue "--state-dir=$vezruState" resume 2
& $vezru queue "--state-dir=$vezruState" run --once
(Get-FileHash -LiteralPath (Join-Path $vezruFiles 'changed.bin') -Algorithm SHA256).Hash -eq $changedHash
```

Job 2 first stops at 7,340,032 durable bytes. On resume the server sends a full response for the changed file. Vezru starts from byte zero and reports `Reused: 0`, `Fetched this attempt: 10485760`, and `Checksum matched`. PowerShell should print `True` for the new file. Stop Terminal 1 with Ctrl+C. To repeat the exercise, restart the fixture and create a fresh temporary queue.

## Queue controls

- The normal `queue run` retries eligible failures with a bounded backoff. It exits when no jobs are runnable or waiting for automatic retry.
- `queue run --interactive` accepts `pause ID` or `cancel ID` in that same window. A pause drains writes and remembers its state. Cancel keeps staged bytes until `discard ID`.
- Between runs, use `pause ID`, `resume ID`, `retry ID`, `restart ID`, `cancel ID`, `discard ID`, and `replace-link ID URL`. Retry preserves coverage for validation. Restart explicitly releases it. Use `--sha256` with a replacement link if you have the expected checksum for that link. These commands also work without the `queue` prefix.
- `clear-history` clears completed records. The completed files stay where they were saved.

## Forced termination and offline saving

From the `Vezru` directory, run the synthetic Windows checks against the release binary and engine. They use only disposable destinations and queues.

```powershell
python -I tools/bench/interrupt.py $vezru --repetitions 1
python -I tools/bench/interrupt.py $vezru --pause --repetitions 1
cargo test --locked --offline -p vezru-engine durable_complete_body_finishes_with_source_offline -- --nocapture
cargo test --locked --offline -p vezru-engine publishing_recovery_checks_identity_even_when_unrelated_bytes_match -- --nocapture
```

The offline test starts from a simulated process interruption after the body-complete record is durable. The source points at a closed loopback port. The publication test creates an unrelated same-content file and verifies it is left in place. These checks do not simulate physical power loss or verify USB media.
