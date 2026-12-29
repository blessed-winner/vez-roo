# Vezru · Milestone 1

Vezru is a Windows-first download manager with a Rust CLI and reusable HTTP engine. The persistent Windows queue supports safe resume. See the [PowerShell resume exercise](docs/resume-demo.md) for the 70% disconnect and changed-source checks.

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

The one-off `get` command discards staged bytes on ordinary failures. After an abrupt stop, an orphaned one-off job folder can remain. Persistent queue jobs use `.vezru-queue-*` folders. Use `queue discard ID` to clear one of those jobs.

If an HTTP/1 response has no explicit framing and the server closes the connection, Vezru keeps the bytes as `payload.part` and reports their location. Retry with a trusted SHA-256 to verify a new transfer, or discard the unverified job directory.

Use a local NTFS destination for the Windows build. Vezru passes the intended filename and source to Windows Attachment Services before publishing and follows Windows origin marking policy. For a direct internet download, inspect an origin mark with `Get-Content -LiteralPath 'SAVED_FILE_PATH' -Stream Zone.Identifier`. The loopback fixture's zone can differ from an internet source. The CLI accepts local test URLs. The later Chrome interface will default to public HTTP(S) destinations with a separate fixture mode.

## Useful commands

```powershell
cargo run -p vezru-cli -- --help
cargo run -p vezru-cli -- get --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```
