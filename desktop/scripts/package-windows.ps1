<#
.SYNOPSIS
  Package (and optionally install) mitm-desktop on Windows.

.DESCRIPTION
  Default:     build release and produce dist\MITM Desktop\mitm-desktop.exe plus a zip.
  -Install:    also install for the current user (no admin needed):
                 %LOCALAPPDATA%\Programs\MITM Desktop\mitm-desktop.exe
                 Start Menu + Desktop shortcuts, "Apps & features" uninstall entry.
               A running instance is asked to quit gracefully first so it restores the system proxy.
  -Uninstall:  remove the installed app, shortcuts, login autostart and uninstall entry.
               User data (%LOCALAPPDATA%\rust-http-proxy-mitm, %APPDATA%\rust-http-proxy-mitm) is kept.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1 -Install
#>
[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Uninstall,
    [switch]$SkipBuild,
    [switch]$NoDesktopShortcut,
    [switch]$NoLaunch,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\MITM Desktop')
)

$ErrorActionPreference = 'Stop'

$AppName = 'MITM Desktop'
$ExeName = 'mitm-desktop.exe'
$ProcessName = 'mitm-desktop'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MITMDesktop'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunValue = 'RustHttpProxyMitmDesktop'
$StartMenuLink = Join-Path ([Environment]::GetFolderPath('Programs')) "$AppName.lnk"
$DesktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk"

function Stop-RunningInstance([string]$ExePath) {
    $running = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)
    if ($running.Count -eq 0) { return }

    Write-Host "==> Asking running $AppName to quit (restores system proxy)..."
    if ($ExePath -and (Test-Path $ExePath)) {
        Start-Process -FilePath $ExePath -ArgumentList '--quit' -Wait
    }
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline) {
        if (@(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue).Count -eq 0) { return }
        Start-Sleep -Milliseconds 300
    }
    Write-Warning "$AppName did not exit in time; forcing it to stop. Its system proxy snapshot is restored on next launch."
    Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 500
}

