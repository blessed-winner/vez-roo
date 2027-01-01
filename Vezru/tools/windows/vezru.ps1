[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('Build','Register','Check','Unregister')]
    [string]$Action,
    [string]$ExtensionId,
    [string]$DestinationRoot,
    [string]$StagingRoot,
    [string]$StateDirectory,
    [string]$PackageRoot,
    [hashtable]$FolderOverrides = @{}
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$artifacts = Join-Path $project 'artifacts/milestone4.6'
$packaged = if ([string]::IsNullOrWhiteSpace($PackageRoot)) {
    Join-Path $artifacts 'package'
} elseif ([IO.Path]::IsPathRooted($PackageRoot)) {
    [IO.Path]::GetFullPath($PackageRoot)
} else {
    [IO.Path]::GetFullPath((Join-Path $project $PackageRoot))
}
$install = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Vezru/NativeHost'))
$manifestPath = Join-Path $install 'com.vezru.host.json'
$configPath = Join-Path $install 'vezru-host.json'
$hostPath = Join-Path $install 'vezru-host.exe'
$marker = Join-Path $install '.vezru-owner'
$keyName = 'Software\Google\Chrome\NativeMessagingHosts\com.vezru.host'
$ownerText = 'Vezru NativeHost layout 1'
$views = @([Microsoft.Win32.RegistryView]::Registry32)
if ([Environment]::Is64BitOperatingSystem) { $views += [Microsoft.Win32.RegistryView]::Registry64 }

function Get-Registration {
    param([Microsoft.Win32.RegistryView]$RegistryView)
    $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::CurrentUser,$RegistryView)
    try {
        $key = $base.OpenSubKey($keyName)
        if ($null -eq $key) { return $null }
        try { return $key.GetValue('', $null) } finally { $key.Dispose() }
    } finally { $base.Dispose() }
}

function Assert-SafeInstall {
    $current = $install
    while ($current) {
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -Force -LiteralPath $current
            if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw 'Vezru install location contains an unsafe path component.'
            }
        }
        $current = Split-Path -Parent $current
    }
    if (Test-Path -LiteralPath $install) {
        if (!(Test-Path -LiteralPath $marker -PathType Leaf) -or (Get-Content -Raw -LiteralPath $marker) -cne $ownerText) {
            throw 'An existing install folder has no Vezru ownership marker.'
        }
        foreach ($name in @($manifestPath,$configPath,$hostPath,$marker)) {
            if (Test-Path -LiteralPath $name) {
                $item = Get-Item -Force -LiteralPath $name
                if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    throw 'An installation file is a directory or a reparse point.'
                }
            }
        }
    }
}

function Get-ApprovedPath {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    if ($Path -notmatch '^[A-Za-z]:[\\/]') {
        throw 'Approved paths must be absolute Windows drive paths.'
    }
    return [IO.Path]::GetFullPath($Path)
}

function Write-Utf8 {
    param([string]$Path,[string]$Value)
    [IO.File]::WriteAllText($Path,$Value,[Text.UTF8Encoding]::new($false))
}

if ($Action -eq 'Build') {
    if ($PSCmdlet.ShouldProcess($packaged,'Build and package Vezru release binaries and unpacked extension')) {
        Push-Location -LiteralPath $project
        try {
            cargo build --release --locked --workspace
            if ($LASTEXITCODE) { throw 'Cargo release build failed.' }
            $metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
            $source = Join-Path $metadata.target_directory 'release/vezru-host.exe'
            $extension = New-Item -ItemType Directory -Force -Path (Join-Path $packaged 'extension')
            $native = New-Item -ItemType Directory -Force -Path (Join-Path $packaged 'native')
            $extensionSource = Join-Path $project 'extension'
            foreach ($name in @('manifest.json','manager.html','popup.html','mini.html','legacy.js','video.js','app.css','app.js','icons.js','model.js','theme.js','ui.js','worker.js','icons')) {
                Copy-Item -LiteralPath (Join-Path $extensionSource $name) -Destination $extension.FullName -Recurse -Force
            }
            $obsoleteMiniScript = Join-Path $extension.FullName 'mini.js'
            if (Test-Path -LiteralPath $obsoleteMiniScript) { Remove-Item -LiteralPath $obsoleteMiniScript -Force }
            Copy-Item -LiteralPath $source -Destination (Join-Path $native.FullName 'vezru-host.exe') -Force
            Copy-Item -LiteralPath (Join-Path $metadata.target_directory 'release/vezru.exe') -Destination (Join-Path $native.FullName 'vezru.exe') -Force
        } finally { Pop-Location }
    }
    Write-Output $packaged
    return
}

$registrations = @($views | ForEach-Object { [pscustomobject]@{View=$_; Manifest=(Get-Registration $_)} })
if ($Action -eq 'Check') {
    $savedOrigin = $null
    if (Test-Path -LiteralPath $manifestPath -PathType Leaf) {
        $savedOrigin = (Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json).allowed_origins
    }
    [pscustomobject]@{
        Host = $hostPath
        HostExists = (Test-Path -LiteralPath $hostPath -PathType Leaf)
        Manifest = $manifestPath
        AllowedOrigin = $savedOrigin
        Registry = $registrations
    } | ConvertTo-Json -Depth 5
    return
}

foreach ($registration in $registrations) {
    if ($null -ne $registration.Manifest -and $registration.Manifest -ne $manifestPath) {
        throw 'The Chrome registry name already points to an unrelated manifest. Review it manually.'
    }
}
Assert-SafeInstall

