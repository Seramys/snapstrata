# Build the Snapstrata installer.
#
#  1. build the main app (release)
#  2. pack it into a zstd payload with a JSON manifest
#  3. build the installer UI shell
#  4. append the payload to the shell and write the trailer
#
# Output: installer/dist/Snapstrata-Setup.exe

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$installer = $PSScriptRoot

Write-Host "== 1/4 build app ==" -ForegroundColor Cyan
Push-Location (Join-Path $root 'src-tauri')
cargo build --release --bin chronos
Pop-Location

$appExe = Join-Path $root 'src-tauri\target\release\chronos.exe'
if (-not (Test-Path $appExe)) { throw "app exe missing: $appExe" }

Write-Host "== 2/4 build payload ==" -ForegroundColor Cyan
$stage = Join-Path $installer 'payload'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage | Out-Null

# The payload holds exactly the files the installer writes.
$name = 'snapstrata.exe'
Copy-Item $appExe (Join-Path $stage $name)

$packed = Join-Path $installer 'payload.zst'
if (Test-Path $packed) { Remove-Item $packed }
Push-Location $installer
cargo run --release --quiet --bin pack -- $stage $packed
Pop-Location
if (-not (Test-Path $packed)) { throw "payload build failed" }

Write-Host "== 3/4 build shell ==" -ForegroundColor Cyan
Push-Location $installer
cargo build --release --bin snapstrata-setup
Pop-Location

$shell = Join-Path $installer 'target\release\snapstrata-setup.exe'
if (-not (Test-Path $shell)) { throw "shell exe missing: $shell" }

Write-Host "== 4/4 append payload ==" -ForegroundColor Cyan
$dist = Join-Path $installer 'dist'
New-Item -ItemType Directory -Path $dist -Force | Out-Null
$out = Join-Path $dist 'Snapstrata-Setup.exe'

$shellBytes = [System.IO.File]::ReadAllBytes($shell)
$payloadBytes = [System.IO.File]::ReadAllBytes($packed)

$fs = [System.IO.File]::Create($out)
try {
    $fs.Write($shellBytes, 0, $shellBytes.Length)
    $fs.Write($payloadBytes, 0, $payloadBytes.Length)
    $fs.Write([BitConverter]::GetBytes([uint64]$payloadBytes.Length), 0, 8)
    $fs.Write([System.Text.Encoding]::ASCII.GetBytes('SNAPPAY1'), 0, 8)
} finally { $fs.Close() }

Write-Host ""
Write-Host ("done: {0} ({1:N1} MB)" -f $out, ((Get-Item $out).Length / 1MB)) -ForegroundColor Green
