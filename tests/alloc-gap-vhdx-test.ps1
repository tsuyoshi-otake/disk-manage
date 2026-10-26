# `partmove allocate` when unallocated space already lies between the partitions (#30):
# [C (R:)] [recovery] [gap 512 MiB] [D (S:)] on a throwaway VHDX.
#   1. --size 256M: the gap covers it -> move the recovery right 256 MiB, extend C; D untouched
#   2. --size 512M: 256 MiB gap left -> shrink D by 256, move D +256, move recovery +512, extend C
# After each round: the planned step kinds, the exact layout, file hashes and chkdsk.
#
# Run elevated from the repo root, under the heavy lock (X:\disk-manage-locks\heavy):
#   pwsh -File tests\alloc-gap-vhdx-test.ps1
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$vhd  = Join-Path $Dir 'alloc-gap.vhdx'
$exe  = Join-Path $root 'target\release\partmove.exe'
$jnl  = Join-Path $Dir 'alloc-gap.journal'
$MiB  = 1MB
New-Item -ItemType Directory -Force $Dir | Out-Null

function Invoke-DP([string]$script) {
    $f = Join-Path $Dir 'alloc-gap-dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
# partition numbers can change when a layout write packs the table: track partitions by GUID
function Get-Layout($disk) { Get-Partition -DiskNumber $disk | Sort-Object Offset | Select-Object PartitionNumber, Guid, Offset, Size, DriveLetter, GptType }
function Get-Hashes { Get-ChildItem S:\data, R:\data -File | Get-FileHash | Select-Object Path, Hash }

# fresh disk; other test VHDXs may hold R:/S:
Remove-Item -ErrorAction SilentlyContinue $jnl
foreach ($other in 'test.vhdx', 'clone.vhdx', 'alloc-test.vhdx', 'alloc-gap.vhdx') {
    $p = Join-Path $Dir $other
    if (Test-Path $p) { Invoke-DP "select vdisk file=`"$p`"`ndetach vdisk noerr"; Remove-Item $p }
}
Invoke-DP @"
create vdisk file=`"$vhd`" maximum=4096 type=expandable
attach vdisk
convert gpt
create partition primary size=1500
format fs=ntfs quick label=GC
assign letter=R
create partition primary size=300
format fs=ntfs quick label=GREC
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
create partition primary size=512
create partition primary
format fs=ntfs quick label=GD
assign letter=S
"@
$disk = (Get-DiskImage $vhd | Get-Disk).Number
if ((Get-Disk $disk).BusType -ne 'File Backed Virtual') { throw "disk $disk is not the test VHDX" }
# the 512 MiB placeholder made the gap; drop it
$ph = Get-Layout $disk | Where-Object { $_.Size -eq 512 * $MiB }
Remove-Partition -DiskNumber $disk -PartitionNumber $ph.PartitionNumber -Confirm:$false
Write-Host "test disk = $disk"

$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
foreach ($d in 'S', 'R') {
    New-Item -ItemType Directory -Force "${d}:\data" | Out-Null
    $sizes = if ($d -eq 'S') { 64MB, 128MB, 1MB, 4KB, 17 } else { 100MB }
    $i = 0
    foreach ($s in $sizes) { $buf = New-Object byte[] $s; $rng.GetBytes($buf); [IO.File]::WriteAllBytes("${d}:\data\f$i.bin", $buf); $i++ }
}
$hashes = Get-Hashes

$parts = Get-Layout $disk
$cId = ($parts | Where-Object DriveLetter -eq 'R').Guid
$rId = ($parts | Where-Object { $_.GptType -eq '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}' }).Guid
$dId = ($parts | Where-Object DriveLetter -eq 'S').Guid
$parts | Format-Table -AutoSize | Out-String | Write-Host

function Round([int]$sizeMB, [string[]]$wantKinds) {
    $l = Get-Layout $disk
    $c = $l | Where-Object Guid -eq $cId
    $r = $l | Where-Object Guid -eq $rId
    $d = $l | Where-Object Guid -eq $dId
    $size = $sizeMB * $MiB
    $cNum, $dNum = $c.PartitionNumber, $d.PartitionNumber
    # expected shifts: what the size still needs after the (MiB-floored) gaps before each partition
    $g0 = [math]::Floor(($r.Offset - ($c.Offset + $c.Size)) / $MiB) * $MiB
    $g1 = [math]::Floor(($d.Offset - ($r.Offset + $r.Size)) / $MiB) * $MiB
    $rShift = [math]::Max(0, $size - $g0)
    $dShift = [math]::Max(0, $size - $g0 - $g1)

    $dry = & $exe allocate $disk --from $dNum --to $cNum --size "${sizeMB}M" --journal $jnl 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { $dry; throw "dry run failed" }
    $kinds = @([regex]::Matches($dry, '(?m)^\s+\d+\. (\w+)') | ForEach-Object { $_.Groups[1].Value })
    Write-Host $dry
    if (($kinds -join ',') -ne ($wantKinds -join ',')) { throw "plan steps [$($kinds -join ',')], want [$($wantKinds -join ',')]" }

    & $exe allocate $disk --from $dNum --to $cNum --size "${sizeMB}M" --journal $jnl --apply --yes
    if ($LASTEXITCODE -ne 0) { throw "allocate --size ${sizeMB}M failed: $LASTEXITCODE" }
    if (Test-Path $jnl) { throw "journal left behind" }

    $l2 = Get-Layout $disk
    $c2 = $l2 | Where-Object Guid -eq $cId
    $r2 = $l2 | Where-Object Guid -eq $rId
    $d2 = $l2 | Where-Object Guid -eq $dId
    $l2 | Format-Table -AutoSize | Out-String | Write-Host
    if ($c2.Offset -ne $c.Offset -or $c2.Size -ne $c.Size + $size) { throw "C: size $($c2.Size), want $($c.Size + $size)" }
    if ($r2.Offset -ne $r.Offset + $rShift -or $r2.Size -ne $r.Size) { throw "recovery at $($r2.Offset), want $($r.Offset + $rShift)" }
    if ($d2.Offset -ne $d.Offset + $dShift -or $d2.Size -ne $d.Size - $dShift) { throw "D at $($d2.Offset)+$($d2.Size), want $($d.Offset + $dShift)+$($d.Size - $dShift)" }
    if ($c2.DriveLetter -ne 'R' -or $d2.DriveLetter -ne 'S') { throw "letters lost" }

    $diff = Compare-Object $hashes (Get-Hashes) -Property Path, Hash
    if ($diff) { $diff; throw "HASH MISMATCH" }
    foreach ($v in 'R', 'S') {
        chkdsk "${v}:" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "chkdsk ${v}: exit $LASTEXITCODE" }
    }
    Write-Host "ROUND ${sizeMB}M OK: steps [$($kinds -join ',')], recovery +$($rShift / $MiB) MiB, D +$($dShift / $MiB) MiB"
}

Round 256 @('move', 'extend')
Round 512 @('shrink', 'move', 'move', 'extend')
Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk"
Write-Host 'ALLOC GAP TEST PASSED'
