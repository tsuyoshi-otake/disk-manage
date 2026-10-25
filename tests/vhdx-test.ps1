# End-to-end test on a throwaway VHDX that mimics the real disk:
#   [C (R:)] [recovery] [D (S:)]  ->  shrink D, slide D + recovery right, extend C.
# Run elevated from the repo root:  powershell -File tests\vhdx-test.ps1 [-CrashTest]
# -SectorSize 4096 builds the VHDX as a 4Kn disk (logical sectors of 4096 bytes).
param([switch]$CrashTest, [int]$ShiftMB = 600, [string]$Dir = 'X:\disk-manage-testenv', [ValidateSet(512, 4096)] [int]$SectorSize = 512)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env_ = $Dir # scratch VHDXs live off the system disk
$vhd  = Join-Path $env_ 'test.vhdx'
$exe  = Join-Path $root 'target\release\partmove.exe'
$jnl  = Join-Path $env_ 'partmove.journal'
$log  = Join-Path $env_ 'run.log' # --apply run log, kept with the test files
New-Item -ItemType Directory -Force $env_ | Out-Null

function Invoke-DP([string]$script) {
    $f = Join-Path $env_ 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }

# --json (docs/json-protocol.md): every stdout line must parse as one JSON event/document.
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
# exactly these events, in this order
function Assert-Seq($ev, [string[]]$want) {
    if ($ev.Count -ne $want.Count) { throw "expected events [$($want -join ',')], got [$($ev.event -join ',')]" }
    for ($i = 0; $i -lt $want.Count; $i++) { if ($ev[$i].event -ne $want[$i]) { throw "event $i is $($ev[$i].event), want $($want[$i])" } }
}
# a successful run: plan, then any of (warning|progress), ending in done with a 100% progress
function Assert-Run($ev) {
    if ($ev[0].event -ne 'plan') { throw "first event is $($ev[0].event), want plan" }
    if ($ev[-1].event -ne 'done') { throw "last event is $($ev[-1].event), want done" }
    $bad = $ev[1..($ev.Count - 2)] | Where-Object { $_.event -notin 'warning', 'progress' }
    if ($bad) { throw "unexpected events mid-run: $($bad.event -join ',')" }
    $prog = @($ev | Where-Object event -eq 'progress')
    if (-not $prog -or $prog[-1].done -ne $prog[-1].total) { throw "no 100% progress event" }
}

# fresh disk
Remove-Item -ErrorAction SilentlyContinue $jnl
if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr"; Remove-Item $vhd }
# an earlier clone-vhdx-test leaves clone.vhdx attached holding R:/S: — free the letters
$clone = Join-Path $env_ 'clone.vhdx'
if (Test-Path $clone) { Invoke-DP "select vdisk file=`"$clone`"`ndetach vdisk noerr"; Remove-Item $clone }
$create = "create vdisk file=`"$vhd`" maximum=4096 type=expandable"
if ($SectorSize -ne 512) { # diskpart cannot set the sector size
    & "$PSScriptRoot\new-vhdx.ps1" -Path $vhd -SizeMB 4096 -SectorSize $SectorSize
    $create = "select vdisk file=`"$vhd`""
}
Invoke-DP @"
$create
attach vdisk
convert gpt
create partition primary size=1500
format fs=ntfs quick label=TC
assign letter=R
create partition primary size=300
format fs=ntfs quick label=TREC
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
create partition primary
format fs=ntfs quick label=TD
assign letter=S
"@
$disk = (Get-DiskImage $vhd | Get-Disk).Number
Write-Host "test disk = $disk, $((Get-Disk $disk).LogicalSectorSize)-byte sectors"
if ((Get-Disk $disk).LogicalSectorSize -ne $SectorSize) { throw "expected $SectorSize-byte sectors" }

# test data: random files on D (S:) and C (R:), hashes recorded
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
foreach ($d in 'S','R') {
    New-Item -ItemType Directory -Force "${d}:\data" | Out-Null
    $sizes = if ($d -eq 'S') { 64MB,128MB,256MB,512MB,1MB,4KB,17 } else { 200MB }
    $i = 0
    foreach ($s in $sizes) {
        $buf = New-Object byte[] $s; $rng.GetBytes($buf)
        [IO.File]::WriteAllBytes("${d}:\data\f$i.bin", $buf); $i++
    }
}
$before = Get-ChildItem S:\data,R:\data -File | Get-FileHash | Select-Object Path,Hash

