[CmdletBinding()]
param(
    [ValidateSet('Quick','Full','LargeFiles','Resources','Disk','Recovery','Adaptive','AdaptiveIntelligence','RollingScheduler','GlobalCoordination','Task23Acceptance','Integration','Internet','Competitive','Stability','Report','Compare','AllLocal','Clean')]
    [string]$Suite,
    [ValidateRange(1,100)][int]$Repetitions = 5,
    [ValidateSet('Serial','Adaptive','Both')][string]$Modes = 'Both',
    [int[]]$SizesMiB,
    [ValidateRange(1,1440)][int]$DurationMinutes = 5,
    [string]$OutputDirectory,
    [ValidateRange(1,9223372036854775807)][long]$DataBudgetBytes,
    [string]$Baseline,
    [string]$ExecutablePath,
    [string]$BaselineExecutablePath,
    [ValidateSet('Default','LowImpact','Extended')][string]$Profile = 'Default',
    [ValidateRange(0,2147483647)][int]$Seed = 406,
    [switch]$DryRun,
    [switch]$KeepFailedArtifacts,
    [switch]$OpenReport,
    [string]$Url,
    [string]$Sha256,
    [ValidateSet('Run','New','Resume','Status','Report')][string]$AcceptanceAction = 'Run',
    [string]$AcceptanceSession,
    [switch]$ConfirmDataUse,
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -Scope Global -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
$script:interactiveMode = -not [bool]$Suite
$project = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$python = (Get-Command python -ErrorAction Stop).Source
$node = (Get-Command node -ErrorAction SilentlyContinue)
$cargo = (Get-Command cargo -ErrorAction SilentlyContinue)
$suiteNames = @('Quick','Full','LargeFiles','Resources','Disk','Recovery','Adaptive','AdaptiveIntelligence','RollingScheduler','GlobalCoordination','Task23Acceptance','Integration','Internet','Competitive','Stability','Report','Compare','AllLocal','Clean')

function Show-Help {
    @'
Vezru Windows Performance & Reliability Validation

Usage:
  .\tools\windows\benchmark.ps1                 Open the interactive menu
  .\tools\windows\benchmark.ps1 -Suite Quick
  .\tools\windows\benchmark.ps1 -Suite Full -Repetitions 5
  .\tools\windows\benchmark.ps1 -Suite LargeFiles -SizesMiB 64,128,256,512,1024
  .\tools\windows\benchmark.ps1 -Suite AdaptiveIntelligence -Repetitions 5
  .\tools\windows\benchmark.ps1 -Suite RollingScheduler -Repetitions 5
  .\tools\windows\benchmark.ps1 -Suite GlobalCoordination -Repetitions 5
  .\tools\windows\benchmark.ps1 -Suite Task23Acceptance
  .\tools\windows\benchmark.ps1 -Suite Task23Acceptance -AcceptanceAction New
  .\tools\windows\benchmark.ps1 -Suite Task23Acceptance -AcceptanceAction Resume -AcceptanceSession <session-id>
  .\tools\windows\benchmark.ps1 -Suite Task23Acceptance -AcceptanceAction Status -AcceptanceSession <session-id>
  .\tools\windows\benchmark.ps1 -Suite Task23Acceptance -AcceptanceAction Report -AcceptanceSession <session-id>
  .\tools\windows\benchmark.ps1 -Suite GlobalCoordination -ExecutablePath <baseline-or-candidate.exe> -Repetitions 5
  .\tools\windows\benchmark.ps1 -Suite GlobalCoordination -BaselineExecutablePath <task1.exe> -ExecutablePath <task2.exe> -Repetitions 5
  .\tools\windows\benchmark.ps1 -Suite Resources
  .\tools\windows\benchmark.ps1 -Suite Recovery
  .\tools\windows\benchmark.ps1 -Suite AllLocal -DryRun
  .\tools\windows\benchmark.ps1 -Suite Report -Baseline <summary.json>
  .\tools\windows\benchmark.ps1 -Suite Compare -Baseline <summary.json>
  .\tools\windows\benchmark.ps1 -Suite Internet -Url <trusted direct URL> -DataBudgetBytes 104857600 -ConfirmDataUse
  .\tools\windows\benchmark.ps1 -Suite Clean -DryRun

Generated data is written under artifacts\benchmarks. Internet tests require
an explicit URL, byte budget and -ConfirmDataUse. No suite changes registration,
Chrome settings, power settings or production queue data.

Exit codes: 0 passed; 1 validation failure; 2 partial/skipped; 3 blocked or
missing explicit authorization; 4 invalid invocation or unsafe preflight.
'@ | Write-Output
}

if ($Help) { Show-Help; exit 0 }

if ($Suite -eq 'Task23Acceptance') {
    $runner = Join-Path $project 'tools\bench\acceptance.py'
    if ($AcceptanceAction -eq 'New') {
        & $python -I $runner new
        exit $LASTEXITCODE
    }
    $session = $AcceptanceSession
    if (-not $session -and $AcceptanceAction -in @('Status','Report','Resume')) {
        Write-Error 'An acceptance session ID is required for this action.'
        exit 3
    }
    if (-not $session) {
        $session = (& $python -I $runner new | Out-String).Trim()
        if ($LASTEXITCODE) { exit 3 }
        Write-Output "Created acceptance session $session"
    }
    $action = if ($AcceptanceAction -eq 'Run') { 'run' } else { $AcceptanceAction.ToLowerInvariant() }
    & $python -I $runner $action $session
    exit $LASTEXITCODE
}

function Get-EnvironmentRecord {
    $os = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue
    $cpu = Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0' -ErrorAction SilentlyContinue
    $root = [IO.Path]::GetPathRoot([IO.Path]::GetTempPath())
    $drive = [IO.DriveInfo]::new($root)
    $rust = if ($cargo) { (& rustc -V 2>$null | Out-String).Trim() } else { 'unavailable' }
    $revision = (& git -C $project rev-parse HEAD 2>$null | Out-String).Trim()
    $dirty = [bool]((& git -C $project status --porcelain 2>$null | Out-String).Trim())
    $memory = $null
    if (-not ('VezruBench.MemoryStatus' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace VezruBench {
  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Auto)]
  public class MEMORYSTATUSEX {
    public uint dwLength = (uint)Marshal.SizeOf(typeof(MEMORYSTATUSEX));
    public uint dwMemoryLoad;
    public ulong ullTotalPhys, ullAvailPhys, ullTotalPageFile, ullAvailPageFile;
    public ulong ullTotalVirtual, ullAvailVirtual, ullAvailExtendedVirtual;
  }
  public static class MemoryStatus {
    [DllImport("kernel32.dll", CharSet=CharSet.Auto, SetLastError=true)]
    public static extern bool GlobalMemoryStatusEx([In, Out] MEMORYSTATUSEX status);
    public static MEMORYSTATUSEX Read() { var s = new MEMORYSTATUSEX(); return GlobalMemoryStatusEx(s) ? s : null; }
  }
}
'@
    }
    try { $memory = [VezruBench.MemoryStatus]::Read() } catch {}
    $osCaption = if ($os) { "Windows $($os.DisplayVersion) build $($os.CurrentBuildNumber)" } else { [Environment]::OSVersion.VersionString }
    $power = 'unmeasured'
    try { $power = (Get-CimInstance -Namespace root\wmi -ClassName BatteryStatus -ErrorAction Stop | Select-Object -First 1).PowerOnline } catch {}
    return [ordered]@{
        windows_version = $osCaption
        architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
        cpu_model = if ($cpu) { ([string]$cpu.ProcessorNameString).Trim() } else { 'unavailable' }
        logical_cpu_count = [Environment]::ProcessorCount
        total_physical_memory_bytes = if ($memory) { [long]$memory.ullTotalPhys } else { $null }
        available_physical_memory_bytes = if ($memory) { [long]$memory.ullAvailPhys } else { $null }
        benchmark_volume_filesystem = $drive.DriveFormat
        benchmark_volume_free_bytes = $drive.AvailableFreeSpace
        storage_device_type = 'unmeasured'
        power_online = $power
        rustc = $rust
        cargo = if ($cargo) { (& cargo -V | Out-String).Trim() } else { 'unavailable' }
        chrome = 'unmeasured unless disposable smoke test runs'
        idm = 'unmeasured; no install or activation performed'
        physical_disk_io = 'unmeasured; process counters only'
    }
}

