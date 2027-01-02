[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SourceSamples,
    [Parameter(Mandatory)][string]$OutputPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$source = [IO.Path]::GetFullPath($SourceSamples)
$output = [IO.Path]::GetFullPath($OutputPath)
if (!(Test-Path -LiteralPath $source -PathType Leaf)) { throw 'Resident sample source is missing.' }
if (Test-Path -LiteralPath $output) { throw 'Refusing to overwrite existing monitor evidence.' }
New-Item -ItemType File -Path $output | Out-Null
$lastPid = $null
while ($true) {
    $line = Get-Content -LiteralPath $source -Tail 1
    if (!$line) { Start-Sleep -Seconds 2; continue }
    $sample = $line | ConvertFrom-Json
    $lastPid = [int]$sample.process_id
    $process = Get-Process -Id $lastPid -ErrorAction SilentlyContinue
    if ($process) {
        $record = [ordered]@{
            sample_timestamp_utc = [DateTime]::UtcNow.ToString('o')
            host_process_id = $lastPid
            elapsed_seconds = $sample.elapsed_seconds
            cpu_seconds = $process.CPU
            working_set_bytes = $process.WorkingSet64
            private_commit_bytes = $process.PrivateMemorySize64
            handle_count = $process.HandleCount
            thread_count = $process.Threads.Count
            queue_responsive = $sample.queue_responsive
            completed_downloads = $sample.completed_downloads
        }
        [IO.File]::AppendAllText($output, (($record | ConvertTo-Json -Compress) + [Environment]::NewLine), [Text.UTF8Encoding]::new($false))
    }
    if ([double]$sample.elapsed_seconds -ge 1800) { break }
    if (!$process) { throw 'Resident host exited before reaching the 30-minute measurement boundary.' }
    Start-Sleep -Seconds 10
}