PM list $disk
$parts = Get-Partition -DiskNumber $disk | Sort-Object Offset
$cPart = $parts | Where-Object DriveLetter -eq 'R'
$recov = $parts | Where-Object { $_.GptType -eq '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}' }
$dPart = $parts | Where-Object DriveLetter -eq 'S'

# 1. shrink D from its end
Invoke-DP "select volume S`nshrink desired=$ShiftMB"

# --json pass: listings and a dry run, every stdout line parsed (docs/json-protocol.md)
$jdoc = & $exe disks --json | ConvertFrom-Json
$jdisk = @($jdoc.disks | Where-Object number -eq $disk)
if ($jdisk.Count -ne 1 -or $jdisk[0].style -ne 'gpt' -or $jdisk[0].partitions.Count -lt 3) { throw "disks --json lost the test disk" }
$jdoc = & $exe list $disk --json | ConvertFrom-Json
if ($jdoc.disk.number -ne $disk -or $jdoc.disk.free.Count -lt 1) { throw "list --json: no free gap after the shrink" }
$jdoc = & $exe journal --journal $jnl --json | ConvertFrom-Json
if ($jdoc.exists) { throw "journal --json: unexpected journal before the move" }
$newStart = $dPart.Offset + $ShiftMB * 1MB
$jev = & $exe move $disk $dPart.PartitionNumber --by "${ShiftMB}M" --journal $jnl --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "move --json dry run -> $LASTEXITCODE" }
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].disk -ne $disk -or $jev[0].partition -ne $dPart.PartitionNumber -or
    $jev[0].direction -ne 'right' -or $jev[0].to -ne $newStart -or -not $jev[0].aligned) {
    throw "move --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}

# 2. slide D, then recovery, right (the first move exercises --json --apply)
if ($CrashTest) {
    $jev = & $exe move $disk $dPart.PartitionNumber --by "${ShiftMB}M" --journal $jnl --apply --crash-after 7 --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 99) { throw "expected simulated crash" }
    if ($jev[0].event -ne 'plan' -or ($jev | Where-Object { $_.event -in 'done', 'error', 'dry_run' })) {
        throw "crash run events wrong: $($jev.event -join ',')"
    }
    $jdoc = & $exe journal --journal $jnl --json | ConvertFrom-Json
    if (-not $jdoc.exists -or $jdoc.phase -ne 'copy' -or $jdoc.done -le 0) { throw "journal --json after crash: $($jdoc | ConvertTo-Json -Compress)" }
    Write-Host "--- after simulated crash:"; PM list $disk
    $jev = & $exe resume --journal $jnl --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "partmove resume --json -> $LASTEXITCODE" }
    Assert-Run $jev
    if (-not $jev[0].resume -or $jev[0].phase -ne 'copy' -or $jev[0].done -le 0) { throw "resume plan wrong: $($jev[0] | ConvertTo-Json -Compress)" }
    if ($jev[-1].start -ne $newStart) { throw "resume done.start = $($jev[-1].start), want $newStart" }
} else {
    $jev = & $exe move $disk $dPart.PartitionNumber --by "${ShiftMB}M" --journal $jnl --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "partmove move --json -> $LASTEXITCODE" }
    Assert-Run $jev
    if ($jev[-1].start -ne $newStart) { throw "done.start = $($jev[-1].start), want $newStart" }
}
PM move $disk $recov.PartitionNumber --by "${ShiftMB}M" --journal $jnl --apply --yes --log $log
# 3. extend C into the freed space
Invoke-DP "select volume R`nextend"
PM list $disk

# verify
Start-Sleep 2
$after = Get-ChildItem S:\data,R:\data -File | Get-FileHash | Select-Object Path,Hash
$diff = Compare-Object $before $after -Property Path,Hash
foreach ($d in 'R','S') { chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー' }
Get-Volume -DriveLetter R,S | Format-Table DriveLetter,FileSystemLabel,@{n='SizeMB';e={[int]($_.Size/1MB)}} -Auto
if ($diff) { $diff; throw "HASH MISMATCH" }
Write-Host "PASS: all $($after.Count) files intact"
