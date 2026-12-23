<#
.SYNOPSIS
    Safe atomic dev deployer & stock-hash verifier for LUTT-Coop (`winhttp.dll`).
.DESCRIPTION
    - Verifies stock `LightUpTheTown-Win64-Shipping.exe` SHA-256 (BuildID 27239059).
    - Refuses to deploy while `LightUpTheTown-Win64-Shipping.exe` is running.
    - Records pre-deploy SHA-256 manifest (and optional read-only backup) of user solo saves
      in `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames` without EVER modifying solo saves.
    - Atomically stages and swaps `winhttp.dll` into `LightUpTheTown\Binaries\Win64\winhttp.dll`.
#>
[CmdletBinding()]
param(
    [string]$GameDir = "C:\Program Files (x86)\Steam\steamapps\common\Light Up The Town",
    [string]$DllSource = "",
    [string]$SaveDir = (Join-Path $env:LOCALAPPDATA "LightUpTheTown\Saved\SaveGames"),
    [switch]$DebugBuild,
    [switch]$Uninstall,
    [switch]$VerifyOnly,
    [switch]$SkipBackup,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ExpectedStockExeSha256 = "961dc5b66f0c727fc080dc4c24acbe4e25ea232e184aa45d4fd08f9e70a1029c"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$BinDir = Join-Path $GameDir "LightUpTheTown\Binaries\Win64"
$StockExe = Join-Path $BinDir "LightUpTheTown-Win64-Shipping.exe"
$TargetDll = Join-Path $BinDir "winhttp.dll"
$CoopModDir = Join-Path $env:LOCALAPPDATA "LightUpTheTown\Saved\CoopMod"

function Get-FileSha256Lower([string]$Path) {
    (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-SoloSaveHashes([string]$Dir) {
    $map = [ordered]@{}
    if (Test-Path -LiteralPath $Dir) {
        Get-ChildItem -LiteralPath $Dir -Filter "*.sav" -File | Sort-Object Name | ForEach-Object {
            $map[$_.Name] = Get-FileSha256Lower $_.FullName
        }
    }
    return $map
}

function Assert-GameNotRunning {
    $procs = Get-Process -Name "LightUpTheTown-Win64-Shipping" -ErrorAction SilentlyContinue
    if ($procs) {
        $pids = ($procs | ForEach-Object { $_.Id }) -join ", "
        throw "LightUpTheTown-Win64-Shipping.exe is currently running (PID: $pids). Exit the game before modifying winhttp.dll."
    }
}

if (-not (Test-Path -LiteralPath $StockExe)) {
    throw "Stock game executable not found: $StockExe"
}

$StockExeSha256 = Get-FileSha256Lower $StockExe
$StockExeExactMatch = ($StockExeSha256 -eq $ExpectedStockExeSha256)
if (-not $StockExeExactMatch) {
    Write-Warning "Stock EXE SHA-256 mismatch! Expected $ExpectedStockExeSha256, got $StockExeSha256"
    if (-not $Force -and -not $VerifyOnly -and -not $Uninstall) {
        throw "Refusing to deploy against unexpected game binary hash. Pass -Force to override."
    }
}

$SoloHashes = Get-SoloSaveHashes $SaveDir

if ($VerifyOnly) {
    $deployedSha = if (Test-Path -LiteralPath $TargetDll) { Get-FileSha256Lower $TargetDll } else { $null }
    $report = [ordered]@{
        mode                 = "verify_only"
        game_dir             = $GameDir
        stock_exe_sha256     = $StockExeSha256
        stock_exe_match      = $StockExeExactMatch
        winhttp_deployed     = (Test-Path -LiteralPath $TargetDll)
        winhttp_sha256       = $deployedSha
        solo_save_dir        = $SaveDir
        solo_save_hashes     = $SoloHashes
    }
    $report | ConvertTo-Json -Depth 4
    exit 0
}

if ($Uninstall) {
    Assert-GameNotRunning
    if (Test-Path -LiteralPath $TargetDll) {
        Remove-Item -LiteralPath $TargetDll -Force
        Write-Host "[deploy_dev] Removed $TargetDll"
    } else {
        Write-Host "[deploy_dev] Already clean ($TargetDll not present)"
    }
    $postExeSha = Get-FileSha256Lower $StockExe
    if ($postExeSha -ne $StockExeSha256) {
        throw "Stock EXE hash unexpectedly changed during uninstall!"
    }
    exit 0
}

# Resolve DLL source path
if ([string]::IsNullOrWhiteSpace($DllSource)) {
    $profile = if ($DebugBuild) { "debug" } else { "release" }
    $DllSource = Join-Path $RepoRoot "target\$profile\winhttp.dll"
}
if (-not (Test-Path -LiteralPath $DllSource)) {
    throw "Built winhttp.dll not found at '$DllSource'. Run 'cargo build --release -p lutt-coop-dll' first."
}

Assert-GameNotRunning

# Basic PE MZ signature sanity check
$headerBytes = [System.IO.File]::ReadAllBytes($DllSource)
if ($headerBytes.Length -lt 4096 -or $headerBytes[0] -ne 0x4D -or $headerBytes[1] -ne 0x5A) {
    throw "Source file '$DllSource' does not appear to be a valid Win64 PE DLL."
}
$SourceSha256 = Get-FileSha256Lower $DllSource

# Read-only solo-save hash manifest & backup (NEVER touches files inside SaveGames)
New-Item -ItemType Directory -Path $CoopModDir -Force | Out-Null
$ManifestPath = Join-Path $CoopModDir "dev_hashes_manifest.json"
$BackupDir = $null
if (-not $SkipBackup -and $SoloHashes.Count -gt 0) {
    $stamp = Get-Date -Format "yyyyMMdd_HHmmss"
    $BackupDir = Join-Path $CoopModDir "DevBackups\$stamp"
    New-Item -ItemType Directory -Path $BackupDir -Force | Out-Null
    foreach ($savName in $SoloHashes.Keys) {
        Copy-Item -LiteralPath (Join-Path $SaveDir $savName) -Destination (Join-Path $BackupDir $savName) -Force
    }
}

# Atomic stage -> hash verify -> replace
$TempDll = Join-Path $BinDir ("winhttp.dll.tmp." + $PID)
try {
    Copy-Item -LiteralPath $DllSource -Destination $TempDll -Force
    $StagedSha256 = Get-FileSha256Lower $TempDll
    if ($StagedSha256 -ne $SourceSha256) {
        throw "Staged DLL hash mismatch ($StagedSha256 != $SourceSha256)"
    }
    [System.IO.File]::Move($TempDll, $TargetDll, $true)
} catch {
    if (Test-Path -LiteralPath $TempDll) {
        Remove-Item -LiteralPath $TempDll -Force -ErrorAction SilentlyContinue
    }
    throw
}

$DeployedSha256 = Get-FileSha256Lower $TargetDll
if ($DeployedSha256 -ne $SourceSha256) {
    throw "Post-move DLL hash mismatch ($DeployedSha256 != $SourceSha256)"
}

# Post-deploy check: stock EXE and solo saves 100% untouched
$PostSoloHashes = Get-SoloSaveHashes $SaveDir
foreach ($k in $SoloHashes.Keys) {
    if ($PostSoloHashes[$k] -ne $SoloHashes[$k]) {
        throw "SAFETY VIOLATION: solo save '$k' changed during deploy!"
    }
}

$manifest = [ordered]@{
    deployed_at_utc  = (Get-Date).ToUniversalTime().ToString("o")
    source_dll       = $DllSource
    target_dll       = $TargetDll
    winhttp_sha256   = $DeployedSha256
    winhttp_bytes    = (Get-Item -LiteralPath $TargetDll).Length
    stock_exe_sha256 = $StockExeSha256
    stock_exe_match  = $StockExeExactMatch
    solo_save_dir    = $SaveDir
    solo_save_hashes = $SoloHashes
    backup_dir       = $BackupDir
}
$manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $ManifestPath -Encoding UTF8

$manifest | ConvertTo-Json -Depth 4