function New-Shortcut([string]$LinkPath, [string]$Target, [string]$WorkDir) {
    $parent = Split-Path -Parent $LinkPath
    if (-not (Test-Path $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($LinkPath)
    $link.TargetPath = $Target
    $link.WorkingDirectory = $WorkDir
    $link.IconLocation = "$Target,0"
    $link.Description = 'rust_http_proxy MITM desktop client'
    $link.Save()
}

if ($Uninstall) {
    $installedExe = Join-Path $InstallDir $ExeName
    Stop-RunningInstance $installedExe
    Remove-ItemProperty -Path $RunKey -Name $RunValue -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $StartMenuLink, $DesktopLink -Force -ErrorAction SilentlyContinue
    Remove-Item -Path $UninstallKey -Recurse -Force -ErrorAction SilentlyContinue
    if (Test-Path $InstallDir) { Remove-Item -LiteralPath $InstallDir -Recurse -Force }
    Write-Host "==> $AppName uninstalled. User data was kept."
    return
}

$CrateDir = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$WorkspaceDir = Split-Path -Parent $CrateDir
$Version = $null
$inWorkspacePackage = $false
foreach ($line in Get-Content -LiteralPath (Join-Path $WorkspaceDir 'Cargo.toml')) {
    if ($line -match '^\[workspace\.package\]') { $inWorkspacePackage = $true; continue }
    if ($inWorkspacePackage -and $line -match '^\[') { break }
    if ($inWorkspacePackage -and $line -match '^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
        break
    }
}
if (-not $Version) { throw "missing [workspace.package] version in $(Join-Path $WorkspaceDir 'Cargo.toml')" }
$DistDir = Join-Path $CrateDir 'dist'
$AppDir = Join-Path $DistDir $AppName
$BinPath = Join-Path $WorkspaceDir "target\release\$ExeName"

if (-not $SkipBuild) {
    Write-Host "==> Building mitm-desktop $Version (release)..."
    & cargo build --manifest-path (Join-Path $CrateDir 'Cargo.toml') --release -p mitm-desktop
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}
if (-not (Test-Path $BinPath)) { throw "release binary not found at $BinPath" }

Write-Host "==> Ensuring bundled UI fonts (Inter + HarmonyOS Sans SC + JetBrains Mono)..."
$FontsCacheDir = Join-Path $CrateDir 'assets\fonts'
New-Item -ItemType Directory -Path $FontsCacheDir -Force | Out-Null

$LocalFontDirs = @(
    (Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts'),
    (Join-Path $env:SystemRoot 'Fonts')
)

function Find-LocalFontFile([string[]]$CandidateNames) {
    foreach ($dir in $LocalFontDirs) {
        if (-not $dir -or -not (Test-Path $dir)) { continue }
        foreach ($name in $CandidateNames) {
            $p = Join-Path $dir $name
            if ((Test-Path $p) -and ((Get-Item $p).Length -gt 0)) {
                return $p
            }
        }
    }
    return $null
}

function Ensure-FontPack {
    param(
        [string]$PackName,
        [string]$ZipUrl,
        [hashtable]$Targets
    )
    $missing = @()
    foreach ($destName in $Targets.Keys) {
        $destPath = Join-Path $FontsCacheDir $destName
        if ((Test-Path $destPath) -and ((Get-Item $destPath).Length -gt 0)) {
            continue
        }
        $localSrc = Find-LocalFontFile $Targets[$destName]
        if ($localSrc) {
            Copy-Item -Force $localSrc $destPath
            Write-Host "    Copied local font $destName"
            continue
        }
        $missing += $destName
    }
    if ($missing.Count -eq 0) { return }

    $tmpZip = Join-Path $env:TEMP "mitm-font-$PackName-$([guid]::NewGuid().ToString('N')).zip"
    $tmpExtract = Join-Path $env:TEMP "mitm-font-$PackName-extract-$([guid]::NewGuid().ToString('N'))"
    try {
        Write-Host "    Downloading $PackName fonts from $ZipUrl ..."
        curl.exe -fsSL --retry 3 --connect-timeout 25 -o $tmpZip $ZipUrl
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tmpZip)) {
            throw "Failed to download $PackName fonts from $ZipUrl"
        }
        Expand-Archive -Path $tmpZip -DestinationPath $tmpExtract -Force
        $allExtracted = Get-ChildItem -Path $tmpExtract -Recurse -File -Filter '*.ttf'
        foreach ($destName in $missing) {
            $candidates = $Targets[$destName]
            $matched = $null
            foreach ($cand in $candidates) {
                $matched = $allExtracted | Where-Object { $_.Name -ieq $cand } | Select-Object -First 1
                if ($matched) { break }
            }
            if (-not $matched) {
                throw "Expected font file ($($candidates -join ' / ')) not found inside $ZipUrl"
            }
            Copy-Item -Force $matched.FullName (Join-Path $FontsCacheDir $destName)
            Write-Host "    Extracted $destName"
        }
    } finally {
        Remove-Item -Force $tmpZip -ErrorAction SilentlyContinue
        Remove-Item -Recurse -Force $tmpExtract -ErrorAction SilentlyContinue
    }
}

Ensure-FontPack -PackName 'Inter' -ZipUrl 'https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip' -Targets @{
    'Inter-Regular.ttf'  = @('Inter-Regular.ttf', 'Inter_18pt-Regular.ttf')
    'Inter-Medium.ttf'   = @('Inter-Medium.ttf', 'Inter_18pt-Medium.ttf')
    'Inter-SemiBold.ttf' = @('Inter-SemiBold.ttf', 'Inter_18pt-SemiBold.ttf')
    'Inter-Bold.ttf'     = @('Inter-Bold.ttf', 'Inter_18pt-Bold.ttf')
}
Ensure-FontPack -PackName 'HarmonyOS-SansSC' -ZipUrl 'https://developer.huawei.com/images/download/general/HarmonyOS-Sans.zip' -Targets @{
    'HarmonyOS_SansSC_Regular.ttf' = @('HarmonyOS_SansSC_Regular.ttf', 'HarmonyOS_Sans_SC_Regular.ttf')
    'HarmonyOS_SansSC_Medium.ttf'  = @('HarmonyOS_SansSC_Medium.ttf', 'HarmonyOS_Sans_SC_Medium.ttf')
    'HarmonyOS_SansSC_Bold.ttf'    = @('HarmonyOS_SansSC_Bold.ttf', 'HarmonyOS_Sans_SC_Bold.ttf')
}
Ensure-FontPack -PackName 'JetBrainsMono' -ZipUrl 'https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip' -Targets @{
    'JetBrainsMono-Regular.ttf' = @('JetBrainsMono-Regular.ttf')
    'JetBrainsMono-Medium.ttf'  = @('JetBrainsMono-Medium.ttf')
    'JetBrainsMono-Bold.ttf'    = @('JetBrainsMono-Bold.ttf')
}

Write-Host "==> Staging $AppDir..."
if (Test-Path $AppDir) { Remove-Item -LiteralPath $AppDir -Recurse -Force }
New-Item -ItemType Directory -Path $AppDir -Force | Out-Null
$StageFontsDir = Join-Path $AppDir 'fonts'
New-Item -ItemType Directory -Path $StageFontsDir -Force | Out-Null
Copy-Item -LiteralPath $BinPath -Destination (Join-Path $AppDir $ExeName)
Copy-Item -LiteralPath $PSCommandPath -Destination (Join-Path $AppDir 'package-windows.ps1')
Get-ChildItem -Path $FontsCacheDir -File -Filter '*.ttf' | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $StageFontsDir $_.Name)
}

