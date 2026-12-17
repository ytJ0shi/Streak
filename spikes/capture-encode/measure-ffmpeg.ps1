# Baseline: ffmpeg CLI zero-copy gfxcapture -> *_amf. Prints CPU time (kernel+user) and peak working set of the ffmpeg process.
param([int]$Seconds = 30, [int]$Fps = 60, [string]$Codec = "hevc_amf", [string]$Bitrate = "20M", [string]$Out = "$PSScriptRoot\out\ffmpeg-cli.mp4")
$root = Resolve-Path "$PSScriptRoot\..\.."
$ff = "$root\third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\bin\ffmpeg.exe"
# gfxcapture emits BGRA d3d11 frames; hevc_amf takes them directly (AMF converts to NV12 internally).
# (scale_d3d11=format=nv12 fails here: "Could not create the texture 80070057", array NV12 textures.)
$vf = "gfxcapture=monitor_idx=0:capture_cursor=0:display_border=0:max_framerate=$Fps"
$a = @("-y","-hide_banner","-filter_complex",$vf,"-t","$Seconds","-fps_mode","cfr","-r","$Fps","-c:v",$Codec,"-usage","lowlatency","-quality","speed","-rc","vbr_peak","-b:v",$Bitrate,"-maxrate","30M","-g","$($Fps*2)","-bf","0",$Out)
Write-Host $ff ($a -join " ")
$p = Start-Process -FilePath $ff -ArgumentList $a -PassThru -NoNewWindow
$h = $p.Handle
$peak = 0
while (-not $p.HasExited) { $p.Refresh(); $peak = [Math]::Max($peak, $p.PeakWorkingSet64); Start-Sleep -Milliseconds 500 }
$wall = ($p.ExitTime - $p.StartTime).TotalSeconds
$cpu = $p.TotalProcessorTime.TotalSeconds
"exit {0} | wall {1:N2}s | CPU {2:N2}s = {3:N1}% of one core | peak WS {4:N0} MB" -f $p.ExitCode, $wall, $cpu, ($cpu/$wall*100), ($peak/1MB)
