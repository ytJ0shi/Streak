# Samples private working set (sum of streak-ui + WebView2 descendants) and CPU. Usage: measure.ps1 -Seconds 60 -Interval 2
param([int]$Seconds=60,[int]$Interval=2)
$root = Get-Process streak-ui -ErrorAction Stop | Select-Object -First 1
function Tree($pid0){ $all=Get-CimInstance Win32_Process; $ids=@($pid0); $q=@($pid0)
  while($q.Count){ $p=$q[0]; $q=$q[1..($q.Count)]; foreach($c in $all|?{$_.ParentProcessId -eq $p}){ $ids+=$c.ProcessId; $q+=$c.ProcessId } }; $ids }
$ids = Tree $root.Id
$prev=@{}; foreach($i in $ids){ $pr=Get-Process -Id $i -ErrorAction SilentlyContinue; if($pr){$prev[$i]=$pr.TotalProcessorTime.TotalSeconds} }
$t0=Get-Date; $rows=@()
while(((Get-Date)-$t0).TotalSeconds -lt $Seconds){
  Start-Sleep $Interval
  $ids = Tree $root.Id
  $ws=0; $cpu=0
  foreach($i in $ids){ $pr=Get-Process -Id $i -ErrorAction SilentlyContinue; if(-not $pr){continue}
    $c=$pr.TotalProcessorTime.TotalSeconds; if($prev.ContainsKey($i)){$cpu+=($c-$prev[$i])}; $prev[$i]=$c }
  $cn = (Get-Counter '\Process(*)\Working Set - Private' -ErrorAction SilentlyContinue).CounterSamples
  $map = @{}; foreach($p in (Get-Process | ?{$ids -contains $_.Id})){ $map[$p.Id]=$p }
  $names = Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "Name LIKE '%'" | ?{$ids -contains $_.IDProcess}
  $ws = ($names | Measure-Object -Property WorkingSetPrivate -Sum).Sum/1MB
  $rows += [pscustomobject]@{t=[int]((Get-Date)-$t0).TotalSeconds; procs=$ids.Count; privWS_MB=[math]::Round($ws,1); cpu_pct_of_1core=[math]::Round($cpu/$Interval*100,1)}
  $rows[-1] | Out-String -Stream | ?{$_.Trim()} | Out-Null
}
$rows | Format-Table | Out-String | Write-Host
$rows | Export-Csv "$PSScriptRoot\out\measure.csv" -NoTypeInformation
