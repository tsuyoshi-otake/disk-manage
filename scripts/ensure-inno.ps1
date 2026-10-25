# CI: install a pinned Inno Setup for the current user and print ISCC.exe's path.
# The runner image's Inno Setup version drifts and may predate 6.6 (`WizardStyle=modern dynamic`),
# so CI always uses this one. The download is checked against the SHA-256 that winget's manifest
# for JRSoftware.InnoSetup 6.7.3 lists.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$version = '6.7.3'
$url = 'https://github.com/jrsoftware/issrc/releases/download/is-6_7_3/innosetup-6.7.3.exe'
$sha256 = '9c73c3bae7ed48d44112a0f48e66742c00090bdb5bef71d9d3c056c66e97b732'
$dir = Join-Path $env:RUNNER_TEMP "innosetup-$version"
$iscc = Join-Path $dir 'ISCC.exe'

if (-not (Test-Path -LiteralPath $iscc)) {
  $exe = Join-Path $env:RUNNER_TEMP "innosetup-$version.exe"
  Invoke-WebRequest -Uri $url -OutFile $exe -UseBasicParsing
  $got = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($got -ne $sha256) { throw "innosetup-$version.exe sha256 $got, expected $sha256" }
  $p = Start-Process -FilePath $exe -Wait -PassThru -ArgumentList @(
    '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-', '/CURRENTUSER', "/DIR=$dir")
  if ($p.ExitCode -ne 0) { throw "Inno Setup installer exited with $($p.ExitCode)" }
  if (-not (Test-Path -LiteralPath $iscc)) { throw "ISCC.exe missing after install: $iscc" }
}
$iscc
