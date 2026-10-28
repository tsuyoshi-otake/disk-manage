# The pre-merge checks (what CI ran before it was retired): tests and clippy (no warnings) for
# the root crate and gui\, and every TLC config (good ones pass, Bug* ones violate their
# invariant). Paste the summary into the PR.
#   pwsh -File scripts\check.ps1 [-Skip tlc,gui] [-Jar <tla2tools.jar>]
# VHDX / VMware tests need admin rights and virtual disks, so they stay manual (see README).
param(
    [ValidateSet('test', 'clippy', 'gui', 'tlc')] [string[]]$Skip = @(),
    [string]$Jar
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$results = [ordered]@{}

function Step([string]$name, [scriptblock]$body) {
    Write-Host "=== $name" -ForegroundColor Cyan
    $t = [Diagnostics.Stopwatch]::StartNew()
    & $body
    $ok = $LASTEXITCODE -eq 0
    $results[$name] = '{0,-4} {1,5:n0}s' -f $(if ($ok) { 'ok' } else { 'FAIL' }), $t.Elapsed.TotalSeconds
}

Push-Location $root
try {
    if ('test' -notin $Skip) { Step 'cargo test' { cargo test --release --locked } }
    if ('clippy' -notin $Skip) { Step 'cargo clippy' { cargo clippy --release --all-targets --locked -- -D warnings } }
    if ('gui' -notin $Skip) {
        Step 'gui test' { cargo test --release --locked --manifest-path gui/Cargo.toml }
        Step 'gui clippy' { cargo clippy --release --all-targets --locked --manifest-path gui/Cargo.toml -- -D warnings }
    }
    if ('tlc' -notin $Skip) {
        $a = @('-NoProfile', '-File', (Join-Path $root 'spec\tlc.ps1'))
        if ($Jar) { $a += @('-Jar', $Jar) }
        Step 'tlc' { pwsh @a }
    }
} finally { Pop-Location }

$commit = git -C $root rev-parse --short HEAD
$dirty = if (git -C $root status --porcelain) { ' (uncommitted changes)' } else { '' }
Write-Host ''
"check.ps1 at $commit$dirty"
foreach ($k in $results.Keys) { '  {0,-13} {1}' -f $k, $results[$k] }
if ($Skip) { "  skipped: $($Skip -join ', ')" }
if ($results.Values -match '^FAIL') { exit 1 }
