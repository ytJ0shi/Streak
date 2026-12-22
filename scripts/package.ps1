# Builds the UI, release binaries and the per-user NSIS installer. Output path is printed at the end.
# With TAURI_SIGNING_PRIVATE_KEY set (key or path to it) the installer is also signed (<installer>.sig) for
# in-app updates; without it the build is unsigned.
param([switch]$SkipRecorderBuild)  # reuse an existing target\release\streak.exe (e.g. when it is running and locked)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$ff = Join-Path $root 'third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\bin'
$env:PATH = "$ff;$env:PATH"

# Release binaries must not embed the builder's username/paths: remap them (packaging only; dev builds are unchanged).
$sep = [char]0x1f
$remap = @("--remap-path-prefix=$root=.", "--remap-path-prefix=$env:USERPROFILE\.cargo=.cargo", "--remap-path-prefix=$env:USERPROFILE\.rustup=.rustup", "--remap-path-prefix=$env:USERPROFILE=~", '-Clink-arg=/PDBALTPATH:%_PDB%')
$env:CARGO_ENCODED_RUSTFLAGS = $remap -join $sep

# Run inside ui/ via npm.cmd: "npm --prefix ui install" ignores the prefix on the GitHub runner.
Push-Location ui
npm.cmd install --no-audit --no-fund
if ($LASTEXITCODE) { throw 'npm install failed' }
npm.cmd run build
if ($LASTEXITCODE) { throw 'ui build failed' }
Pop-Location
if (-not $SkipRecorderBuild) { cargo build --release -p streak }
if ($LASTEXITCODE) { throw 'cargo build streak failed' }

# Licenses: FFmpeg texts + generated THIRD_PARTY_NOTICES.txt (Rust crates via cargo-about, npm runtime packages, FFmpeg notice).
if (-not (Get-Command cargo-about -ErrorAction SilentlyContinue)) { throw 'cargo-about missing: cargo install cargo-about --locked --features cli' }
$lic = Join-Path $root 'target\licenses'
Remove-Item $lic -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $lic | Out-Null
Copy-Item (Join-Path $root 'third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\LICENSE.txt') (Join-Path $lic 'FFmpeg-LICENSE.txt')
Copy-Item (Join-Path $root 'scripts\licenses\GPL-3.0.txt') $lic
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $lic 'Streak-LICENSE.txt')
$notice = Join-Path $lic 'THIRD_PARTY_NOTICES.txt'
$parts = @('Streak third-party notices', '', 'Streak itself: GPL-3.0, see Streak-LICENSE.txt. Source code: https://github.com/ytJ0shi/Streak', '', 'FFmpeg license texts: FFmpeg-LICENSE.txt (LGPLv3) and GPL-3.0.txt, next to this file.', '', (Get-Content (Join-Path $root 'scripts\licenses\ffmpeg-notice.txt') -Raw))
foreach ($m in 'streak', 'streak-ui') {
  $o = Join-Path $lic "about-$m.txt"
  cargo about generate --config scripts\about.toml --manifest-path "crates\$m\Cargo.toml" scripts\about.hbs -o $o
  if ($LASTEXITCODE) { throw "cargo about failed for $m" }
  $parts += "`n#### Rust crates linked into $m.exe`n", (Get-Content $o -Raw)
  Remove-Item $o
}
$parts += "`n#### npm packages bundled into the UI (@tauri-apps/api, @tauri-apps/plugin-dialog [MIT OR Apache-2.0], svelte, clsx, esm-env)`n"
foreach ($f in 'svelte\LICENSE.md', '@tauri-apps\api\LICENSE-MIT', '@tauri-apps\api\LICENSE-APACHE-2.0', 'clsx\license', 'esm-env\LICENSE') {
  $parts += "---- $f ----", (Get-Content (Join-Path $root "ui\node_modules\$f") -Raw), ''
}
$parts | Set-Content $notice -Encoding utf8

# Extra files installed next to streak-ui.exe are added by installer/hooks.nsh via a generated include (avoids tauri-build copying onto running binaries).
$files = @(Get-Item (Join-Path $root 'target\release\streak.exe')) +
  @(Get-ChildItem $lic -File) +
  @(Get-ChildItem $ff -File | Where-Object { $_.Extension -eq '.dll' -or $_.Name -eq 'ffmpeg.exe' })
$inst = Join-Path $root 'target\streak-files.nsh'
$nsh = @('!macro STREAK_INSTALL_FILES') + ($files | ForEach-Object { "  File `"$($_.FullName)`"" }) + '!macroend' +
  '!macro STREAK_DELETE_FILES' + ($files | ForEach-Object { "  Delete `"`$INSTDIR\$($_.Name)`"" }) + '!macroend'
$nsh | Set-Content $inst -Encoding ascii
$env:STREAK_FILES_NSH = $inst
$cfg = Join-Path $env:TEMP 'streak-bundle.json'
$sign = [bool]$env:TAURI_SIGNING_PRIVATE_KEY
@{ build = @{ beforeBuildCommand = '' }; bundle = @{ createUpdaterArtifacts = $sign } } | ConvertTo-Json | Set-Content $cfg -Encoding ascii

# A .sig left over from an earlier build would not match the new installer.
Remove-Item (Join-Path $root 'target\release\bundle\nsis\*.sig') -ErrorAction SilentlyContinue
Push-Location crates\streak-ui
& (Join-Path $root 'ui\node_modules\.bin\tauri.cmd') build --config $cfg --bundles nsis
$code = $LASTEXITCODE
Pop-Location
if ($code) { throw 'tauri build failed' }

$out = Get-ChildItem (Join-Path $root 'target\release\bundle\nsis\*-setup.exe') | Sort-Object LastWriteTime | Select-Object -Last 1
"Installer: $($out.FullName) ($([math]::Round($out.Length/1MB,1)) MB)"
if ($sign) {
  if (-not (Test-Path "$($out.FullName).sig")) { throw 'signing key set, but no .sig was produced' }
  "Signature: $($out.FullName).sig"
}
