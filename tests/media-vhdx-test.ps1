# End-to-end test of `partmove media` (issue #14) on a throwaway VHDX:
#   2 GB VHDX with one FAT32 volume -> dry run -> --apply --to -> the four media
#   files are on it -> `bcdedit /store` shows the ramdisk WinPE loader ->
#   refusals (NTFS volume, too-small volume, existing files without
#   --overwrite) -> --dir into an empty folder -> --dir refusals.
# Run elevated from the repo root after cargo build --release (ssdclone.exe is
# injected too, so build both binaries):
#   pwsh -File tests\media-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'media-run.log'
New-Item -ItemType Directory -Force $Dir | Out-Null
$attached = [Collections.Generic.List[string]]::new()

if (-not (Test-Path (Join-Path $root 'target\release\ssdclone.exe'))) {
    throw 'media injects ssdclone.exe too - build both release binaries first'
}

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }

function New-TestDisk([string]$name, [int]$sizeMB, [string]$init = '') {
    $vhd = Join-Path $Dir $name
    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" | Out-Null; Remove-Item $vhd }
    Invoke-DP "create vdisk file=`"$vhd`" maximum=$sizeMB type=expandable`nattach vdisk`n$init" | Out-Null
    $attached.Add($vhd)
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) {
        throw "disk $($d.Number) is not the $vhd VHDX"
    }
    Write-Host "disk $($d.Number) = ${name}: $($d.PartitionStyle), $($d.LogicalSectorSize)-byte sectors"
    $d.Number
}

# `media` refusals must leave nothing behind: no partial tree on the volume.
function Assert-Refused([string]$pattern, [string]$letter, [string[]]$arguments) {
    $out = & $exe @arguments 2>&1 | ForEach-Object { "$_" }
    $rc = $LASTEXITCODE
    Write-Host "partmove $arguments -> exit $rc"
    if ($rc -eq 0) { throw "accepted: partmove $arguments" }
    if (-not ($out -match $pattern)) { $out | ForEach-Object { Write-Host "    $_" }; throw "failed without '$pattern'" }
    if ($letter -and (Test-Path "${letter}:\sources\boot.wim")) { throw "a refused run left boot.wim on ${letter}:" }
}

function Assert-MediaTree([string]$base) {
    foreach ($f in 'EFI\Boot\bootx64.efi', 'boot\boot.sdi', 'sources\boot.wim', 'EFI\Microsoft\Boot\BCD') {
        if (-not (Test-Path (Join-Path $base $f))) { throw "media file missing: $base$f" }
    }
    # only the four destinations (+ dirs they live in): no stray writes
    $stray = Get-ChildItem $base -Recurse -File | ForEach-Object { $_.FullName.Substring($base.Length) } |
        Where-Object { $_ -notin 'EFI\Boot\bootx64.efi', 'boot\boot.sdi', 'sources\boot.wim', 'EFI\Microsoft\Boot\BCD' }
    if ($stray) { throw "unexpected files in the media tree: $($stray -join ', ')" }
    $wim = Join-Path $base 'sources\boot.wim'
    if ((Get-Item $wim).Length -lt 200MB) { throw "boot.wim looks too small to be the WinRE image" }
}

try {
    $free = [char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 3
    if ($free.Count -lt 3) { throw "need three free drive letters" }
    $letter, $ntfsLetter, $tinyLetter = $free

    # FAT32 media volume (most of the disk) + a small NTFS refusal volume
    $init = @"
convert gpt
create partition primary size=1536
format fs=fat32 quick label=MEDIA
assign letter=$letter
create partition primary
format fs=ntfs quick label=NOPE
assign letter=$ntfsLetter
"@
    $disk = New-TestDisk 'media.vhdx' 2048 $init
    $fat = Get-Volume -DriveLetter $letter
    if ($fat.FileSystem -ne 'FAT32') { throw "the FAT32 volume is $($fat.FileSystem)" }

    Write-Host "--- media --to ${letter}: dry run"
    $jev = & $exe media --to "${letter}:" --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "media --to dry run -> $LASTEXITCODE" }
    if ($jev.Count -lt 2 -or $jev[0].event -ne 'plan' -or $jev[0].op -ne 'media' -or
        $jev[0].target -ne "${letter}:\" -or $jev[-1].event -ne 'dry_run') {
        throw "media plan events wrong: $($jev | ConvertTo-Json -Compress)"
    }
    if (@($jev[0].files).Count -ne 4) { throw "media plan is not the four files" }
    if (Test-Path "${letter}:\EFI") { throw "a dry run wrote to the volume" }

    Write-Host "--- media --to ${letter}: --apply"
    PM media --to "${letter}:" --apply --yes --log $log
    Assert-MediaTree "${letter}:\"

    Write-Host "--- the BCD store boots the ramdisk"
    $enum = @(bcdedit /store "${letter}:\EFI\Microsoft\Boot\BCD" /enum all | ForEach-Object { "$_" }) -join "`n"
    if ($LASTEXITCODE -ne 0) { $enum; throw "bcdedit could not read the media store" }
    foreach ($want in 'ramdisk=\[boot\]\\sources\\boot\.wim', 'winpe\s+Yes', 'detecthal\s+Yes',
             '\\EFI\\Boot\\bootx64\.efi', '\\boot\\boot\.sdi', 'disk-manage WinPE', 'timeout\s+0') {
        if ($enum -notmatch $want) { Write-Host $enum; throw "media BCD is missing '$want'" }
    }

    Write-Host "--- refuse: existing files without --overwrite"
    # the tree is there on purpose: the refusal must leave it exactly as it was
    $before = Get-FileHash -Algorithm SHA256 "${letter}:\EFI\Microsoft\Boot\BCD", "${letter}:\sources\boot.wim"
    Assert-Refused 'already' '' 'media', '--to', "${letter}:", '--apply', '--yes'
    $after = Get-FileHash -Algorithm SHA256 "${letter}:\EFI\Microsoft\Boot\BCD", "${letter}:\sources\boot.wim"
    if (($before.Hash -join ',') -ne ($after.Hash -join ',')) { throw "a refused run changed the existing media" }
    Assert-MediaTree "${letter}:\"
    # with --overwrite the existing tree is fine; an unrelated file on the
    # volume is not a destination path and survives
    Set-Content "${letter}:\keep-me.txt" 'hi'
    PM media --to "${letter}:" --overwrite --apply --yes --log $log
    if ((Get-Content "${letter}:\keep-me.txt") -ne 'hi') { throw "--overwrite clobbered keep-me.txt" }
    Remove-Item "${letter}:\keep-me.txt"
    Assert-MediaTree "${letter}:\"

    Write-Host "--- refuse: NTFS volume"
    Assert-Refused 'FAT32|fat32' $ntfsLetter 'media', '--to', "${ntfsLetter}:", '--apply', '--yes'

    Write-Host "--- refuse: too small for the image"
    New-TestDisk 'media-tiny.vhdx' 512 @"
convert gpt
create partition primary size=256
format fs=fat32 quick label=TINY
assign letter=$tinyLetter
"@ | Out-Null
    Assert-Refused 'space' $tinyLetter 'media', '--to', "${tinyLetter}:", '--apply', '--yes'

    Write-Host "--- media --dir"
    $dir1 = Join-Path $Dir 'media-out'
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dir1
    PM media --dir $dir1 --apply --yes --log $log
    Assert-MediaTree "$dir1\"

    Write-Host "--- refuse: --dir that is not empty / holds a media tree"
    Assert-Refused 'empty|overwrite|already' '' 'media', '--dir', $dir1, '--apply', '--yes'
    New-Item -ItemType File (Join-Path $dir1 'other.txt') | Out-Null
    Assert-Refused 'empty|overwrite|already' '' 'media', '--dir', $dir1, '--overwrite', '--apply', '--yes'
    Remove-Item (Join-Path $dir1 'other.txt')
    PM media --dir $dir1 --overwrite --apply --yes --log $log
    Assert-MediaTree "$dir1\"

    Write-Host "PASS: media tree on FAT32 volume + --dir verified; all refusals held"
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue (Join-Path $Dir 'media-out')
}
