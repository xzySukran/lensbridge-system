# Build LensBridge for Windows and produce ONE file: target\release\setupinstaller.exe
# (app + virtual-camera driver embedded). Run from system\ with the Rust MSVC toolchain.
#
#   .\desktop\build-windows.ps1 `
#       -Server  wss://lensbridge-signal.AKUN.workers.dev/ws `
#       -Phone   https://lensbridge-cam.AKUN.workers.dev/ `
#       -Update  https://lensbridge.AKUN.workers.dev/latest.json
param(
    [Parameter(Mandatory = $true)][string]$Server,
    [Parameter(Mandatory = $true)][string]$Phone,
    [string]$Update = ""
)
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$env:LB_DEFAULT_SERVER = $Server
$env:LB_PHONE_URL = $Phone
$env:LB_UPDATE_URL = $Update

# 1) app + driver, 2) installer that embeds them (build.rs reads target\release)
cargo build --release -p lensbridge -p lensbridge-vcam
if ($LASTEXITCODE -ne 0) { throw "build failed" }
cargo build --release -p setupinstaller
if ($LASTEXITCODE -ne 0) { throw "installer build failed" }

$exe = 'target\release\setupinstaller.exe'
$hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
$version = (Get-Content VERSION).Trim()
Write-Host "OK  $exe  v$version  sha256=$hash"
