# Writes latest.json (the update manifest) next to a signed installer. Needs <installer>.sig.
# `notes` are the CHANGELOG.md sections of this version and the ones before it, so someone who skips
# versions sees all of them.
param(
  [Parameter(Mandatory)][string]$Installer,
  [Parameter(Mandatory)][string]$Version,
  [string]$Repo = 'ytJ0shi/Streak',
  [string]$Changelog = (Join-Path $PSScriptRoot '..\CHANGELOG.md')
)
$ErrorActionPreference = 'Stop'
$file = Get-Item -LiteralPath $Installer

# At most 10 versions and 8 KB, cut between sections; the released version is always included.
$notes = ''
$count = 0
foreach ($section in [regex]::Split((Get-Content -LiteralPath $Changelog -Raw -Encoding UTF8), '(?m)^(?=## )')) {
  if ($section -notmatch '^## +(\d+\.\d+\.\d+)[ \t]*\r?\n') { continue }
  if ($count -eq 0 -and $Matches[1] -ne $Version) { continue }
  $next = ("$notes`n`n" + $section.Replace("`r`n", "`n").Trim()).Trim()
  if ($count -gt 0 -and ($count -ge 10 -or [Text.Encoding]::UTF8.GetByteCount($next) -gt 8KB)) { break }
  $notes = $next
  $count++
}
if ($count -eq 0) { throw "CHANGELOG.md has no section for $Version" }

$manifest = @{
  version   = $Version
  notes     = $notes
  pub_date  = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
  platforms = @{
    'windows-x86_64' = @{
      signature = (Get-Content -LiteralPath "$($file.FullName).sig" -Raw).Trim()
      url       = "https://github.com/$Repo/releases/download/v$Version/$($file.Name)"
    }
  }
}
# Without a BOM: the updater's JSON parser rejects one.
[IO.File]::WriteAllText((Join-Path $file.DirectoryName 'latest.json'), ($manifest | ConvertTo-Json -Depth 4))
