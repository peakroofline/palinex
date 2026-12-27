# Builds Palinex and packs it for Windows. Needs the .NET SDK 8.
#   packaging\pack.ps1 -Out dist
# Run it again with a newer version and the same -Out: the folder then also
# holds the delta from the release before. The folder is the update feed.
param(
  [Parameter(Mandatory)] [string] $Out,
  [string] $Version,
  [string] $Bin,
  # For example: 'signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 {{file}}'
  [string] $Sign
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path $PSScriptRoot
if (-not $Version) {
  $Version = [regex]::Match((Get-Content "$root\Cargo.toml" -Raw), '(?s)\[workspace\.package\].*?version = "([^"]+)"').Groups[1].Value
}
if (-not $Bin) {
  cargo build --locked -p palinex --profile release-lean --manifest-path "$root\Cargo.toml"
  $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$root\target" }
  $Bin = "$target\release-lean\palinex.exe"
}
$tools = Join-Path $env:LOCALAPPDATA 'palinex-tools'
if (-not (Test-Path "$tools\vpk.exe")) { dotnet tool install vpk --version 1.2.161 --tool-path $tools }
$work = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
try {
  Copy-Item $Bin "$work\palinex.exe"
  Copy-Item "$root\LICENSE", "$root\NOTICE" $work
  # Never 'palinex': the installer empties the folder %LocalAppData%\<packId>,
  # and %LocalAppData%\palinex holds the user's database.
  $options = @('--packId', 'PalinexApp', '--packTitle', 'Palinex', '--packAuthors', 'Palinex', '--packVersion', $Version,
    '--packDir', $work, '--mainExe', 'palinex.exe', '--outputDir', $Out, '--icon', "$root\crates\px-ui\assets\icon.ico")
  if ($Sign) { $options += @('--signTemplate', $Sign) }
  & "$tools\vpk.exe" pack @options
} finally {
  Remove-Item -Recurse -Force $work
}
Get-ChildItem $Out | Select-Object Name, Length