if ($Action -eq 'Unregister') {
    if (!(Test-Path -LiteralPath $marker -PathType Leaf)) {
        if (@($registrations | Where-Object { $_.Manifest }).Count) {
            throw 'A registry entry exists without a confirmed Vezru installation. Review it manually.'
        }
        return
    }
    if ($PSCmdlet.ShouldProcess($manifestPath,'Unregister this Vezru host and remove its known installation files')) {
        foreach ($item in $registrations) {
            if ($item.Manifest -eq $manifestPath) {
                $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::CurrentUser,$item.View)
                try {
                    $key = $base.OpenSubKey($keyName,$true)
                    if ($null -ne $key) {
                        try {
                            if ($key.GetValue('', $null) -eq $manifestPath) { $key.DeleteValue('', $false) }
                            $empty = !$key.ValueCount -and !$key.SubKeyCount
                        } finally { $key.Dispose() }
                        if ($empty) { $base.DeleteSubKey($keyName,$false) }
                    }
                } finally { $base.Dispose() }
            }
        }
        foreach ($file in @($manifestPath,$configPath,$hostPath,$marker)) {
            if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
        }
        if (!(Get-ChildItem -Force -LiteralPath $install | Select-Object -First 1)) {
            Remove-Item -LiteralPath $install
        }
    }
    return
}

if ($ExtensionId -cnotmatch '^[a-p]{32}$') { throw 'Paste the 32-letter lowercase extension ID shown by Chrome.' }
$binary = Join-Path $packaged 'native/vezru-host.exe'
if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw 'Run Build before registering the host.' }
$knownNames = @('Videos','Audio','Images','Documents','Archives','Programs','Other')
$overrides = [ordered]@{}
if (Test-Path -LiteralPath $configPath -PathType Leaf) {
    try { $previous = Get-Content -Raw -LiteralPath $configPath | ConvertFrom-Json }
    catch { throw 'The existing Vezru host configuration could not be read. It was left unchanged.' }
    if ($previous.extensionId -cne $ExtensionId) {
        throw 'The extension ID differs from the saved host configuration. Keep the original Chrome extension path or review identity migration separately.'
    }
    if ($previous.overrides) {
        foreach ($property in $previous.overrides.PSObject.Properties) {
            if ($knownNames -cnotcontains $property.Name) { throw "Saved configuration has an unknown folder category $($property.Name)." }
            $saved = Get-ApprovedPath ([string]$property.Value)
            if (!$saved) { throw "Saved configuration has an invalid $($property.Name) folder mapping." }
            $overrides[$property.Name] = $saved
        }
    }
}
foreach ($name in $FolderOverrides.Keys) {
    if ($knownNames -cnotcontains $name) { throw "Unknown destination category $name." }
    $overrides[$name] = Get-ApprovedPath $FolderOverrides[$name]
}
$previousState = $null
$previousStaging = $null
$previousDestination = $null
$customDestinations = @()
if (Test-Path -LiteralPath $configPath -PathType Leaf) {
    if ($previous.stateDirectory) { $previousState = Get-ApprovedPath ([string]$previous.stateDirectory) }
    if ($previous.stagingRoot) { $previousStaging = Get-ApprovedPath ([string]$previous.stagingRoot) }
    if ($previous.destinationRoot) { $previousDestination = Get-ApprovedPath ([string]$previous.destinationRoot) }
    foreach ($saved in @($previous.customDestinations)) {
        $approved = Get-ApprovedPath ([string]$saved)
        if (!$approved) { throw 'Saved configuration contains an invalid approved folder.' }
        $customDestinations += $approved
    }
}
$stateValue = if ($PSBoundParameters.ContainsKey('StateDirectory')) { Get-ApprovedPath $StateDirectory } else { $previousState }
$stagingValue = if ($PSBoundParameters.ContainsKey('StagingRoot')) { Get-ApprovedPath $StagingRoot } else { $previousStaging }
$destinationValue = if ($PSBoundParameters.ContainsKey('DestinationRoot')) { Get-ApprovedPath $DestinationRoot } else { $previousDestination }
$config = [ordered]@{
    extensionId = $ExtensionId
    stateDirectory = $stateValue
    stagingRoot = $stagingValue
    destinationRoot = $destinationValue
    overrides = $overrides
    customDestinations = $customDestinations
}
$manifest = [ordered]@{
    name = 'com.vezru.host'
    description = 'Vezru Windows download engine'
    path = $hostPath
    type = 'stdio'
    allowed_origins = @("chrome-extension://$ExtensionId/")
}
if ($PSCmdlet.ShouldProcess($manifestPath,'Install the matching native host for this Windows user')) {
    New-Item -ItemType Directory -Force -Path $install | Out-Null
    Write-Utf8 $marker $ownerText
    Copy-Item -LiteralPath $binary -Destination $hostPath -Force
    Write-Utf8 $manifestPath ($manifest | ConvertTo-Json -Depth 5)
    Write-Utf8 $configPath ($config | ConvertTo-Json -Depth 5)
    $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::CurrentUser,$views[0])
    try {
        $key = $base.CreateSubKey($keyName)
        try {
            $existing = $key.GetValue('', $null)
            if ($null -ne $existing -and $existing -ne $manifestPath) { throw 'The registry entry changed; stopped before overwriting it.' }
            $key.SetValue('', $manifestPath, [Microsoft.Win32.RegistryValueKind]::String)
        } finally { $key.Dispose() }
    } finally { $base.Dispose() }
}
$manifest | ConvertTo-Json -Depth 5
