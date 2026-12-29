# Vezru · Milestone 1

Vezru is a Windows-first download manager. This milestone is a Rust CLI and a reusable HTTP engine; Chrome integration and resumable jobs come later.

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

Terminal 2 (replace the URL and hash with the values printed in Terminal 1):

```powershell
cargo run -p vezru-cli -- get 'http://127.0.0.1:PORT/vezru-fixture.bin' --dir "$env:USERPROFILE\Downloads\Vezru Test" --sha256 'PASTE_64_CHARACTER_SHA256_HERE'; Get-FileHash "$env:USERPROFILE\Downloads\Vezru Test\vezru-fixture.bin" -Algorithm SHA256
```

The CLI should report 1,048,576 bytes and the saved path. `Get-FileHash` should show the same SHA-256 the fixture printed. If that filename already exists, Vezru keeps it and saves as `vezru-fixture (2).bin` (or the next available number); update the `Get-FileHash` path accordingly. Stop the fixture with Ctrl+C.

For a real direct file URL, omit `--sha256` if you do not have a trusted expected digest. A computed digest is only a fingerprint unless it matches an independently supplied expected digest. A regular video webpage is not a direct MP4 URL; video page extraction is a later milestone.

## Useful commands

```powershell
cargo run -p vezru-cli -- --help
cargo run -p vezru-cli -- get --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```