function Get-ReleaseExe {
    $path = if ($ExecutablePath) { (Resolve-Path -LiteralPath $ExecutablePath -ErrorAction Stop).Path } else { Join-Path $project 'target\release\vezru.exe' }
    if (!$ExecutablePath -and !(Test-Path -LiteralPath $path -PathType Leaf)) {
        if (!$cargo) { throw 'Cargo is required to build the Release CLI.' }
        Write-Host 'Building the existing Release workspace into target\release...' -ForegroundColor Cyan
        Push-Location $project
        try { & cargo build --release --locked --workspace; if ($LASTEXITCODE) { throw 'Release build failed.' } }
        finally { Pop-Location }
    }
    $item = Get-Item -LiteralPath $path
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'Release executable is a reparse point; refusing to benchmark it.' }
    $version = (& $path --version | Out-String).Trim()
    if (!$version.StartsWith('vezru 0.4.1')) { throw "Expected the current 0.4.1 Release CLI, found: $version" }
    return $path
}

function Write-Session {
    if ($script:startedClock) { $script:session.elapsed_seconds=[Math]::Round($script:startedClock.Elapsed.TotalSeconds,3) }
    $json = $script:session | ConvertTo-Json -Depth 20
    $tmp = "$($script:summaryPath).tmp"
    [IO.File]::WriteAllText($tmp, $json, [Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $tmp -Destination $script:summaryPath -Force
    if ($script:session.samples.Count) {
        $csvRows = foreach ($sample in $script:session.samples) { [pscustomobject]$sample }
        $csvRows | Export-Csv -LiteralPath $script:csvPath -NoTypeInformation -Encoding utf8
    }
}

function Add-Case([string]$Name,[string]$Status,[string]$Message,[string]$Integrity = 'not-applicable') {
    $script:session.cases += [ordered]@{ name=$Name; status=$Status.ToLowerInvariant(); message=$Message; integrity=$Integrity }
    if ($Status -eq 'blocked') { $script:blockedCount++ }
    if ($Status -in @('skipped','inconclusive','unmeasured')) { $script:partialCount++ }
    $color = 'Yellow'
    if ($Status -eq 'passed') { $color = 'Green' }
    elseif ($Status -eq 'failed') { $color = 'Red' }
    Write-Host ("[{0}] {1} - {2}" -f $Status.ToUpperInvariant(),$Name,$Message) -ForegroundColor $color
    Write-Session
}

function Invoke-Loopback([string]$Name,[int]$MiB,[int]$Count,[string[]]$Extra = @(),[long]$Bytes = 0) {
    if (($Bytes -le 0 -and $MiB -lt 1) -or $Count -lt 1) { Add-Case $Name 'skipped' 'Non-positive workload.'; return }
    $payloadBytes = if ($Bytes -gt 0) { $Bytes } else { [long]$MiB * 1MB }
    $estimated = $payloadBytes * $Count * 2 + 512MB
    $free = [IO.DriveInfo]::new([IO.Path]::GetPathRoot([IO.Path]::GetTempPath())).AvailableFreeSpace
    if ($free -lt $estimated) { Add-Case $Name 'blocked' "Needs about $([math]::Ceiling($estimated/1GB)) GiB free for the harness; found $([math]::Floor($free/1GB)) GiB."; return }
    if ($DryRun) { Add-Case $Name 'skipped' "Dry run: would test ${MiB} MiB, $Count measured repetition(s), Release, loopback only."; return }
    $modeArgs = if ($Modes -eq 'Both') { @('--compare-modes') } else { @('--transfer-mode',$Modes.ToLowerInvariant()) }
    $sizeArgs = if ($Bytes -gt 0) { @('--size-bytes',[string]$Bytes) } else { @('--mib',[string]$MiB) }
    $pythonArgs = @('-I',(Join-Path $project 'tools\bench\loopback.py'),$script:exe) + $sizeArgs + @('--repetitions',[string]$Count,'--warmup-repetitions','1') + $modeArgs + @('--scenario',$Name,'--raw-jsonl',$script:rawPath) + $Extra
    if ($script:activeSuite -in @('AdaptiveIntelligence','RollingScheduler','GlobalCoordination')) {
        $pythonArgs += @('--adaptive-trace','--decision-jsonl',(Join-Path $script:sessionDir 'decisions.jsonl'))
    }
    if ($script:activeSuite -eq 'GlobalCoordination') { $pythonArgs += '--coordination-trace' }
    $before = if (Test-Path -LiteralPath $script:rawPath) { @((Get-Content -LiteralPath $script:rawPath)).Count } else { 0 }
    $safeName = $Name -replace '[^A-Za-z0-9._-]','_'
    $caseLog = Join-Path $script:sessionDir ($safeName + '.log')
    Write-Progress -Activity 'Vezru local validation' -Status "$Name / ${MiB} MiB / $Count repetitions" -PercentComplete 20
    try {
        $previousErrorPreference = $ErrorActionPreference
        try {
            $ErrorActionPreference = 'Continue'
            & $python @pythonArgs 2>&1 | Tee-Object -FilePath $caseLog | ForEach-Object {
                $line = [string]$_
                try {
                    $record = $line | ConvertFrom-Json -ErrorAction Stop
                    if ($record.PSObject.Properties['run_seconds']) {
                        $kind = if ($record.measured) { 'trial' } else { 'warm-up' }
                        $mode = [string]$record.transfer_mode
                        $size = [math]::Round([double]$record.payload_bytes / 1MB,1)
                        Write-Host ("  {0} {1} {2}: {3:N1} MiB, {4:N2} s, {5:N1} MiB/s, peak WS {6:N1} MiB" -f $kind,$record.run,$mode,$size,$record.run_seconds,$record.end_to_end_mib_per_second,([double]$record.sampled_peak_working_set_bytes/1MB)) -ForegroundColor DarkGray
                    } else { Write-Host $line -ForegroundColor DarkGray }
                } catch { Write-Host $line -ForegroundColor DarkGray }
            }
        }
        finally {
            $ErrorActionPreference = $previousErrorPreference
        }
        $exit = $LASTEXITCODE
        if ($exit -ne 0) { $detail=(Get-Content -LiteralPath $caseLog -Raw -ErrorAction SilentlyContinue).Trim(); if ($detail.Length -gt 1400) { $detail=$detail.Substring(0,1400) }; Add-Case $Name 'failed' "Benchmark process exited $exit. $detail"; $script:failureCount++; return }
        $all = @(Get-Content -LiteralPath $script:rawPath | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
        $new = @($all | Select-Object -Skip $before)
        foreach ($sample in $new) {
            if ($script:activeSuite -in @('AdaptiveIntelligence','RollingScheduler','GlobalCoordination') -and
                $sample.measured -and $sample.transfer_mode -eq 'adaptive' -and
                $sample.effective_mode -eq 'adaptive-parallel' -and
                [int]$sample.adaptive_decision_count -lt 1) {
                Add-Case $Name 'failed' "Adaptive range transfer had no decision telemetry (trial $($sample.trial_id))."
                $script:failureCount++
                return
            }
            if ($script:activeSuite -eq 'GlobalCoordination' -and $sample.measured -and
                $sample.transfer_mode -eq 'adaptive' -and $sample.jobs -gt 1 -and
                $script:session.build_fingerprint -ne '8794baf6443545406a49cca6eafd5f7f3d2ec627f185a81a3c054b30a1c3ab0b' -and
                [int]$sample.coordination_event_count -lt 1) {
                Add-Case $Name 'failed' "Multi-job adaptive trial had no coordinator events (trial $($sample.trial_id))."
                $script:failureCount++
                return
            }
            $row = [ordered]@{ suite=$script:activeSuite; scenario=$Name; integrity='passed' }
            foreach ($property in $sample.PSObject.Properties) { $row[$property.Name] = $property.Value }
            $script:session.samples += $row
        }
        Write-Session
        $measured = @($new | Where-Object { $_.measured }).Count
        if ($measured -lt 1) { Add-Case $Name 'inconclusive' 'No measured samples were emitted.'; $script:partialCount++ }
        else { Add-Case $Name 'passed' "$measured measured sample(s); harness independently verified final SHA-256." 'passed' }
    } catch {
        Add-Case $Name 'failed' $_.Exception.Message
        $script:failureCount++
    } finally { Write-Progress -Activity 'Vezru local validation' -Completed }
}

function Invoke-Process([string]$Name,[string]$File,[string[]]$Arguments,[switch]$Optional) {
    if (!(Test-Path -LiteralPath $File -PathType Leaf)) { Add-Case $Name 'blocked' "Required executable was not found: $File"; $script:partialCount++; return }
    if ($DryRun) { Add-Case $Name 'skipped' ("Dry run: would execute " + [IO.Path]::GetFileName($File)); return }
    try {
        $safeName = $Name -replace '[^A-Za-z0-9._-]','_'
        $previousNativeRoot = $env:VEZRU_TEST_ROOT
        $previousErrorPreference = $ErrorActionPreference
        # Fixture tools create uniquely owned children under the OS temp path.
        # Using the report directory as their temp root makes Attachment
        # Services reject its staged local path on this Windows host.
        if ($Name -like '*native-host*') { Remove-Item Env:\VEZRU_TEST_ROOT -ErrorAction SilentlyContinue }
        try {
            # PowerShell can raise NativeCommandError for normal stderr output
            # even when the child exits zero (for example Python unittest).
            # Capture it and judge the tool by its actual process exit code.
            $ErrorActionPreference = 'Continue'
            $output = & $File @Arguments 2>&1 | Out-String -Width 4096
        }
        finally {
            $ErrorActionPreference = $previousErrorPreference
            if ($null -eq $previousNativeRoot) { Remove-Item Env:\VEZRU_TEST_ROOT -ErrorAction SilentlyContinue } else { $env:VEZRU_TEST_ROOT=$previousNativeRoot }
        }
        $exit = $LASTEXITCODE
        [IO.File]::WriteAllText((Join-Path $script:sessionDir ($safeName + '.log')),[string]$output,[Text.UTF8Encoding]::new($false))
        Write-Host ([string]$output) -ForegroundColor DarkGray
        if ($exit -eq 0) {
            foreach ($line in ([string]$output -split "`r?`n")) {
                $text=[string]$line
                if ($text.TrimStart().StartsWith('{')) {
                    try {
                        $record=$text | ConvertFrom-Json
                        $row=[ordered]@{suite=$script:activeSuite;scenario=$Name;measured=$true;integrity='passed'}
                        foreach ($property in $record.PSObject.Properties) { $row[$property.Name]=$property.Value }
                        $script:session.samples += $row
                    } catch {}
                }
            }
            Write-Session
            Add-Case $Name 'passed' 'Isolated test process exited successfully.' 'passed'
        }
        else { Add-Case $Name 'failed' "Isolated test process exited $exit."; $script:failureCount++ }
    } catch {
        $failure = ($_ | Out-String -Width 4096).Trim()
        try { [IO.File]::WriteAllText((Join-Path $script:sessionDir ($safeName + '.log')),$failure,[Text.UTF8Encoding]::new($false)) } catch {}
        Add-Case $Name 'failed' $failure
        $script:failureCount++
    }
}

function Invoke-Report([string]$Summary = $script:summaryPath,[string]$BaselinePath) {
    if (!(Test-Path -LiteralPath $Summary)) { throw "Summary JSON not found: $Summary" }
    $args = @('-I',(Join-Path $project 'tools\bench\report.py'),$Summary)
    if ($BaselinePath) { $args += @('--baseline',$BaselinePath) }
    if ($OpenReport) { $args += '--open' }
    $hasSession = $null -ne (Get-Variable -Scope Script -Name session -ErrorAction SilentlyContinue)
    $isCurrentSession = $hasSession -and $Summary -eq $script:summaryPath
    if ($isCurrentSession) { $script:session.report_status='generating'; Write-Session }
    $reportOutput = & $python @args
    if ($LASTEXITCODE -ne 0) {
        if ($isCurrentSession) { $script:session.report_status='failed'; Write-Session }
        throw 'HTML report generation failed.'
    }
    if ($isCurrentSession) {
        $script:session.report_status='passed'
        Write-Session
        # Re-render with the final presentation status; report generation itself
        # is not a test case and therefore cannot change validation totals.
        $reportOutput = & $python @args
        if ($LASTEXITCODE -ne 0) { $script:session.report_status='failed'; Write-Session; throw 'Final HTML report refresh failed.' }
    }
    Write-Host ([string]$reportOutput)
    Write-Host 'Generated a self-contained report beside the selected session.' -ForegroundColor Green
}

function Invoke-IntegrationTests {
    $testPackage = Join-Path $script:sessionDir 'package'
    $oldOffline = $env:CARGO_NET_OFFLINE
    $oldPreference = $ErrorActionPreference
    $env:CARGO_NET_OFFLINE = 'true'
    $ErrorActionPreference = 'Continue'
    try {
        $packageOutput = & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $project 'tools\windows\vezru.ps1') -Action Build -PackageRoot $testPackage 2>&1 | Out-String -Width 4096
        $packageExit = $LASTEXITCODE
        [IO.File]::WriteAllText((Join-Path $script:sessionDir 'isolated-package-build.log'),[string]$packageOutput,[Text.UTF8Encoding]::new($false))
        if ($packageExit) { throw "Isolated 0.4.1 package build exited $packageExit. $($packageOutput.Trim())" }
        $manifestPath = Join-Path $testPackage 'extension\manifest.json'
        $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
        if ($manifest.version -ne '0.4.1') { throw "Unexpected extension package version $($manifest.version)." }
        $packageBytes = (Get-ChildItem -LiteralPath $testPackage -File -Recurse | Measure-Object Length -Sum).Sum
        $script:session.package_files=(Get-ChildItem -LiteralPath $testPackage -File -Recurse).Count
        $script:session.package_bytes=$packageBytes
        Add-Case 'Isolated production package' 'passed' "Version 0.4.1; $($script:session.package_files) files; $packageBytes bytes. Existing packages were untouched." 'passed'
    } catch { Add-Case 'Isolated production package' 'failed' $_.Exception.Message; $script:failureCount++ }
    finally {
        if ($null -eq $oldOffline) { Remove-Item Env:\CARGO_NET_OFFLINE -ErrorAction SilentlyContinue } else { $env:CARGO_NET_OFFLINE=$oldOffline }
        $ErrorActionPreference = $oldPreference
    }

    if ($node -and (Test-Path -LiteralPath (Join-Path $testPackage 'extension\manifest.json'))) {
        $oldExtension = $env:VEZRU_TEST_EXTENSION
        $oldOutput = $env:VEZRU_TEST_OUTPUT
        $env:VEZRU_TEST_EXTENSION = Join-Path $testPackage 'extension'
        $env:VEZRU_TEST_OUTPUT = Join-Path $script:sessionDir 'chrome-smoke'
        try { Invoke-Process 'Disposable packaged Chrome smoke' $node.Source @((Join-Path $project 'tools\visual\extension-smoke.mjs')) }
        finally {
            if ($null -eq $oldExtension) { Remove-Item Env:\VEZRU_TEST_EXTENSION -ErrorAction SilentlyContinue } else { $env:VEZRU_TEST_EXTENSION=$oldExtension }
            if ($null -eq $oldOutput) { Remove-Item Env:\VEZRU_TEST_OUTPUT -ErrorAction SilentlyContinue } else { $env:VEZRU_TEST_OUTPUT=$oldOutput }
        }
    } else { Add-Case 'Disposable packaged Chrome smoke' 'blocked' 'Node.js or the isolated package is unavailable.' }

    if ($cargo) {
        Push-Location $project
        $oldOffline=$env:CARGO_NET_OFFLINE
        $env:CARGO_NET_OFFLINE='true'
        try {
            & cargo build --release --locked -p vezru-host
            if ($LASTEXITCODE) { throw 'Production host build failed.' }
            $prod=Join-Path $project 'target\release\vezru-host.exe'
            & cargo build --release --locked -p vezru-host --features fixture-harness
            if ($LASTEXITCODE) { throw 'Fixture host build failed.' }
            $fixture=Join-Path $script:sessionDir 'vezru-host-fixture.exe'
            Copy-Item -LiteralPath (Join-Path $project 'target\release\vezru-host.exe') -Destination $fixture -Force
            & cargo build --release --locked -p vezru-host
            if ($LASTEXITCODE) { throw 'Restoring production host build failed.' }
            Invoke-Process 'Isolated native-host protocol and queue fixture' $python @('-I',(Join-Path $project 'tools\native\verify.py'),$fixture,$prod)
        } catch { Add-Case 'Native host integration' 'failed' $_.Exception.Message; $script:failureCount++ }
        finally { if ($null -eq $oldOffline) { Remove-Item Env:\CARGO_NET_OFFLINE -ErrorAction SilentlyContinue } else { $env:CARGO_NET_OFFLINE=$oldOffline }; Pop-Location }
    } else { Add-Case 'Native host integration' 'blocked' 'Cargo is unavailable.' }
    $script:session.notes += 'Disposable Chrome and isolated native host were used; this is not live owner registration acceptance.'
}

function Invoke-Clean {
    $runsRoot = Join-Path $project 'artifacts\benchmarks\runs'
    if (!(Test-Path -LiteralPath $runsRoot)) { Write-Host 'No toolkit run directory exists.'; return }
    $items = @(Get-ChildItem -LiteralPath $runsRoot -Directory -Force)
    $owned = @()
    foreach ($item in $items) {
        $manifest = Join-Path $item.FullName 'owner.json'
        if ((Test-Path -LiteralPath $manifest -PathType Leaf) -and !(Get-Item -Force -LiteralPath $item.FullName).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            try {
                $owner = Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json
                $tree = @(Get-ChildItem -LiteralPath $item.FullName -Force -Recurse)
                if ($owner.tool -eq 'VezruBenchmarkToolkit' -and $owner.schema -eq 1 -and !($tree | Where-Object { ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 })) { $owned += $item }
            } catch {}
        }
    }
    $bytes = ($owned | ForEach-Object { (Get-ChildItem -LiteralPath $_.FullName -File -Recurse -Force | Measure-Object Length -Sum).Sum } | Measure-Object -Sum).Sum
    Write-Host ("Verified owned session directories: {0}; reclaimable: {1:N2} MiB" -f $owned.Count,([double]$bytes/1MB))
    foreach ($item in $owned) { Write-Host ("  {0}" -f $item.Name) }
    if ($DryRun -or !$owned.Count) { return }
    $answer = Read-Host 'Type CLEAN to remove only these verified toolkit sessions'
    if ($answer -cne 'CLEAN') { Write-Host 'Cancelled; no files removed.'; return }
    $canonicalRoot = [IO.Path]::GetFullPath($runsRoot).TrimEnd('\') + '\'
    foreach ($item in $owned) {
        $full = [IO.Path]::GetFullPath($item.FullName)
        $tree = @(Get-ChildItem -LiteralPath $full -Force -Recurse)
        if (!$full.StartsWith($canonicalRoot,[StringComparison]::OrdinalIgnoreCase) -or (Get-Item -Force -LiteralPath $full).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or ($tree | Where-Object { ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 })) { throw 'Cleanup target escaped the toolkit-owned run directory or contains a reparse point.' }
        Remove-Item -LiteralPath $full -Recurse -Force
    }
    Write-Host 'Verified toolkit sessions removed; reports directory was retained.'
}

function Start-Session([string]$SelectedSuite) {
    $script:activeSuite = $SelectedSuite
    if ($SelectedSuite -eq 'Clean') { Invoke-Clean; return 0 }
    $runsRoot = Join-Path $project 'artifacts\benchmarks\runs'
    $reportsRoot = Join-Path $project 'artifacts\benchmarks\reports'
    New-Item -ItemType Directory -Force -Path $runsRoot,$reportsRoot | Out-Null
    if ($SelectedSuite -in @('Report','Compare')) {
        $candidates = @(Get-ChildItem -LiteralPath $runsRoot -File -Filter 'summary.json' -Recurse -Force | Where-Object {
            try { !(($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) } catch { $false }
        })
        if ($SelectedSuite -eq 'Report') {
            $chosen = if ($Baseline) { (Resolve-Path -LiteralPath $Baseline).Path } else { ($candidates | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1).FullName }
            if (!$chosen) { Write-Error 'No benchmark session exists yet. Run Quick, Full or AllLocal first.'; return 3 }
            Invoke-Report -Summary $chosen
            return 0
        }
        if (!$Baseline -or !(Test-Path -LiteralPath $Baseline -PathType Leaf)) { Write-Error 'Compare requires -Baseline pointing to a previous session summary.json.'; return 3 }
        $baselinePath = (Resolve-Path -LiteralPath $Baseline).Path
        $current = $candidates | Where-Object { $_.FullName -ne $baselinePath } | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        if (!$current) { Write-Error 'No second session is available to compare. Run a new suite first.'; return 3 }
        Invoke-Report -Summary $current.FullName -BaselinePath $baselinePath
        return 0
    }
    $id = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ') + '-' + [Guid]::NewGuid().ToString('N').Substring(0,8)
    $sessionDir = if ($OutputDirectory) { [IO.Path]::GetFullPath($OutputDirectory) } else { Join-Path $runsRoot $id }
    if (Test-Path -LiteralPath $sessionDir) {
        $existing = Get-Item -Force -LiteralPath $sessionDir
        if (!$existing.PSIsContainer -or ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Output directory is a file or reparse point.' }
        if (Get-ChildItem -LiteralPath $sessionDir -Force | Select-Object -First 1) { throw 'Output directory must be empty; refusing to replace existing benchmark data.' }
    } else { New-Item -ItemType Directory -Path $sessionDir | Out-Null }
    $sessionDir = (Resolve-Path -LiteralPath $sessionDir).Path
    if ($sessionDir.StartsWith((Join-Path $project 'artifacts\milestone3').TrimEnd('\'),[StringComparison]::OrdinalIgnoreCase)) { throw 'Refusing to write into the preserved Milestone 3 package.' }
    $script:sessionDir=$sessionDir; $script:summaryPath=Join-Path $sessionDir 'summary.json'; $script:csvPath=Join-Path $sessionDir 'samples.csv'; $script:rawPath=Join-Path $sessionDir 'samples.jsonl'
    $script:tempRoot = Join-Path $sessionDir 'temporary'
    New-Item -ItemType Directory -Force -Path $script:tempRoot | Out-Null
    $script:startedClock = [Diagnostics.Stopwatch]::StartNew()
    $script:failureCount=0; $script:partialCount=0; $script:blockedCount=0; $script:exe=$null
    $environment=Get-EnvironmentRecord
    $script:session=[ordered]@{schema_version=1;session_id=$id;started_utc=[DateTime]::UtcNow.ToString('o');application_version='0.4.1';suite=$SelectedSuite;profile=$Profile;seed=$Seed;git_revision=(& git -C $project rev-parse HEAD 2>$null | Out-String).Trim();working_tree=if ((& git -C $project status --porcelain 2>$null | Out-String).Trim()) {'modified'} else {'clean'};environment=$environment;cases=@();samples=@();notes=@();executable_bytes=$null;build_fingerprint=$null;decision_timeline_file=if ($SelectedSuite -in @('AdaptiveIntelligence','RollingScheduler','GlobalCoordination')) {'decisions.jsonl'} else {$null}}
    [IO.File]::WriteAllText((Join-Path $sessionDir 'owner.json'),(@{tool='VezruBenchmarkToolkit';schema=1;session_id=$id;created_utc=[DateTime]::UtcNow.ToString('o')} | ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
    Write-Session
    Write-Host "Vezru $SelectedSuite / session $id" -ForegroundColor Cyan
    Write-Host "Output: $sessionDir"
    Write-Host "Preflight: $($environment.windows_version); $($environment.cpu_model); $($environment.benchmark_volume_filesystem); free $([math]::Round($environment.benchmark_volume_free_bytes/1GB,1)) GiB."
    if ($DryRun) { Add-Case 'Preflight' 'passed' 'Dry run requested; no payload transfer will start.'; return 0 }

    if ($SelectedSuite -notin @('Report','Compare','Internet','Competitive')) {
        try {
            if (!$cargo) { throw 'Cargo is unavailable; cannot confirm a Release executable.' }
            $script:exe=Get-ReleaseExe
            $script:session.executable_bytes=(Get-Item -LiteralPath $script:exe).Length
            $script:session.build_fingerprint=(Get-FileHash -Algorithm SHA256 -LiteralPath $script:exe).Hash.ToLowerInvariant()
            Add-Case 'Release executable' 'passed' "0.4.1 Release CLI; SHA-256 $($script:session.build_fingerprint)." 'passed'
        } catch { Add-Case 'Release preflight' 'failed' $_.Exception.Message; $script:failureCount++; return 4 }
    }

    $reps = if ($SelectedSuite -eq 'Quick') { [Math]::Min(2,$Repetitions) } else { $Repetitions }
    switch ($SelectedSuite) {
        'Quick' {
            Invoke-Loopback 'Small serial/adaptive' 1 $reps
            Invoke-Loopback 'Medium serial/adaptive' 5 1
            Invoke-Loopback 'Latency + per-request cap' 8 1 @('--latency-ms','100','--rate-mib','8')
            Invoke-Process 'Graceful pause and resume' $python @('-I',(Join-Path $project 'tools\bench\interrupt.py'),$script:exe,'--pause','--repetitions','1','--raw-jsonl',$script:rawPath)
            Invoke-Process 'Cancel and explicit staging discard' $python @('-I',(Join-Path $project 'tools\bench\interrupt.py'),$script:exe,'--cancel','--repetitions','1')
            $script:session.notes += 'Quick is smoke evidence only; repetitions are deliberately limited.'
        }
        'Full' {
            $list = if ($SizesMiB) {$SizesMiB} else {@(1,5,32,64,100,512)}
            foreach ($size in $list) { Invoke-Loopback "Full ${size} MiB" $size $Repetitions }
            Invoke-Loopback '100 small queued files' 1 ([Math]::Min(3,$Repetitions)) @('--jobs','100')
            Invoke-Loopback 'Two-origin latency profile' 16 $Repetitions @('--jobs','2','--origins','2','--latency-ms','150','--rate-mib','8')
            Invoke-Loopback 'Shared-cap competing jobs' 32 $Repetitions @('--jobs','2','--shared-rate-mib','16')
            Invoke-Loopback 'Decreasing per-response bandwidth' 64 $Repetitions @('--rate-mib','16','--rate-after-mib','4','--rate-change-after-ms','1000')
            Invoke-Loopback 'Weak validator fallback' 16 $Repetitions @('--range-mode','weak-etag')
            Invoke-Loopback 'Ignored range fallback' 16 $Repetitions @('--range-mode','ignore')
        }
        'LargeFiles' {
            $list = if ($SizesMiB) {$SizesMiB} else {@(64,128,256,512)}
            foreach ($size in $list) { Invoke-Loopback "Large ${size} MiB" $size $Repetitions }
            $script:session.notes += 'Historical exact pre-M4.6 build is not reconstructed by this suite. Earlier timing drift remains inconclusive until a reproducible baseline binary is supplied.'
        }
        'Resources' {
            $example=Join-Path $project 'target\release\examples\idle_queue.exe'
            if (!(Test-Path -LiteralPath $example) -and $cargo) { Push-Location $project; try { & cargo build --release --locked -p vezru-engine --example idle_queue; if ($LASTEXITCODE) { throw 'Could not build the isolated idle owner example.' } } finally { Pop-Location } }
            if (Test-Path -LiteralPath $example) { Invoke-Process 'Isolated idle owner (60 s sample each)' $python @('-I',(Join-Path $project 'tools\bench\loopback.py'),$example,'--idle-owner','--idle-seconds','60','--repetitions',[string]$Repetitions,'--raw-jsonl',$script:rawPath) }
            Invoke-Loopback 'Active serial/adaptive resources, 64 MiB' 64 $Repetitions
            $script:session.notes += 'The idle owner uses 500 ms samples over at least 60 seconds. Full phase-specific Chrome incremental memory remains unmeasured.'
        }
        'Disk' { Invoke-Loopback '64 MiB verification I/O amplification' 64 $Repetitions; $script:session.notes += 'Process logical I/O only; physical storage counters and ETW are not collected.' }
        'Recovery' {
            Invoke-Process 'Graceful pause/recovery' $python @('-I',(Join-Path $project 'tools\bench\interrupt.py'),$script:exe,'--pause','--repetitions','1','--mib','16','--raw-jsonl',$script:rawPath)
            Invoke-Process 'Adaptive process-stop/recovery' $python @('-I',(Join-Path $project 'tools\bench\interrupt.py'),$script:exe,'--adaptive','--repetitions','1','--mib','32','--percent','10','--percent','50','--percent','70','--percent','95','--raw-jsonl',$script:rawPath)
            $script:session.notes += 'Process termination is not power-loss validation. Finalization-phase fault injection is not provided by current harness.'
        }
        'Adaptive' {
            Invoke-Loopback 'Uncapped 64 MiB' 64 $Repetitions
            Invoke-Loopback 'High latency + individual cap' 32 $Repetitions @('--latency-ms','150','--rate-mib','8')
            Invoke-Loopback 'Shared aggregate cap with limited range runway' 64 $Repetitions @('--rate-mib','2.5','--shared-rate-mib','5')
            Invoke-Loopback 'Shared cap then improving capacity' 128 $Repetitions @('--rate-mib','16','--shared-rate-mib','8','--shared-rate-after-mib','32','--rate-change-after-ms','1000')
            Invoke-Loopback 'Same-origin shared cap' 32 $Repetitions @('--jobs','2','--shared-rate-mib','16')
            Invoke-Loopback 'Decreasing per-response bandwidth' 64 $Repetitions @('--rate-mib','16','--rate-after-mib','4','--rate-change-after-ms','1000')
            Invoke-Loopback 'Weak validator fallback' 16 ([Math]::Min(3,$Repetitions)) @('--range-mode','weak-etag')
            Invoke-Loopback 'Server ignores ranges' 16 ([Math]::Min(3,$Repetitions)) @('--range-mode','ignore')
            Invoke-Loopback 'Unknown length fallback' 16 ([Math]::Min(3,$Repetitions)) @('--range-mode','unknown')
        }
        'AdaptiveIntelligence' {
            $smallRepetitions = [Math]::Max(10,$Repetitions)
            foreach ($bytes in @(65536,262144,524288)) { Invoke-Loopback "M4A exact $bytes bytes" 0 $Repetitions @() $bytes }
            Invoke-Loopback 'M4A 1 MiB small boundary' 1 $smallRepetitions
            Invoke-Loopback 'M4A 2 MiB range boundary' 2 $Repetitions
            Invoke-Loopback 'M4A 3 MiB range boundary' 3 $Repetitions
            Invoke-Loopback 'M4A 5 MiB small boundary' 5 $smallRepetitions
            Invoke-Loopback 'M4A 8 MiB first-window boundary' 8 $smallRepetitions
            Invoke-Loopback 'M4A 9 MiB after first window' 9 $Repetitions
            Invoke-Loopback 'M4A 16 MiB' 16 $Repetitions
            Invoke-Loopback 'M4A 32 MiB' 32 $Repetitions
            Invoke-Loopback 'M4A 64 MiB' 64 $Repetitions
            Invoke-Loopback 'M4A 100 MiB' 100 $Repetitions
            Invoke-Loopback 'M4A 128 MiB' 128 $Repetitions
            Invoke-Loopback 'M4A saturated shared capacity' 64 $Repetitions @('--shared-rate-mib','16')
            Invoke-Loopback 'M4A per-response restriction' 64 $Repetitions @('--latency-ms','150','--rate-mib','8')
            Invoke-Loopback 'M4A capacity improves mid-transfer' 128 $Repetitions @('--shared-rate-mib','8','--shared-rate-after-mib','32','--rate-change-after-ms','1000')
            Invoke-Loopback 'M4A same-origin competing jobs' 32 $Repetitions @('--jobs','2','--shared-rate-mib','16')
            Invoke-Loopback 'M4A weak-validator fallback' 16 $Repetitions @('--range-mode','weak-etag')
            $script:session.notes += 'AdaptiveIntelligence is loopback-only. Decision events are opt-in and contain anonymous transfer IDs, timing, counts and reason codes; no URL or local path is recorded.'
        }
        'RollingScheduler' {
            $count = [Math]::Max(5,$Repetitions)
            Invoke-Loopback 'Rolling refill under delayed second range, 128 MiB' 128 $count @('--latency-ms','150','--rate-mib','8','--delay-range-start','8388608','--delay-range-ms','5000')
            $samples = @($script:session.samples | Where-Object { $_.scenario -like 'Rolling refill under delayed second range*' -and $_.measured -and $_.transfer_mode -eq 'adaptive' })
            if ($samples.Count -lt 5 -or @($samples | Where-Object { $_.rolling_replenishment_observed }).Count -lt 5) {
                Add-Case 'Rolling replacement during delayed range' 'failed' 'At least five adaptive measured trials must show a replacement range dispatched while the delayed range remained active.'
                $script:failureCount++
            } else {
                Add-Case 'Rolling replacement during delayed range' 'passed' "$($samples.Count) adaptive measured trial(s) dispatched replacement work while a delayed range remained active." 'passed'
            }
            $script:session.notes += 'RollingScheduler is loopback-only. The fixture delays a specific byte range after its first MiB, and raw request timelines establish whether replacement ranges start before that range completes.'
        }
        'GlobalCoordination' {
            if ($BaselineExecutablePath) {
                Invoke-Process 'Counterbalanced Task 1/Task 2 local comparisons' $python @('-I',(Join-Path $project 'tools\bench\paired_loopback.py'),$BaselineExecutablePath,$script:exe,(Join-Path $sessionDir 'paired'), '--repetitions',[string]([Math]::Max(5,$Repetitions)),'--seed',[string]$Seed)
                $script:session.notes += 'Cross-build measurements used randomized alternating build order and no trace instrumentation. Raw paired samples are in paired\paired-samples.jsonl; each candidate and baseline file was independently SHA-256 verified.'
            } else {
                $count = [Math]::Max(5,$Repetitions)
                Invoke-Loopback 'GC one adaptive uncapped' 64 $count
                Invoke-Loopback 'GC one adaptive latency restricted' 32 $count @('--latency-ms','150','--rate-mib','8')
                Invoke-Loopback 'GC same origin shared saturation' 64 $count @('--jobs','2','--shared-rate-mib','16')
                Invoke-Loopback 'GC distinct origins shared 12 MiB/s aggregate cap' 64 $count @('--jobs','2','--origins','2','--shared-rate-mib','12','--calibrate-origins')
                Invoke-Loopback 'GC independent 8 MiB/s per-response caps' 64 $count @('--jobs','2','--origins','2','--rate-mib','8','--calibrate-origins')
                Invoke-Loopback 'GC independent 8 MiB/s aggregate origin caps' 64 $count @('--jobs','2','--origins','2','--origin-cap-mib','8,8','--calibrate-origins')
                Invoke-Loopback 'GC unequal 2/16 MiB/s legacy per-response caps' 32 $count @('--jobs','2','--origins','2','--origin-rate-mib','2,16','--calibrate-origins')
                Invoke-Loopback 'GC shared capacity improves' 128 $count @('--jobs','2','--origins','2','--shared-rate-mib','8','--shared-rate-after-mib','32','--rate-change-after-ms','1000')
                Invoke-Loopback 'GC concurrent jobs with delayed range' 128 $count @('--jobs','2','--origins','2','--latency-ms','100','--rate-mib','8','--delay-range-start','8388608','--delay-range-ms','2500')
                Invoke-Loopback 'GC several queued jobs on aggregate-capped origins' 5 ([Math]::Min(5,$count)) @('--jobs','4','--origins','2','--origin-cap-mib','8,8')
                $script:session.notes += 'GlobalCoordination uses only local loopback origins. --rate-mib is per-response; --origin-rate-mib is a preserved legacy per-response alias; --origin-cap-mib is aggregate per origin; --shared-rate-mib is aggregate across origins. Concurrent fixture calibration runs 1, 2 and 4 requests per origin with bounded 256 KiB limiter bursts.'
            }
        }
        'Integration' {
            Invoke-IntegrationTests
        }
        'Stability' {
            $end=(Get-Date).AddMinutes($DurationMinutes); $cycle=0
            while ((Get-Date) -lt $end) { $cycle++; Invoke-Loopback "Stability cycle $cycle" 1 1; if ($script:failureCount) { break } }
            $script:session.notes += 'Each harness trial is a fresh CLI/queue process; this is repeated-transfer stability, not a resident-host leak test.'
        }
        'AllLocal' {
            if ($cargo) {
                Push-Location $project
                try {
                    foreach ($check in @(@('fmt','--all','--','--check'),@('clippy','--workspace','--all-targets','--','-D','warnings'),@('test','--workspace','--locked','--offline','--','--test-threads=1'),@('build','--release','--workspace','--locked','--offline'))) {
                        $subcommand=$check[0]; $args=@($check | Select-Object -Skip 1)
                        if ($DryRun) { Add-Case "cargo $subcommand" 'skipped' 'Dry run; no cargo command ran.'; continue }
                        & cargo $subcommand @args
                        if ($LASTEXITCODE) { Add-Case "cargo $subcommand" 'failed' "Cargo exited $LASTEXITCODE."; $script:failureCount++ } else { Add-Case "cargo $subcommand" 'passed' 'Workspace validation command succeeded.' 'passed' }
                    }
                } finally { Pop-Location }
            } else { Add-Case 'Rust workspace checks' 'blocked' 'Cargo is unavailable.' }
            if ($node) {
                Invoke-Process 'JavaScript model tests' $node.Source @((Join-Path $project 'tools\visual\model.test.mjs'))
                Invoke-Process 'Video detector fixtures' $node.Source @((Join-Path $project 'tools\visual\video-detection.test.mjs'))
            } else { Add-Case 'JavaScript tests' 'blocked' 'Node.js is unavailable.' }
            Invoke-Process 'Benchmark report tests' $python @('-I',(Join-Path $project 'tools\bench\test_report.py'))
            Invoke-Process 'Internet budget loopback tests' $python @('-I',(Join-Path $project 'tools\bench\test_public_internet_budget.py'))
            Invoke-Process 'Isolated upgrade and rollback rehearsal' $python @('-I',(Join-Path $project 'tools\bench\upgrade_rehearsal.py'))
            Invoke-Loopback 'Quick 1 MiB' 1 1
            Invoke-Loopback 'Quick 5 MiB' 5 1
            Invoke-Loopback 'Latency/cap 8 MiB' 8 1 @('--latency-ms','100','--rate-mib','8')
            Invoke-Process 'Adaptive recovery 10/25/50/70/90/95' $python @('-I',(Join-Path $project 'tools\bench\interrupt.py'),$script:exe,'--adaptive','--repetitions','1','--mib','32','--percent','10','--percent','25','--percent','50','--percent','70','--percent','90','--percent','95','--raw-jsonl',$script:rawPath)
            Invoke-Process 'Cancel and explicit discard' $python @('-I',(Join-Path $project 'tools\bench\interrupt.py'),$script:exe,'--cancel','--repetitions','1')
            Invoke-IntegrationTests
            $script:session.notes += 'AllLocal makes no external network request and does not touch the production queue.'
        }
        'Internet' {
            if (!$Url -or !$DataBudgetBytes -or !$ConfirmDataUse) {
                Add-Case 'Public Internet benchmark' 'blocked' 'Requires -Url, -DataBudgetBytes and explicit -ConfirmDataUse. No request was made.'
                $script:partialCount++
            } else {
                try {
                    $uri = [uri]$Url
                    if ($uri.Scheme -notin @('http','https') -or $uri.UserInfo) { throw 'Use credential-free HTTP(S).' }
                    Write-Host "Host $($uri.DnsSafeHost); cumulative application payload budget $DataBudgetBytes bytes." -ForegroundColor Yellow
                    $ok = 'DOWNLOAD'
                    if ($script:interactiveMode) { $ok = Read-Host 'Type DOWNLOAD to approve this external transfer' }
                    if ($ok -cne 'DOWNLOAD') {
                        Add-Case 'Public Internet benchmark' 'skipped' 'Owner declined the explicit data confirmation.'
                    } else {
                        $budget = [long]$DataBudgetBytes
                        $chosenModes = if ($Modes -eq 'Both') { @('Serial','Adaptive') } else { @($Modes) }
                        foreach ($mode in $chosenModes) {
                            if ($budget -le 0) { break }
                            $scriptPath = Join-Path $project 'tools\bench\public-internet.ps1'
                            $recordStart = if (Test-Path -LiteralPath $script:rawPath) { @((Get-Content -LiteralPath $script:rawPath)).Count } else { 0 }
                            $invoke = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$scriptPath,'-Url',$Url,'-MaxBytes',[string]$budget,'-TransferMode',$mode,'-ResultPath',$script:rawPath,'-VezruPath',$script:exe,'-ConfirmDataUse')
                            if ($Sha256) { $invoke += @('-Sha256',$Sha256) }
                            $output = & powershell @invoke 2>&1
                            $code = $LASTEXITCODE
                            foreach ($line in $output) { Write-Host $line }
                            if ($code) {
                                Add-Case "Internet $mode" 'failed' "External download failed within its remaining session budget; exit $code."
                                $script:failureCount++
                                break
                            }
                            $records = @(Get-Content -LiteralPath $script:rawPath | Select-Object -Skip $recordStart | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
                            foreach ($record in $records) {
                                $script:session.samples += [ordered]@{suite=$SelectedSuite;scenario='public Internet direct file';transfer_mode=$record.transferMode;effective_mode=$record.transferMode;measured=$true;payload_bytes=$record.payloadBytes;run_seconds=$record.secondsThroughPublication;end_to_end_mib_per_second=$record.usefulMiBPerSecond;integrity=if ($record.expectedChecksumProvided) {'passed'} else {'fingerprint-only'};checksum=$record.independentlyVerifiedSha256;budget_bytes=$record.budgetBytes}
                                $budget -= [long]$record.payloadBytes
                            }
                            Write-Session
                            Add-Case "Internet $mode" 'passed' "Completed within the remaining application payload budget ($budget bytes remain)." 'passed'
                        }
                    }
                } catch { Add-Case 'Public Internet benchmark' 'failed' $_.Exception.Message; $script:failureCount++ }
            }
            $script:session.notes += 'Internet byte budgets are enforced per Vezru invocation and this UI does not aggregate actual provider-billed bytes; probes and network framing may add overhead.'
        }
        'Competitive' {
            $idm=Get-ChildItem 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall','HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall','HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue | Get-ItemProperty -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName -match 'Internet Download Manager' } | Select-Object -First 1
            Add-Case 'IDM discovery' $(if ($idm) {'passed'} else {'unmeasured'}) $(if ($idm) {'IDM appears installed; no settings or integration changed.'} else {'IDM unavailable or not detected; no installation attempted.'})
            Add-Case 'Chrome and competitor timing' 'blocked' 'Guided manual actions and independent checksum timing are not automated in this environment. No competitor values were fabricated.'; $script:partialCount++
        }
        'Report' { Invoke-Report }
        'Compare' { throw 'Compare is handled before creating a new session.' }
    }
    Write-Session
    if ($SelectedSuite -notin @('Report','Compare')) { Invoke-Report }
    Write-Host "Report: $(Join-Path $sessionDir 'report.html')" -ForegroundColor Cyan
    if (!$script:failureCount -and (Test-Path -LiteralPath $script:tempRoot)) {
        if (!(Get-ChildItem -LiteralPath $script:tempRoot -Force | Select-Object -First 1)) { Remove-Item -LiteralPath $script:tempRoot }
    }
    if ($script:failureCount) { return 1 }
    if ($script:blockedCount) { return 3 }
    if ($script:partialCount -or @($script:session.cases | Where-Object status -in @('skipped','inconclusive','unmeasured')).Count) { return 2 }
    return 0
}

function Show-Menu {
    while ($true) {
        Clear-Host
        Write-Host 'VEZRU' -ForegroundColor Cyan
        Write-Host 'Performance & Reliability Validation' -ForegroundColor Gray
        Write-Host "`nBuild                 0.4.1"
        Write-Host 'Environment           Windows'
        Write-Host 'Active configuration  Release'
        Write-Host ''
        $menu = @(
            @('01','Quick','Quick local serial/adaptive smoke; under ~2 GiB temporary headroom; a few minutes.'),
            @('02','Full','Local size and queue matrix; up to several GiB temporary headroom; time depends on caps.'),
            @('03','LargeFiles','Large local transfers; 512 MiB default maximum; 1 GiB+ needs more free disk.'),
            @('04','Resources','Process memory/CPU samples and transfers; local only.'),
            @('05','Disk','Logical process I/O and verification analysis; physical disk needs optional tooling.'),
            @('06','Recovery','Isolated process-stop and queue-reopen fixtures; synthetic data only.'),
            @('07','Adaptive','Adaptive decision profiles; loopback only.'),
            @('08','AdaptiveIntelligence','Paired local profiles plus decision timeline; no external network.'),
            @('09','RollingScheduler','Local delayed-range replacement timing; no external network.'),
            @('10','GlobalCoordination','Local same-origin and multi-origin fairness scenarios.'),
            @('11','Integration','Disposable Chrome profile and isolated host test; no registration.'),
            @('12','Internet','Opt-in external data; URL, cumulative budget and confirmation required.'),
            @('13','Competitive','Chrome/IDM guided comparison; owner participation; IDM is never installed.'),
            @('14','Stability','Repeated local transfers; duration configurable; synthetic files only.'),
            @('15','Report','Create or open a local report from this session.'),
            @('16','Compare','Compare a prior compatible summary.json.'),
            @('17','AllLocal','Quick local transfer and recovery checks; no external network.'),
            @('18','Clean','Preview and optionally remove only verified toolkit-owned run folders.')
        )
        foreach ($entry in $menu) { Write-Host ("  {0}  {1,-14} {2}" -f $entry[0],$entry[1],$entry[2]) }
        Write-Host '  00  Exit'
        $choice=Read-Host "`nSelect a suite"
        if ($choice -eq '00' -or $choice -eq '0') { return 0 }
        $index=0; if (![int]::TryParse($choice,[ref]$index) -or $index -lt 1 -or $index -gt 18) { Write-Host 'Enter a menu number from 01 to 18.' -ForegroundColor Yellow; Start-Sleep -Seconds 1; continue }
        $selected=$menu[$index-1][1]
        if ($selected -eq 'Report') { $OpenReport = $true }
        if ($selected -eq 'Compare') { $Baseline = Read-Host 'Paste a previous session summary.json path' }
        if ($selected -eq 'Internet') {
            $Url = Read-Host 'Paste an authorized direct HTTP(S) URL'
            $budgetChoice = Read-Host 'Payload budget in MiB (100, 500, 1024, 2048, 5120, or custom number)'
            $budgetMiB = 0L
            if (![long]::TryParse($budgetChoice,[ref]$budgetMiB) -or $budgetMiB -lt 1) { Write-Host 'Invalid budget; no request was made.' -ForegroundColor Yellow; [void](Read-Host 'Press Enter'); continue }
            $DataBudgetBytes = $budgetMiB * 1MB
            $ConfirmDataUse = $true
        }
        if ($selected -eq 'Stability') { $durationChoice=Read-Host 'Duration in minutes (default 5)'; if ($durationChoice) { $parsed=0; if ([int]::TryParse($durationChoice,[ref]$parsed) -and $parsed -ge 1 -and $parsed -le 1440) { $DurationMinutes=$parsed } } }
        Start-Session $selected | Out-Null
        Write-Host "`nSelection complete. Press Enter to return to the menu." -ForegroundColor Cyan; [void](Read-Host)
    }
}

if (!$Suite) { $code=Show-Menu; exit $code }
if ($DryRun -and $Suite -eq 'Internet') { Write-Host 'Dry run: no external request will be made.'; exit 0 }
try { $code=Start-Session $Suite; exit $code } catch { Write-Error $_; exit 4 }
