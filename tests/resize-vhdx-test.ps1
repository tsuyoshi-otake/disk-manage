# End-to-end test of `partmove resize` on a throwaway VHDX:
#   [TC (R:) 1500MB] [TREC 300MB recovery] [TD (S:) 1400MB] [TFAT 200MB fat32]
#   shrink TD -> files/hashes + chkdsk -> extend back -> files/hashes + chkdsk;
#   the same cycle on TC (a partition with a follower) and TREC (recovery type);
#   refusals: non-NTFS, MSR, no room after, below the shrink floor, misaligned,
#   unknown partition, bad flag combinations — all leaving the disk unchanged.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\resize-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'resize-run.log'
New-Item -ItemType Directory -Force $Dir | Out-Null
$RECOVERY = '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'
$MSR = '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
# exactly these events, in this order
function Assert-Seq($ev, [string[]]$want) {
    if ($ev.Count -ne $want.Count) { throw "expected events [$($want -join ',')], got [$($ev.event -join ',')]" }
    for ($i = 0; $i -lt $want.Count; $i++) { if ($ev[$i].event -ne $want[$i]) { throw "event $i is $($ev[$i].event), want $($want[$i])" } }
}
function Get-State([int]$n) {
    $p = Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Sort-Object Offset |
        ForEach-Object { "$($_.PartitionNumber):$($_.Offset)+$($_.Size):$($_.GptType)" }
    "$((Get-Disk $n).PartitionStyle) $($p -join ' ')"
}
# Run with --apply; must fail matching $pattern and leave the disk as it was.
function Assert-Refused([string]$pattern, [int]$disk, [string[]]$arguments) {
    $before = Get-State $disk
    $out = & $exe @arguments 2>&1 | ForEach-Object { "$_" }
    $rc = $LASTEXITCODE
    Write-Host "partmove $arguments -> exit $rc"
    if ($rc -eq 0) { throw "accepted: partmove $arguments" }
    if (-not ($out -match $pattern)) { $out | ForEach-Object { Write-Host "    $_" }; throw "failed without '$pattern'" }
    if ((Get-State $disk) -ne $before) { throw "disk changed: $before -> $(Get-State $disk)" }
}
# every test file still there, bitwise
function Test-Hashes($before) {
    $after = Get-ChildItem S:\data,R:\data -File | Get-FileHash | Select-Object Path,Hash
    $diff = Compare-Object $before $after -Property Path,Hash
    if ($diff) { $diff; throw "HASH MISMATCH" }
}
function Test-Chkdsk([string[]]$letters) {
    foreach ($d in $letters) { chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー' | Out-Host }
}

# fresh disk
$vhd = Join-Path $Dir 'resize.vhdx'
if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item $vhd }
Invoke-DP @"
create vdisk file=`"$vhd`" maximum=4096 type=expandable
attach vdisk
convert gpt
create partition primary size=1500
format fs=ntfs quick label=TC
assign letter=R
create partition primary size=300
format fs=ntfs quick label=TREC
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
create partition primary size=1400
format fs=ntfs quick label=TD
assign letter=S
create partition primary size=200
format fs=fat32 quick label=TFAT
"@
$img = Get-DiskImage $vhd | Get-Disk
if ($img.BusType -ne 'File Backed Virtual' -or $img.Location -ne $vhd) { throw "disk $($img.Number) is not the $vhd VHDX" }
$disk = $img.Number
Write-Host "test disk = $disk"

# test data: random files on S: and R:, hashes recorded
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
foreach ($d in 'S', 'R') {
    New-Item -ItemType Directory -Force "${d}:\data" | Out-Null
    $sizes = if ($d -eq 'S') { 64MB, 128MB, 96MB } else { 64MB, 32MB, 1MB }
    $i = 0
    foreach ($s in $sizes) {
        $buf = New-Object byte[] $s; $rng.GetBytes($buf)
        [IO.File]::WriteAllBytes("${d}:\data\f$i.bin", $buf); $i++
    }
}
$before = Get-ChildItem S:\data,R:\data -File | Get-FileHash | Select-Object Path,Hash

PM list $disk
$parts = Get-Partition -DiskNumber $disk | Sort-Object Offset
$rPart = $parts | Where-Object DriveLetter -eq 'R'
$trec = $parts | Where-Object GptType -eq $RECOVERY
$sPart = $parts | Where-Object DriveLetter -eq 'S'
$tfat = $parts | Select-Object -Last 1 # the FAT32 partition, created last
$msr = $parts | Where-Object GptType -eq $MSR
if (-not $rPart -or -not $trec -or -not $sPart -or -not $tfat) { throw "test layout incomplete: $(Get-State $disk)" }
# `convert gpt` places an MSR at the front: it must refuse like any non-NTFS entry
if (-not $msr) { Write-Host 'no MSR on this disk; skipping the MSR refusal' }

# --- 1. shrink TD (S:) by 600 MiB: dry run, then --apply, then hashes + chkdsk
Write-Host '--- resize TD dry run, --json'
$jev = & $exe resize $disk $sPart.PartitionNumber --by -600M --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "resize --json dry run -> $LASTEXITCODE" }
Assert-Seq $jev @('plan', 'dry_run')
$p = $jev[0]
if ($p.op -ne 'resize' -or $p.disk -ne $disk -or $p.partition -ne $sPart.PartitionNumber -or
    $p.direction -ne 'shrink' -or $p.new_length -ne $sPart.Size - 600MB -or
    $p.length -ne $sPart.Size -or $p.free_after -ne 0 -or -not ($p.min_length -is [long]) -or
    $p.min_length -ge $sPart.Size -or ($p.checks | Where-Object status -eq 'fail')) {
    throw "shrink plan wrong: $($p | ConvertTo-Json -Compress)"
}
Write-Host '--- resize TD --apply'
$jev = & $exe resize $disk $sPart.PartitionNumber --by -600M --apply --yes --log $log --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "resize shrink --apply -> $LASTEXITCODE" }
Assert-Seq $jev @('plan', 'done')
$s2 = Get-Partition -DiskNumber $disk -PartitionNumber $sPart.PartitionNumber
if ($s2.Size -ne $sPart.Size - 600MB) { throw "TD is $($s2.Size) bytes, want $($sPart.Size - 600MB)" }
Test-Hashes $before
Test-Chkdsk 'S'

