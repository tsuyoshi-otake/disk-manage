# Build a release from a commit in a clean worktree (what release.yml did before CI was
# retired): check.ps1, static-CRT builds, the runtime-import checks, the zip, the Inno Setup
# installer and SHA256SUMS.txt. With -Publish it then tags the commit (annotated, the notes as
# the message) and creates the GitHub pre-release "vX.Y.Z (実験版)" with the three files.
#   pwsh -File scripts\release.ps1 [-Ref origin/main] [-Publish -Notes <notes.md>] [-SkipChecks] [-Sign]
# Needs Inno Setup 6.6+ (winget install JRSoftware.InnoSetup) and, unless -SkipChecks, Java +
# tla2tools.jar for spec\tlc.ps1. The worktree is left in place (git worktree remove <dir>).
# -Sign sends the three exes and the installer through SignPath (scripts\sign.ps1;
# env vars and the one-time project setup are in docs\signing.md). Build checks run
# before any signing request, so an unsigned build never burns a request.
param(
    [string]$Ref = 'origin/main',
    [switch]$Publish,
    [string]$Notes,
    [switch]$SkipChecks,
    [string]$Jar,
    [switch]$Sign
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if ($Publish -and -not ($Notes -and (Test-Path -LiteralPath $Notes))) { throw '-Publish needs -Notes <file>' }
if ($Notes) { $Notes = [IO.Path]::GetFullPath($Notes) }
if ($Sign) {
    # fail before the expensive check/build, not halfway through a release
    foreach ($e in 'SIGNPATH_ORGANIZATION_ID', 'SIGNPATH_API_TOKEN') {
        if (-not (Get-Item "Env:$e" -ErrorAction SilentlyContinue)) { throw "-Sign needs `$env:$e (see docs\signing.md)" }
    }
    if (-not (Get-Module -ListAvailable SignPath)) { throw '-Sign needs the SignPath module (Install-Module SignPath -Scope CurrentUser)' }
}

git -C $repo fetch -q origin
$sha = git -C $repo rev-parse --verify "$Ref^{commit}"
$wt = Join-Path ([IO.Path]::GetTempPath()) "disk-manage-release-$($sha.Substring(0, 10))"
if (Test-Path -LiteralPath $wt) { throw "$wt exists: remove it (git worktree remove --force $wt) for a clean build" }
git -C $repo worktree add -q --detach $wt $sha
Push-Location $wt
try {
    $m = [regex]::Match((Get-Content -Raw Cargo.toml), '(?m)^version = "([^"]+)"')
    $v = "v$($m.Groups[1].Value)"
    $name = "disk-manage-$v-windows-x64"
    $setup = "disk-manage-$v-setup.exe"
    "release $v from $sha in $wt"
    if ($Publish) {
        if (git -C $repo ls-remote --tags origin "refs/tags/$v") { throw "tag $v already exists on origin" }
    }

    # a fresh Windows has no VC++ runtime
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    if (-not $SkipChecks) {
        $a = @('-NoProfile', '-File', 'scripts\check.ps1')
        if ($Jar) { $a += @('-Jar', $Jar) }
        pwsh @a
    }
    cargo build --release --locked
    cargo build --release --locked --manifest-path gui/Cargo.toml

    if ($Sign) {
        # sign the binaries first: the zip and the installer then carry signed files
        pwsh -NoProfile -File scripts\sign.ps1 -File `
            target\release\partmove.exe, target\release\ssdclone.exe, gui\target\release\disk-manage-gui.exe
        if ($LASTEXITCODE -ne 0) { throw "signing failed ($LASTEXITCODE)" }
    }

    $d = "dist\$name"
    New-Item -ItemType Directory -Force $d | Out-Null
    Copy-Item target\release\partmove.exe, target\release\ssdclone.exe, gui\target\release\disk-manage-gui.exe, README.md $d
    foreach ($f in 'LICENSE-MIT', 'LICENSE-APACHE') { if (Test-Path $f) { Copy-Item $f $d } }
    function Imports([string]$exe, [string]$pattern) {
        [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Resolve-Path $exe))) -match $pattern
    }
    foreach ($exe in 'partmove.exe', 'ssdclone.exe') {
        if (Imports "$d\$exe" '(?i)vcruntime140|api-ms-win-crt-') { throw "$exe imports the dynamic CRT" }
    }
    # the GUI's prebuilt C deps import the Universal CRT, which Windows 10/11 ship (as WebView2);
    # only the VC++ runtime, which a fresh Windows lacks, is fatal there
    if (Imports "$d\disk-manage-gui.exe" '(?i)vcruntime140|msvcp140') { throw 'disk-manage-gui.exe imports the VC++ runtime' }
    if (Imports "$d\disk-manage-gui.exe" '(?i)WebView2Loader\.dll') { throw 'disk-manage-gui.exe needs an external WebView2Loader.dll' }
    Compress-Archive -Path $d -DestinationPath "dist\$name.zip" -Force

    pwsh -NoProfile -File scripts\build-installer.ps1
    if ($Sign) {
        pwsh -NoProfile -File scripts\sign.ps1 -File "installer\out\$setup"
        if ($LASTEXITCODE -ne 0) { throw "signing the installer failed ($LASTEXITCODE)" }
    }
    Copy-Item "installer\out\$setup" dist\

    $sums = foreach ($f in "dist\$name.zip", "dist\$setup", "$d\partmove.exe", "$d\ssdclone.exe", "$d\disk-manage-gui.exe") {
        '{0} *{1}' -f (Get-FileHash -Algorithm SHA256 $f).Hash.ToLowerInvariant(), (Split-Path -Leaf $f)
    }
    # LF, like sha256sum, so `sha256sum -c` reads it anywhere
    [IO.File]::WriteAllText("$wt\dist\SHA256SUMS.txt", ($sums -join "`n") + "`n")
    $sums
    $files = "$wt\dist\$name.zip", "$wt\dist\$setup", "$wt\dist\SHA256SUMS.txt"

    if ($Publish) {
        git -C $repo tag -a $v $sha --cleanup=verbatim -F $Notes
        git -C $repo push -q origin $v
        gh release create $v @files --repo tsuyoshi-otake/disk-manage --verify-tag --prerelease --title "$v (実験版)" --notes-file $Notes
    } else {
        ''
        'built (not published):'
        $files
    }
} finally { Pop-Location }
