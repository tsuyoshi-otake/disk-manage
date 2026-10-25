# Compile installer\setup.iss into installer\out\disk-manage-vX.Y.Z-setup.exe.
# Usage (after the release builds of the root crate and gui\):
#   pwsh -File scripts\build-installer.ps1 [-IsccPath <ISCC.exe>] [-PayloadDir <dir>] [-GuiDir <dir>]
# The version comes from Cargo.toml and must agree with gui\Cargo.toml and
# gui\tauri.conf.json, so the installer can never carry a different version
# than the binaries it ships.
[CmdletBinding()]
param(
  [string]$IsccPath,
  [string]$PayloadDir,
  [string]$GuiDir
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not $PayloadDir) { $PayloadDir = Join-Path $root 'target\release' }
if (-not $GuiDir) { $GuiDir = Join-Path $root 'gui\target\release' }
$PayloadDir = [IO.Path]::GetFullPath($PayloadDir)
$GuiDir = [IO.Path]::GetFullPath($GuiDir)

function Get-Version([string]$path, [string]$pattern) {
  $m = [regex]::Match([IO.File]::ReadAllText($path), $pattern)
  if (-not $m.Success) { throw "no version in $path" }
  $m.Groups[1].Value
}
# `\r?$`: the files are stored with LF but a Windows checkout may hand us CRLF
$version = Get-Version (Join-Path $root 'Cargo.toml') '(?ms)^\[package\].*?^version = "([0-9]+\.[0-9]+\.[0-9]+)"\r?$'
$guiVersion = Get-Version (Join-Path $root 'gui\Cargo.toml') '(?ms)^\[package\].*?^version = "([^"]+)"\r?$'
$tauriVersion = (Get-Content -Raw (Join-Path $root 'gui\tauri.conf.json') | ConvertFrom-Json).version
if ($guiVersion -ne $version -or $tauriVersion -ne $version) {
  throw "version mismatch: Cargo.toml $version, gui\Cargo.toml $guiVersion, gui\tauri.conf.json $tauriVersion"
}

foreach ($f in (Join-Path $PayloadDir 'partmove.exe'), (Join-Path $PayloadDir 'ssdclone.exe'), (Join-Path $GuiDir 'disk-manage-gui.exe')) {
  if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "payload missing: $f (build --release first)" }
}

function Resolve-Iscc {
  if ($IsccPath) {
    if (-not (Test-Path -LiteralPath $IsccPath -PathType Leaf)) { throw "ISCC is missing: $IsccPath" }
    return [IO.Path]::GetFullPath($IsccPath)
  }
  $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $candidates = @(
    $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe' }),
    $(if (${env:ProgramFiles(x86)}) { Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe' }),
    $(if ($env:ProgramFiles) { Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe' })
  ) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) }
  if ($candidates) { return @($candidates)[0] }
  throw 'Inno Setup 6 compiler (ISCC.exe) was not found (winget install JRSoftware.InnoSetup)'
}
# setup.iss itself refuses an Inno Setup older than 6.6 (ISCC.exe has no
# version resource to check here)
$iscc = Resolve-Iscc

$out = Join-Path $root "installer\out\disk-manage-v$version-setup.exe"
if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out }
& $iscc /Q "/DAppVersion=$version" "/DPayloadDir=$PayloadDir" "/DGuiDir=$GuiDir" (Join-Path $root 'installer\setup.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
if (-not (Test-Path -LiteralPath $out -PathType Leaf)) { throw "ISCC reported success but $out is missing" }

$hash = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host "$iscc -> $out"
Write-Host "sha256 $hash  $((Get-Item -LiteralPath $out).Length) bytes"
