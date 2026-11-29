# Build a release from a commit in a clean worktree (what release.yml did before CI was
# retired): check.ps1, static-CRT builds, the runtime-import checks, the zip, the Inno Setup
# installer, SHA256SUMS.txt and the signed update manifest release-manifest-v2.txt + .sig
# (scripts\update-key.ps1). With -Publish it then checks the release sequence climbs above the
# newest published manifest's, tags the commit (annotated, the notes as the message) and
# publishes the GitHub release "vX.Y.Z (実験版)" with those files as Latest — the GUI's
# update check reads releases/latest/download/release-manifest-v2.txt.
#   pwsh -File scripts\release.ps1 [-Ref origin/main] [-Publish -Notes <notes.md>] [-SkipChecks]
# Needs Inno Setup 6.6+ (winget install JRSoftware.InnoSetup) and, unless -SkipChecks, Java +
# tla2tools.jar for spec\tlc.ps1. The worktree is left in place (git worktree remove <dir>).
param(
    [string]$Ref = 'origin/main',
    [switch]$Publish,
    [string]$Notes,
    [switch]$SkipChecks,
    [string]$Jar
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if ($Publish -and -not ($Notes -and (Test-Path -LiteralPath $Notes))) { throw '-Publish needs -Notes <file>' }
if ($Notes) { $Notes = [IO.Path]::GetFullPath($Notes) }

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

    $d = "dist\$name"
    New-Item -ItemType Directory -Force $d | Out-Null
    Copy-Item target\release\partmove.exe, target\release\ssdclone.exe, gui\target\release\disk-manage-gui.exe, README.md, README.en.md $d
    New-Item -ItemType Directory -Force "$d\docs" | Out-Null
    Copy-Item docs\recovery.md, docs\recovery.en.md "$d\docs"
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
    Copy-Item "installer\out\$setup" dist\

    $sums = foreach ($f in "dist\$name.zip", "dist\$setup", "$d\partmove.exe", "$d\ssdclone.exe", "$d\disk-manage-gui.exe") {
        '{0} *{1}' -f (Get-FileHash -Algorithm SHA256 $f).Hash.ToLowerInvariant(), (Split-Path -Leaf $f)
    }
    # LF, like sha256sum, so `sha256sum -c` reads it anywhere
    [IO.File]::WriteAllText("$wt\dist\SHA256SUMS.txt", ($sums -join "`n") + "`n")
    $sums
    $files = "$wt\dist\$name.zip", "$wt\dist\$setup", "$wt\dist\SHA256SUMS.txt"

    # release-manifest-v2.txt + .sig, the scheme of Sakura Input's updater (gui/src/update.rs):
    # canonical fields in a fixed order, signed with the active update key over a
    # domain-separated digest and verified against the keyring compiled into this GUI —
    # before anything is tagged
    $seqText = [IO.File]::ReadAllText("$wt\gui\update-signing\release-sequence.txt")
    if ($seqText -cnotmatch '\A([1-9][0-9]*)\n\z') { throw 'gui\update-signing\release-sequence.txt is not one positive number + LF' }
    $seq = [UInt64]$Matches[1]
    # the first GUI that reads v2 manifests; never newer than the release itself
    $minUpdater = '0.6.4'
    if ([version]$minUpdater -gt [version]$v.Substring(1)) { throw "minimum updater $minUpdater is newer than $v" }
    $auth = Get-AuthenticodeSignature -LiteralPath "dist\$setup"
    $authenticode = switch ($auth.Status) {
        'NotSigned' { 'unsigned' }
        'Valid' { 'required' }
        default { throw "$setup has Authenticode status $($auth.Status)" }
    }
    # a manifest nobody re-signs stops being believed after 180 days (Sakura's window)
    $expires = [DateTimeOffset]::UtcNow.AddDays(180).ToUnixTimeSeconds()
    $manifest = (@(
            'schema=2', 'product=disk-manage', 'repository=tsuyoshi-otake/disk-manage', 'channel=stable',
            'platform=windows-x86_64', 'trust_epoch=1', "release_sequence=$seq", "version=$($v.Substring(1))", "tag=$v",
            "source_commit=$sha", "asset_name=$setup", "installer_url=https://github.com/tsuyoshi-otake/disk-manage/releases/download/$v/$setup",
            "sha256=$((Get-FileHash -Algorithm SHA256 "dist\$setup").Hash.ToLowerInvariant())", "size=$((Get-Item "dist\$setup").Length)",
            "authenticode=$authenticode", "minimum_updater_version=$minUpdater", "expires_unix=$expires"
        ) -join "`n") + "`n"
    [IO.File]::WriteAllText("$wt\dist\release-manifest-v2.txt", $manifest, [Text.Encoding]::ASCII)
    $keyFile = Join-Path $env:LOCALAPPDATA 'disk-manage-release\update-signing-key.dpapi'
    if ($Publish -or (Test-Path -LiteralPath $keyFile)) {
        pwsh -NoProfile -File scripts\update-key.ps1 -Sign "$wt\dist\release-manifest-v2.txt" -Keyring "$wt\gui\update-signing\public-keys-v1.txt"
        $files += "$wt\dist\release-manifest-v2.txt", "$wt\dist\release-manifest-v2.sig"
    } else {
        'no update signing key: release-manifest-v2.txt left unsigned (a -Publish run refuses this)'
    }

    if ($Publish) {
        # a sequence is never reused: it must climb above the newest published manifest's
        $PSNativeCommandUseErrorActionPreference = $false
        $latest = gh api repos/tsuyoshi-otake/disk-manage/releases/latest --jq .tag_name 2>&1
        $rc = $LASTEXITCODE
        $PSNativeCommandUseErrorActionPreference = $true
        if ($rc -ne 0) {
            if ("$latest" -notmatch 'HTTP 404') { throw "cannot read the latest release: $latest" }
            'no stable release yet: no earlier sequence to climb above'
        } else {
            $pd = Join-Path $wt 'dist\previous'
            gh release download $latest --repo tsuyoshi-otake/disk-manage --pattern release-manifest-v2.txt --dir $pd
            $pm = [regex]::Match([IO.File]::ReadAllText("$pd\release-manifest-v2.txt"), '(?m)^release_sequence=([1-9][0-9]*)$')
            if (-not $pm.Success) { throw "the manifest of $latest has no release_sequence" }
            if ([UInt64]$pm.Groups[1].Value -ge $seq) { throw "release_sequence $seq is not above $latest's $($pm.Groups[1].Value): bump gui\update-signing\release-sequence.txt" }
        }
        git -C $repo tag -a $v $sha --cleanup=verbatim -F $Notes
        git -C $repo push -q origin $v
        # a stable release, so releases/latest (what the GUI reads) points at it; created as a
        # draft and published only once every asset is up, so the newest release is never
        # seen without its manifest
        gh release create $v @files --repo tsuyoshi-otake/disk-manage --verify-tag --draft --title "$v (実験版)" --notes-file $Notes
        $up = @(gh release view $v --repo tsuyoshi-otake/disk-manage --json assets --jq '.assets[].name')
        foreach ($f in $files) { if ((Split-Path -Leaf $f) -cnotin $up) { throw "the draft $v lacks $(Split-Path -Leaf $f)" } }
        gh release edit $v --repo tsuyoshi-otake/disk-manage --draft=false --latest
    } else {
        ''
        'built (not published):'
        $files
    }
} finally { Pop-Location }
