# Builds the UI, release binaries and the per-user NSIS installer. Output path is printed at the end.
param([switch]$SkipRecorderBuild)  # reuse an existing target\release\streak.exe (e.g. when it is running and locked)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$ff = Join-Path $root 'third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\bin'
$env:PATH = "$ff;$env:PATH"

npm --prefix ui install --no-audit --no-fund
if ($LASTEXITCODE) { throw 'npm install failed' }
npm --prefix ui run build
if ($LASTEXITCODE) { throw 'ui build failed' }
if (-not $SkipRecorderBuild) { cargo build --release -p streak }
if ($LASTEXITCODE) { throw 'cargo build streak failed' }

# Extra files installed next to streak-ui.exe are added by installer/hooks.nsh via a generated include (avoids tauri-build copying onto running binaries).
$files = @(Get-Item (Join-Path $root 'target\release\streak.exe')) +
  @(Get-ChildItem $ff -File | Where-Object { $_.Extension -eq '.dll' -or $_.Name -eq 'ffmpeg.exe' })
$inst = Join-Path $root 'target\streak-files.nsh'
$nsh = @('!macro STREAK_INSTALL_FILES') + ($files | ForEach-Object { "  File `"$($_.FullName)`"" }) + '!macroend' +
  '!macro STREAK_DELETE_FILES' + ($files | ForEach-Object { "  Delete `"`$INSTDIR\$($_.Name)`"" }) + '!macroend'
$nsh | Set-Content $inst -Encoding ascii
$env:STREAK_FILES_NSH = $inst
$cfg = Join-Path $env:TEMP 'streak-bundle.json'
@{ build = @{ beforeBuildCommand = '' } } | ConvertTo-Json | Set-Content $cfg -Encoding ascii

Push-Location crates\streak-ui
& (Join-Path $root 'ui\node_modules\.bin\tauri.cmd') build --config $cfg --bundles nsis
$code = $LASTEXITCODE
Pop-Location
if ($code) { throw 'tauri build failed' }

$out = Get-ChildItem (Join-Path $root 'target\release\bundle\nsis\*-setup.exe') | Sort-Object LastWriteTime | Select-Object -Last 1
"Installer: $($out.FullName) ($([math]::Round($out.Length/1MB,1)) MB)"
