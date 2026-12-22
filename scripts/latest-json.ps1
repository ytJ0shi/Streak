# Writes latest.json (the update manifest) next to a signed installer. Needs <installer>.sig.
param(
  [Parameter(Mandatory)][string]$Installer,
  [Parameter(Mandatory)][string]$Version,
  [string]$Repo = 'ytJ0shi/Streak'
)
$ErrorActionPreference = 'Stop'
$file = Get-Item -LiteralPath $Installer
$manifest = @{
  version   = $Version
  notes     = "Streak $Version"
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
