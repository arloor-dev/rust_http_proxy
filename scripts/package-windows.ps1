<#
.SYNOPSIS
  Package (and optionally install) mitm-desktop on Windows.

.DESCRIPTION
  Default:     build release and produce mitm-desktop\dist\MITM Desktop\mitm-desktop.exe plus a zip.
  -Install:    also install for the current user (no admin needed):
                 %LOCALAPPDATA%\Programs\MITM Desktop\mitm-desktop.exe
                 Start Menu + Desktop shortcuts, "Apps & features" uninstall entry.
               A running instance is asked to quit gracefully first so it restores the system proxy.
  -Uninstall:  remove the installed app, shortcuts, login autostart and uninstall entry.
               User data (%LOCALAPPDATA%\rust-http-proxy-mitm, %APPDATA%\rust-http-proxy-mitm) is kept.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File mitm-desktop\scripts\package-windows.ps1 -Install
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

$RootDir = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$CrateDir = Join-Path $RootDir 'mitm-desktop'
$Version = (Select-String -Path (Join-Path $CrateDir 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$DistDir = Join-Path $CrateDir 'dist'
$AppDir = Join-Path $DistDir $AppName
$BinPath = Join-Path $CrateDir "target\release\$ExeName"

if (-not $SkipBuild) {
    Write-Host "==> Building mitm-desktop $Version (release)..."
    & cargo build --manifest-path (Join-Path $CrateDir 'Cargo.toml') --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}
if (-not (Test-Path $BinPath)) { throw "release binary not found at $BinPath" }

Write-Host "==> Staging $AppDir..."
if (Test-Path $AppDir) { Remove-Item -LiteralPath $AppDir -Recurse -Force }
New-Item -ItemType Directory -Path $AppDir -Force | Out-Null
Copy-Item -LiteralPath $BinPath -Destination (Join-Path $AppDir $ExeName)
Copy-Item -LiteralPath $PSCommandPath -Destination (Join-Path $AppDir 'package-windows.ps1')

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
Copy-Item -Path (Join-Path $AppDir '*') -Destination $InstallDir -Force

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
    URLInfoAbout    = 'https://github.com/arloor/rust_http_proxy'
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