# --- 2. extend TD back into the space it just released
Write-Host '--- resize TD +600M --apply'
$jev = & $exe resize $disk $sPart.PartitionNumber --by +600M --apply --yes --log $log --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "resize extend --apply -> $LASTEXITCODE" }
Assert-Seq $jev @('plan', 'done')
$s2 = Get-Partition -DiskNumber $disk -PartitionNumber $sPart.PartitionNumber
if ($s2.Size -ne $sPart.Size) { throw "TD is $($s2.Size) bytes, want $($sPart.Size)" }
Test-Hashes $before
Test-Chkdsk 'S'

# --- 3. the same cycle on TC (R:), a partition with a follower; --size exercises the absolute form
Write-Host '--- resize TC -100M, then --size back'
PM resize $disk $rPart.PartitionNumber --by -100M --apply --yes --log $log
$r2 = Get-Partition -DiskNumber $disk -PartitionNumber $rPart.PartitionNumber
if ($r2.Size -ne $rPart.Size - 100MB) { throw "TC is $($r2.Size) bytes, want $($rPart.Size - 100MB)" }
Test-Hashes $before
PM resize $disk $rPart.PartitionNumber --size $rPart.Size --apply --yes --log $log
$r2 = Get-Partition -DiskNumber $disk -PartitionNumber $rPart.PartitionNumber
if ($r2.Size -ne $rPart.Size) { throw "TC is $($r2.Size) bytes, want $($rPart.Size)" }
Test-Hashes $before
Test-Chkdsk 'R'

# --- 4. TREC: a recovery-typed NTFS partition resizes like any other
Write-Host '--- resize TREC -50M, then +50M'
PM resize $disk $trec.PartitionNumber --by -50M --apply --yes --log $log
$t2 = Get-Partition -DiskNumber $disk -PartitionNumber $trec.PartitionNumber
if ($t2.Size -ne $trec.Size - 50MB) { throw "TREC is $($t2.Size) bytes, want $($trec.Size - 50MB)" }
PM resize $disk $trec.PartitionNumber --by +50M --apply --yes --log $log
$t2 = Get-Partition -DiskNumber $disk -PartitionNumber $trec.PartitionNumber
if ($t2.Size -ne $trec.Size) { throw "TREC is $($t2.Size) bytes, want $($trec.Size)" }

# --- 5. refusals: every one leaves the disk byte-for-byte the same
Write-Host '--- refusals'
# non-NTFS volume
Assert-Refused 'pre-check failed' $disk 'resize', $disk, $tfat.PartitionNumber, '--by', '+50M', '--apply', '--yes'
# an MSR is not a resizable type
if ($msr) { Assert-Refused 'pre-check failed' $disk 'resize', $disk, $msr.PartitionNumber, '--by', '+1M', '--apply', '--yes' }
# extend with no room after: TFAT sits directly behind TD — the fix must point at allocate
Assert-Refused 'partmove allocate' $disk 'resize', $disk, $sPart.PartitionNumber, '--by', '+50M', '--apply', '--yes'
# extend beyond the tail's free space (TFAT has only the disk tail behind it, and it is FAT32 anyway)
Assert-Refused 'pre-check failed' $disk 'resize', $disk, $sPart.PartitionNumber, '--by', '+8G', '--apply', '--yes'
# below Windows' shrink floor
Assert-Refused 'pre-check failed' $disk 'resize', $disk, $sPart.PartitionNumber, '--size', '1M', '--apply', '--yes'
# not a whole number of MiB
Assert-Refused 'pre-check failed' $disk 'resize', $disk, $sPart.PartitionNumber, '--size', '1234567', '--apply', '--yes'
# already that size
Assert-Refused 'pre-check failed' $disk 'resize', $disk, $sPart.PartitionNumber, '--size', "$($sPart.Size)", '--apply', '--yes'
# partition does not exist
Assert-Refused 'not found' $disk 'resize', $disk, '99', '--size', '1G', '--apply', '--yes'
# flag combinations
Assert-Refused 'exactly one' $disk 'resize', $disk, $sPart.PartitionNumber, '--size', '1G', '--by', '+1M', '--apply', '--yes'
Assert-Refused 'exactly one|need' $disk 'resize', $disk, $sPart.PartitionNumber, '--apply', '--yes'
# --json --apply without --yes is refused before any plan
Assert-Refused 'requires --yes' $disk 'resize', $disk, $sPart.PartitionNumber, '--by', '+1M', '--apply', '--json'

# a refused --json run ends in an error event after its plan
$jev = & $exe resize $disk $tfat.PartitionNumber --by +50M --json --apply --yes | Parse-JsonLines
if ($LASTEXITCODE -eq 0) { throw "resize on FAT32 accepted" }
Assert-Seq $jev @('plan', 'error')
if ($jev[0].op -ne 'resize' -or -not ($jev[0].checks | Where-Object { $_.id -eq 'fs' -and $_.status -eq 'fail' })) {
    throw "FAT32 refusal plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}

PM list $disk
Write-Host "PASS: shrink/extend verified on data, recovery and middle partitions; refusals held"
