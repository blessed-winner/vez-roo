[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Url,
    [Parameter(Mandatory)][ValidateRange(1, 9223372036854775807)][long]$MaxBytes,
    [ValidateSet('Serial','Adaptive')][string]$TransferMode = 'Serial',
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256,
    [string]$VezruPath = (Join-Path $PSScriptRoot '../../target/release/vezru.exe'),
    [string]$ResultPath = (Join-Path $PSScriptRoot '../../artifacts/benchmarks/runs/public-internet-results.jsonl'),
    [switch]$ConfirmDataUse
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $ConfirmDataUse) {
    throw "This opt-in test can accept up to $MaxBytes payload bytes from a public server. Review the URL and rerun with -ConfirmDataUse."
}

try { $uri = [Uri]$Url } catch { throw 'Provide a valid public HTTP or HTTPS direct-file URL.' }
if ($uri.Scheme -notin @('http','https') -or $uri.UserInfo) {
    throw 'Use a credential-free HTTP or HTTPS URL. Vezru applies its public destination checks to the URL and redirects.'
}
$engine = [IO.Path]::GetFullPath($VezruPath)
if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
    throw "Build the release CLI first. Expected executable: $engine"
}

$root = Join-Path ([IO.Path]::GetTempPath()) ('Vezru-Public-Benchmark-' + [Guid]::NewGuid().ToString('N'))
$state = Join-Path $root 'state'
$destination = Join-Path $root 'files'
New-Item -ItemType Directory -Path $root | Out-Null
New-Item -ItemType Directory -Path $state,$destination | Out-Null
[IO.File]::WriteAllText((Join-Path $root 'owner.json'),(@{tool='VezruPublicBenchmark';schema=1;createdUtc=[DateTime]::UtcNow.ToString('o')} | ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
$available = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($root)).AvailableFreeSpace
if ($available -lt ($MaxBytes + 64MB)) {
    Remove-Item -LiteralPath $root -Recurse -Force
    throw 'The temporary drive does not have enough free space for this explicit byte budget and queue overhead.'
}

$arguments = @('--state-dir', $state, 'get', $Url, '--dir', $destination,
               '--max-bytes', [string]$MaxBytes,
               '--transfer-mode', $TransferMode.ToLowerInvariant(), '--once')
if ($Sha256) { $arguments += @('--sha256', $Sha256.ToLowerInvariant()) }
$clock = [Diagnostics.Stopwatch]::StartNew()
$previousErrorPreference = $ErrorActionPreference
try {
    # Vezru deliberately writes progress notifications to stderr. Windows
    # PowerShell can wrap that stream as NativeCommandError; capture it as
    # output and decide from the executable's actual exit code instead.
    $ErrorActionPreference = 'Continue'
    $result = & $engine @arguments 2>&1
    $exitCode = $LASTEXITCODE
}
finally { $ErrorActionPreference = $previousErrorPreference }
$clock.Stop()
if ($exitCode -ne 0) {
    $diagnostic = (($result | Out-String) -replace [regex]::Escape($Url), '[url redacted]' -replace '(?i)https?://[^\s"''<>]+', '[url redacted]').Trim()
    throw "Vezru exited with code $exitCode. Redacted diagnostic: $diagnostic. The isolated queue was retained for review at $root; inspect it without sharing the URL or private response details."
}

$files = @(Get-ChildItem -LiteralPath $destination -File)
if ($files.Count -ne 1) {
    throw "Expected one completed file in the isolated destination. The benchmark directory was retained at $root."
}
$file = $files[0]
if ($file.Length -gt $MaxBytes) { throw 'The completed file exceeded the explicit payload budget.' }
$digest = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
if ($Sha256 -and $digest -ne $Sha256.ToLowerInvariant()) {
    throw 'Independent checksum verification did not match the supplied checksum.'
}
$version = (& $engine --version | Out-String).Trim()
$record = [ordered]@{
    kind = 'public-internet-opt-in'
    app = $version
    transferMode = $TransferMode.ToLowerInvariant()
    payloadBytes = $file.Length
    budgetBytes = $MaxBytes
    secondsThroughPublication = [Math]::Round($clock.Elapsed.TotalSeconds,3)
    usefulMiBPerSecond = [Math]::Round(($file.Length / 1MB) / $clock.Elapsed.TotalSeconds,3)
    independentlyVerifiedSha256 = $digest
    expectedChecksumProvided = [bool]$Sha256
    urlRecorded = $false
    observedAtUtc = [DateTime]::UtcNow.ToString('o')
}
$resultPath = [IO.Path]::GetFullPath($ResultPath)
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $resultPath) | Out-Null
[IO.File]::AppendAllText($resultPath,(($record | ConvertTo-Json -Compress) + [Environment]::NewLine),[Text.UTF8Encoding]::new($false))
$record | ConvertTo-Json -Depth 4
$owned = Get-Content -Raw -LiteralPath (Join-Path $root 'owner.json') | ConvertFrom-Json
if ($owned.tool -ne 'VezruPublicBenchmark' -or $owned.schema -ne 1) { throw 'Temporary benchmark ownership check failed; retaining the directory.' }
$children = @(Get-ChildItem -LiteralPath $root -Force -Recurse)
if ($children | Where-Object { ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 }) {
    throw 'Temporary benchmark directory contains a reparse point; retaining it for review.'
}
$canonicalTemp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
$canonicalRoot = [IO.Path]::GetFullPath($root)
if (!$canonicalRoot.StartsWith($canonicalTemp,[StringComparison]::OrdinalIgnoreCase)) { throw 'Temporary benchmark path escaped the system temporary directory.' }
Remove-Item -LiteralPath $canonicalRoot -Recurse -Force
