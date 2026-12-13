# End-to-end test of `partmove backup --base` incremental images (issue #85,
# stage 2) on throwaway VHDXs: an NTFS partition on SRC VHDX gets a full image,
# then file add/change/delete rounds produce incr1 and incr2 (compressed).
#   - each incremental is much smaller than the full and verifies;
#   - image-info on the tip lists the whole chain, --json carries it;
#   - `restore incr2 --part` resolves full+incr1+incr2 and the result hashes
#     equal the last source state (+ chkdsk);
#   - `restore incr1` reproduces the state at that point;
#   - corrupting or deleting incr1 makes `restore incr2` refuse while writing
#     nothing (no partition, untouched target);
#   - --base with another partition's image is refused at the plan;
#   - `restore incr2 --base <wrong>` refuses on the link check;
#   - a full backup's --base refusal and a plain full restore keep working.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\backup-incr-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
New-Item -ItemType Directory -Force $Dir | Out-Null
$attached = [Collections.Generic.List[string]]::new()
$BASIC = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }
function PM-Refuse { & $exe @args 2>$null | Out-Null; if ($LASTEXITCODE -eq 0) { throw "partmove $args -> 0, expected a refusal" } }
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
function Write-Rnd([string]$path, [int]$size) {
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    $b = New-Object byte[] $size; $rng.GetBytes($b)
    [IO.File]::WriteAllBytes($path, $b)
}
function Get-Hashes([string]$dir) {
    $h = @{}
    # VSS may create a protected System Volume Information between passes.
    # Exclude it before descent, but still surface errors on user files.
    Get-ChildItem -LiteralPath $dir -Force -Attributes !ReparsePoint |
        Where-Object { $_.Name -notin 'System Volume Information', '$RECYCLE.BIN' } |
        ForEach-Object {
            if ($_.PSIsContainer) {
                Get-ChildItem -LiteralPath $_.FullName -Recurse -File -Force -Attributes !ReparsePoint
            } else { $_ }
        } | ForEach-Object {
        $rel = $_.FullName.Substring($dir.Length)
        if ($rel -notmatch '^(System Volume Information|\$RECYCLE\.BIN)[\\/]') {
            $p = if ($_.FullName -like '\\?\*') { $_.FullName } else { '\\?\' + $_.FullName }
            $h[$rel] = (Get-FileHash -LiteralPath $p).Hash
        }
    }
    $h
}
function Assert-Hashes([hashtable]$want, [string]$dir) {
    $got = Get-Hashes $dir
    if ($got.Count -ne $want.Count) { throw "$dir has $($got.Count) files, expected $($want.Count): $($got.Keys -join ',')" }
    foreach ($k in $want.Keys) {
        if ($got[$k] -ne $want[$k]) { throw "hash mismatch on $dir$k" }
    }
}
function Assert-Chkdsk([char]$l) {
    $out = chkdsk "${l}:" 2>&1
    if ($LASTEXITCODE -ne 0) { $out; throw "chkdsk ${l}: -> $LASTEXITCODE" }
}
function Get-PartLetter([int]$disk, [uint64]$start) {
    foreach ($i in 1..30) {
        $p = Get-Partition -DiskNumber $disk | Where-Object { $_.Offset -eq $start }
        if ($p -and $p.DriveLetter) { return [string]$p.DriveLetter }
        Start-Sleep -Milliseconds 400
    }
    ''
}

try {
    # `assign` lets diskpart pick the letter — a letter can be reserved in the
    # mount manager without anything mounted there (stale VHD assignments), so
    # asking for a specific one is not reliable
    $init = @"
convert gpt
create partition primary size=1500
format fs=ntfs quick label=SRC
assign
"@
    $src = New-TestDisk 'incr-src.vhdx' 2048 $init
    $init = @"
convert gpt
create partition primary size=1600
format fs=ntfs quick label=TGT
assign
"@
    $dst = New-TestDisk 'incr-dst.vhdx' 4096 $init
    $psrc = @(Get-Partition -DiskNumber $src | Where-Object GptType -eq $BASIC)[0]
    $ptgt = @(Get-Partition -DiskNumber $dst | Where-Object GptType -eq $BASIC)[0]
    $pnum_s, $pnum_t = $psrc.PartitionNumber, $ptgt.PartitionNumber
    $ls = Get-PartLetter $src $psrc.Offset
    $lt = Get-PartLetter $dst $ptgt.Offset
    if (-not $ls -or -not $lt) { throw "the test partitions did not mount (src '$ls', dst '$lt')" }
    Write-Host "SRC on ${ls}:, TGT on ${lt}:"

    $imgFull = Join-Path $Dir 'chain-full.pmimg'
    $img1 = Join-Path $Dir 'chain-i1.pmimg'
    $img2 = Join-Path $Dir 'chain-i2.pmimg'
    $imgOther = Join-Path $Dir 'other.pmimg'
    Remove-Item -ErrorAction SilentlyContinue $imgFull, "$imgFull.tmp", $img1, "$img1.tmp", $img2, "$img2.tmp", $imgOther, "$imgOther.tmp"

    Write-Host "--- state 0: files written, full backup"
    New-Item -ItemType Directory -Force "${ls}:\data" | Out-Null
    Write-Rnd "${ls}:\data\keep.bin" (180MB)
    Write-Rnd "${ls}:\data\mutate.bin" (30MB)
    Write-Rnd "${ls}:\data\delete.bin" (20MB)
    $h0 = Get-Hashes "${ls}:\"
    PM backup $src $pnum_s --to $imgFull --apply --yes --log (Join-Path $Dir 'incr-full.log')
    PM image-info $imgFull --verify | Out-Null
    $lenFull = (Get-Item $imgFull).Length
    Write-Host "  full image: $lenFull bytes"

    Write-Host "--- state 1: mutate + delete + add -> incr1"
    Write-Rnd "${ls}:\data\mutate.bin" (30MB)
    Remove-Item "${ls}:\data\delete.bin"
    Write-Rnd "${ls}:\new1.bin" (8MB)
    $h1 = Get-Hashes "${ls}:\"
    PM backup $src $pnum_s --to $img1 --base $imgFull --apply --yes
    PM image-info $img1 --verify | Out-Null
    $len1 = (Get-Item $img1).Length
    Write-Host "  incr1: $len1 bytes"
    # a live volume's own metadata churn ($LogFile, $MFT) adds whole changed
    # blocks on top of the file edits — the increment must still stay far
    # below the full
    if ($len1 -ge $lenFull / 2) { throw "incr1 ($len1) is not much smaller than the full ($lenFull)" }

    Write-Host "--- state 2: more changes -> incr2 (compressed)"
    Write-Rnd "${ls}:\data\mutate.bin" (30MB)
    Write-Rnd "${ls}:\new2.bin" (12MB)
    Remove-Item "${ls}:\new1.bin"
    $h2 = Get-Hashes "${ls}:\"
    # #130: never replace a dependency or truncate an unrelated partial.
    $old = (Get-FileHash -LiteralPath $imgFull).Hash
    PM-Refuse backup $src $pnum_s --to $imgFull --base $img1 --apply --yes
    if ((Get-FileHash -LiteralPath $imgFull).Hash -ne $old) { throw 'ancestor was overwritten' }
    [IO.File]::WriteAllText("$img2.tmp", 'preserve')
    PM-Refuse backup $src $pnum_s --to $img2 --base $img1 --apply --yes
    if ([IO.File]::ReadAllText("$img2.tmp") -ne 'preserve') { throw 'existing partial was changed' }
    Remove-Item -LiteralPath "$img2.tmp"
    PM backup $src $pnum_s --to $img2 --base $img1 --compress --apply --yes
    $len2 = (Get-Item $img2).Length
    Write-Host "  incr2: $len2 bytes"
    if ($len2 -ge $lenFull / 2) { throw "incr2 ($len2) is not much smaller than the full ($lenFull)" }

    Write-Host "--- image-info on the tip lists the whole chain"
    $info = & $exe image-info $img2 --json | Parse-JsonLines
    if ($info.kind -ne 'incremental' -or $info.image_version -ne 2) { throw "tip: $($info | ConvertTo-Json -Compress)" }
    if (@($info.chain).Count -ne 3) { throw "expected a 3-member chain: $($info.chain.kind -join ',')" }
    if ($info.chain[0].kind -ne 'full' -or $info.chain[1].kind -ne 'incremental' -or $info.chain[2].kind -ne 'incremental') {
        throw "chain kinds: $($info.chain.kind -join ',')"
    }
    if ($info.chain[2].base_name -ne 'chain-i1.pmimg') { throw "recorded base name: $($info.chain[2].base_name)" }
    if (-not $info.chain[2].compressed) { throw "incr2 was compressed" }
    PM image-info $img2 --verify | Out-Null

    Write-Host "--- restore incr2 to TGT: the last state comes back"
    $jev = & $exe restore $img2 $dst --part $pnum_t --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "incr2 dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if (-not $plan.incremental) { throw "the tip is not marked incremental" }
    if (@($plan.checks | Where-Object { $_.id -eq 'chain' -and $_.status -eq 'ok' }).Count -ne 1) {
        throw "no ok chain check in the plan: $($plan.checks | ConvertTo-Json -Compress -Depth 5)"
    }
    PM restore $img2 $dst --part $pnum_t --apply --yes --log (Join-Path $Dir 'incr-restore2.log')
    $lTgt = Get-PartLetter $dst $ptgt.Offset
    if (-not $lTgt) { PM letter $dst $pnum_t --set $lt; $lTgt = Get-PartLetter $dst $ptgt.Offset }
    if (-not $lTgt) { throw "TGT never remounted" }
    Assert-Hashes $h2 "${lTgt}:\"
    Assert-Chkdsk ([char]$lTgt[0])

    Write-Host "--- restore incr1 to TGT: the state at that point comes back"
    PM restore $img1 $dst --part $pnum_t --apply --yes --log (Join-Path $Dir 'incr-restore1.log')
    $lTgt = Get-PartLetter $dst $ptgt.Offset
    if (-not $lTgt) { PM letter $dst $pnum_t --set $lt; $lTgt = Get-PartLetter $dst $ptgt.Offset }
    Assert-Hashes $h1 "${lTgt}:\"
    Assert-Chkdsk ([char]$lTgt[0])

    Write-Host "--- a corrupt middle link refuses the restore and writes nothing"
    $imgBad = Join-Path $Dir 'chain-i1-bad.pmimg'
    Copy-Item $img1 $imgBad
    $imgBadTip = Join-Path $Dir 'chain-i2-badbase.pmimg'
    Copy-Item $img2 $imgBadTip
    $f = [IO.File]::Open($imgBad, 'Open', 'ReadWrite', 'None')
    try { $f.Position = [int]($f.Length / 2); $b = $f.ReadByte(); $f.Position--; $f.WriteByte(($b -bxor 0x5A) -band 0xFF) } finally { $f.Close() }
    # i2's recorded base is chain-i1.pmimg; swap the corrupt one into that role
    $imgSaved = Join-Path $Dir 'chain-i1-saved.pmimg'
    Rename-Item -Path $img1 -NewName 'chain-i1-saved.pmimg'
    Rename-Item -Path $imgBad -NewName 'chain-i1.pmimg'
    $hTgtBefore = Get-Hashes "${lTgt}:\"
    PM-Refuse restore $img2 $dst --part $pnum_t --apply --yes
    PM-Refuse image-info $img2 --verify
    # nothing was written: the target still holds the incr1 state
    Assert-Hashes $hTgtBefore "${lTgt}:\"
    # and a missing middle link refuses the same way
    Remove-Item $img1
    PM-Refuse restore $img2 $dst --part $pnum_t --apply --yes
    Assert-Hashes $hTgtBefore "${lTgt}:\"
    Rename-Item -Path $imgSaved -NewName 'chain-i1.pmimg'
    Remove-Item $imgBadTip -ErrorAction SilentlyContinue

    Write-Host "--- --base with the wrong partition / wrong link refuses"
    PM backup $dst $pnum_t --to $imgOther --apply --yes
    PM-Refuse backup $src $pnum_s --to (Join-Path $Dir 'junk.pmimg') --base $imgOther --apply --yes
    if (Test-Path (Join-Path $Dir 'junk.pmimg')) { throw "a wrong-partition --base still wrote an image" }
    PM-Refuse restore $img2 $dst --part $pnum_t --base $imgOther --apply --yes
    PM-Refuse backup $src $pnum_s --to $img1 --base $img1 --apply --yes   # output == base
    Remove-Item $imgOther

    Write-Host "--- the chain restores again once intact"
    PM restore $img2 $dst --part $pnum_t --apply --yes
    $lTgt = Get-PartLetter $dst $ptgt.Offset
    if (-not $lTgt) { PM letter $dst $pnum_t --set $lt; $lTgt = Get-PartLetter $dst $ptgt.Offset }
    Assert-Hashes $h2 "${lTgt}:\"
    Assert-Chkdsk ([char]$lTgt[0])

    Write-Host ''
    Write-Host 'PASS: incremental chains store changed blocks only, resolve newest-first at restore, and every broken/wrong link refuses without writing'
} finally {
    foreach ($v in $attached) {
        Invoke-DP "select vdisk file=`"$v`"`ndetach vdisk noerr" -NoThrow | Out-Null
    }
}