$ZipPath = Join-Path $DistDir "MITM-Desktop-$Version-windows-x64.zip"
if (Test-Path $ZipPath) { Remove-Item -LiteralPath $ZipPath -Force }
Compress-Archive -Path (Join-Path $AppDir '*') -DestinationPath $ZipPath
Write-Host "==> Packaged: $ZipPath"

if (-not $Install) {
    Write-Host "    Install: powershell -ExecutionPolicy Bypass -File `"$PSCommandPath`" -SkipBuild -Install"
    return
}

$installedExe = Join-Path $InstallDir $ExeName
Stop-RunningInstance $(if (Test-Path $installedExe) { $installedExe } else { Join-Path $AppDir $ExeName })

Write-Host "==> Installing to $InstallDir..."
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
Copy-Item -Path (Join-Path $AppDir '*') -Destination $InstallDir -Recurse -Force

New-Shortcut $StartMenuLink $installedExe $InstallDir
if (-not $NoDesktopShortcut) { New-Shortcut $DesktopLink $installedExe $InstallDir }

$sizeKb = [int]((Get-ChildItem -LiteralPath $InstallDir -Recurse -File | Measure-Object Length -Sum).Sum / 1KB)
$uninstallCmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $InstallDir 'package-windows.ps1')`" -Uninstall -InstallDir `"$InstallDir`""
New-Item -Path $UninstallKey -Force | Out-Null
$props = @{
    DisplayName     = $AppName
    DisplayVersion  = $Version
    Publisher       = 'arloor'
    DisplayIcon     = "$installedExe,0"
    InstallLocation = $InstallDir
    UninstallString = $uninstallCmd
    URLInfoAbout    = 'https://github.com/arloor-dev/rust_http_proxy'
}
foreach ($name in $props.Keys) {
    New-ItemProperty -Path $UninstallKey -Name $name -Value $props[$name] -PropertyType String -Force | Out-Null
}
New-ItemProperty -Path $UninstallKey -Name 'EstimatedSize' -Value $sizeKb -PropertyType DWord -Force | Out-Null
New-ItemProperty -Path $UninstallKey -Name 'NoModify' -Value 1 -PropertyType DWord -Force | Out-Null
New-ItemProperty -Path $UninstallKey -Name 'NoRepair' -Value 1 -PropertyType DWord -Force | Out-Null

Write-Host "==> Installed $AppName $Version"
Write-Host "    Exe:       $installedExe"
Write-Host "    Uninstall: Settings > Apps, or $uninstallCmd"

if (-not $NoLaunch) {
    Start-Process -FilePath $installedExe -WorkingDirectory $InstallDir
}
