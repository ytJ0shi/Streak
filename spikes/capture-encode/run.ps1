# Usage: .\run.ps1 [args for spike-capture-encode]   (adds FFmpeg DLLs to PATH, runs the release exe)
$root = Resolve-Path "$PSScriptRoot\..\.."
$env:PATH = "$root\third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\bin;$env:PATH"
& "$root\target\release\spike-capture-encode.exe" @args
