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

# Optional code signing (removes "Unknown publisher" and builds SmartScreen reputation):
#   LB_SIGN_PFX_BASE64   = base64 of a code-signing certificate (.pfx)
#   LB_SIGN_PFX_PASSWORD = its password
# Without them the files are built unsigned.
function Sign-Files([string[]]$Files) {
    if (-not $env:LB_SIGN_PFX_BASE64) { Write-Host "signing skipped (no certificate configured)"; return }
    $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $signtool) { throw "signtool.exe not found (Windows SDK)" }
    $pfx = Join-Path $env:RUNNER_TEMP 'lb-sign.pfx'
    if (-not $env:RUNNER_TEMP) { $pfx = Join-Path $env:TEMP 'lb-sign.pfx' }
    [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:LB_SIGN_PFX_BASE64))
    try {
        & $signtool.FullName sign /fd SHA256 /f $pfx /p $env:LB_SIGN_PFX_PASSWORD `
            /tr http://timestamp.digicert.com /td SHA256 /d "LensBridge" @Files
        if ($LASTEXITCODE -ne 0) { throw "signing failed" }
    } finally { Remove-Item $pfx -Force -ErrorAction SilentlyContinue }
}

# 1) app + driver, 2) sign them, 3) installer that embeds them (build.rs reads target\release), 4) sign it
cargo build --release -p lensbridge -p lensbridge-vcam
if ($LASTEXITCODE -ne 0) { throw "build failed" }
Sign-Files @('target\release\lensbridge.exe', 'target\release\lensbridge_vcam.dll')
cargo build --release -p setupinstaller
if ($LASTEXITCODE -ne 0) { throw "installer build failed" }
Sign-Files @('target\release\setupinstaller.exe')

$exe = 'target\release\setupinstaller.exe'
$hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
$version = (Get-Content VERSION).Trim()
Write-Host "OK  $exe  v$version  sha256=$hash"
