# End-to-end test of `partmove convert` on a throwaway VHDX:
#   an MBR disk with one primary + an extended partition holding two logicals,
#   files + hashes recorded
#     -> convert gpt (the logicals flatten into plain GPT entries, exact byte
#        ranges kept, the container gone) -> hashes + chkdsk
#     -> convert mbr (the now-flat 3 partitions -> 3 primaries) -> hashes + chkdsk
#   A simulated crash mid-write (--crash-after) in each direction must leave the
#   disk readable in at least one style; re-running convert finishes it.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\convert-vhdx-test.ps1 [-Dir <scratch dir>] [-SectorSize 4096]
param([string]$Dir = 'X:\disk-manage-testenv', [ValidateSet(512, 4096)] [int]$SectorSize = 512)
$ErrorActionPreference = 'Stop'
# the refusal checks match English messages; a Japanese Windows would print them in Japanese
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$vhd = Join-Path $Dir 'convert.vhdx'
$log = Join-Path $Dir 'convert-run.log'
New-Item -ItemType Directory -Force $Dir | Out-Null
$BASIC = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
function Assert-Seq($ev, [string[]]$want) {
    if ($ev.Count -ne $want.Count) { throw "expected events [$($want -join ',')], got [$($ev.event -join ',')]" }
    for ($i = 0; $i -lt $want.Count; $i++) { if ($ev[$i].event -ne $want[$i]) { throw "event $i is $($ev[$i].event), want $($want[$i])" } }
}

# Hash every file under $root\data and return (name, hash) pairs.
function Get-Hashes([string]$letter) {
    # the volume may take a moment to mount again after a layout change
    for ($t = 0; $t -lt 30 -and -not (Test-Path "${letter}:\data"); $t++) { Start-Sleep 1 }
    if (-not (Test-Path "${letter}:\data")) {
        Get-Partition -DiskNumber $disk | Format-Table PartitionNumber, Offset, Size, Type, DriveLetter, IsOffline | Out-Host
        Get-Volume | Where-Object DriveLetter | Format-Table DriveLetter, FileSystemLabel, FileSystem, Size | Out-Host
    }
    @(Get-ChildItem "${letter}:\data" -File | ForEach-Object {
        [PSCustomObject]@{ Name = $_.Name; Hash = (Get-FileHash $_.FullName).Hash }
    })
}
function Compare-Hashes($before, $after, [string]$what) {
    if (Compare-Object $before $after -Property Name, Hash) { throw "HASH MISMATCH after $what" }
}
# Find the partition at $offset on $disk and give it drive letter $letter.
function Set-PartLetter([int]$disk, [int64]$offset, [char]$letter) {
    $p = Get-Partition -DiskNumber $disk | Where-Object Offset -eq $offset
    if (-not $p) { throw "partition at offset $offset is gone" }
    if ($p.DriveLetter -ne $letter) {
        # an attach may have handed our letter to a sibling volume on its own
        $o = Get-Partition -DiskNumber $disk | Where-Object { $_.DriveLetter -eq $letter -and $_.Offset -ne $offset }
        if ($o) { Remove-PartitionAccessPath -DiskNumber $disk -PartitionNumber $o.PartitionNumber -AccessPath "${letter}:\" }
        Set-Partition -DiskNumber $disk -PartitionNumber $p.PartitionNumber -NewDriveLetter $letter | Out-Null
        $p = Get-Partition -DiskNumber $disk | Where-Object Offset -eq $offset
    }
    if ($p.DriveLetter -ne $letter) { throw "could not give letter ${letter}: to the partition at $offset" }
    $p
}
function Get-OfflineParts { @(Get-Partition -DiskNumber $disk | Where-Object { $_.MbrType -notin 5, 15 -and $_.IsOffline }) }
# Windows can bring a reattached crashed disk's partitions up offline, with no
# drive letters (seen after the GPT->MBR crash on 512 and 4Kn, on and off, and
# with partmove builds from before #104 too). Set-Partition -IsOffline answers
# Not Supported for them; attaching once more has brought them up every time.
# The bytes are untouched either way: the hashes below decide.
function Restore-OnlineParts {
    if (-not (Get-OfflineParts).Count) { return }
    Write-Host '    Windows left the partitions offline after the reattach; attaching once more'
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr`nattach vdisk" | Out-Null
    Start-Sleep 2
    $script:disk = (Get-DiskImage $vhd | Get-Disk).Number
    if ((Get-OfflineParts).Count) { throw "partitions still offline after attaching once more" }
}
# Take the test's letters off before the final detach: here, the volumes this test
# detached with their letters kept them as not-ready drives until a reboot.
function Remove-TestLetters {
    $img = Get-DiskImage $vhd -ErrorAction SilentlyContinue | Get-Disk -ErrorAction SilentlyContinue
    if (-not $img -or $img.BusType -ne 'File Backed Virtual') { return }
    foreach ($p in @(Get-Partition -DiskNumber $img.Number -ErrorAction SilentlyContinue)) {
        if ($p.DriveLetter -and "$($p.DriveLetter)" -in @("$L1", "$L2", "$L3")) {
            Remove-PartitionAccessPath -DiskNumber $img.Number -PartitionNumber $p.PartitionNumber -AccessPath "$($p.DriveLetter):\" -ErrorAction SilentlyContinue
        }
    }
}
# The partition list Windows reports, reduced to (offset,size) pairs in order.
function Get-Ranges([int]$n) {
    @(Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Where-Object { $_.MbrType -notin 5, 15 } | Sort-Object Offset |
        ForEach-Object { [PSCustomObject]@{ Offset = $_.Offset; Size = $_.Size } })
}
function Compare-Ranges($before, $after, [string]$what) {
    if (Compare-Object $before $after -Property Offset, Size) {
        throw "partition ranges changed by ${what}: $($before | ConvertTo-Json -Compress) -> $($after | ConvertTo-Json -Compress)"
    }
}

try {
    # three letters the test can rely on across re-enumerations: the highest free
    # ones, away from the low letters Windows hands new volumes on its own
    # GetLogicalDrives also lists stale DOS-device links a dead volume left behind
    $used = [IO.Directory]::GetLogicalDrives() | ForEach-Object { $_[0] }
    $L = [char[]]([int][char]'Z'..[int][char]'G') | Where-Object { $_ -notin $used }
    if ($L.Count -lt 3) { throw "need three free drive letters G:-Z:" }
    ($L1, $L2, $L3) = $L[0..2]

    # fresh VHDX; diskpart cannot set the sector size, so 4Kn goes through virtdisk.dll
    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" | Out-Null; Remove-Item $vhd }
    $create = "create vdisk file=`"$vhd`" maximum=4096 type=expandable"
    if ($SectorSize -ne 512) {
        & "$PSScriptRoot\new-vhdx.ps1" -Path $vhd -SizeMB 4096 -SectorSize $SectorSize
        $create = "select vdisk file=`"$vhd`""
    }
    Invoke-DP @"
$create
attach vdisk
convert mbr
create partition primary size=400
format fs=ntfs quick label=TP1
assign letter=$L1
create partition extended size=2500
create partition logical size=1200
format fs=ntfs quick label=TL1
assign letter=$L2
create partition logical
format fs=fat32 quick label=TL2
assign letter=$L3
"@ | Out-Null
    $img = Get-DiskImage $vhd | Get-Disk
    if ($img.BusType -ne 'File Backed Virtual') { throw "disk $($img.Number) is not the test VHDX" }
    $disk = $img.Number
    Write-Host "test disk = $disk (MBR, $((Get-Disk $disk).LogicalSectorSize)-byte sectors, letters ${L1}: ${L2}: ${L3}:)"
    if ((Get-Disk $disk).PartitionStyle -ne 'MBR') { throw "expected an MBR disk" }
    if ((Get-Disk $disk).LogicalSectorSize -ne $SectorSize) { throw "expected $SectorSize-byte sectors" }
    $parts0 = Get-Ranges $disk
    if ($parts0.Count -ne 3) { Get-Partition -DiskNumber $disk | Format-Table PartitionNumber, Offset, Size, Type, MbrType | Out-Host; throw "expected 3 partitions (1 primary + 2 logical), got $($parts0.Count)" }

    # files + hashes on all three volumes
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    foreach ($d in @($L1, $L2, $L3)) {
        for ($t = 0; $t -lt 30 -and -not (Test-Path "${d}:\"); $t++) { Start-Sleep 1 }
        New-Item -ItemType Directory -Force "${d}:\data" | Out-Null
        0..3 | ForEach-Object { $b = New-Object byte[] (4MB + 1000 * $_); $rng.GetBytes($b); [IO.File]::WriteAllBytes("${d}:\data\f$_.bin", $b) }
    }
    $h0 = @{}; foreach ($d in @($L1, $L2, $L3)) { $h0[$d] = Get-Hashes $d }

    Write-Host '--- convert gpt dry run, --json'
    $jev = & $exe convert $disk --to gpt --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "convert --json dry run -> $LASTEXITCODE" }
    Assert-Seq $jev @('plan', 'dry_run')
    $p = $jev[0]
    if ($p.op -ne 'convert' -or $p.from -ne 'mbr' -or $p.to -ne 'gpt' -or $p.parts.Count -ne 3 -or $p.dropped.Count -ne 0) {
        throw "convert plan wrong: $($p | ConvertTo-Json -Compress)"
    }
    for ($i = 0; $i -lt 3; $i++) {
        if ($p.parts[$i].start -ne $parts0[$i].Offset -or $p.parts[$i].length -ne $parts0[$i].Size) {
            throw "plan moved partition $($i+1): $($p.parts[$i] | ConvertTo-Json -Compress)"
        }
    }
    if (-not (@($p.parts | Where-Object logical).Count -eq 2)) { throw "the 2 logicals are not marked in the plan" }

    Write-Host '--- convert gpt --apply'
    PM convert $disk --to gpt --apply --yes --log $log
    if ((Get-Disk $disk).PartitionStyle -ne 'GPT') { throw "still not GPT" }
    Compare-Ranges $parts0 (Get-Ranges $disk) 'MBR->GPT'
    $gptParts = Get-Partition -DiskNumber $disk | Sort-Object Offset
    if (@($gptParts | Where-Object GptType -eq $BASIC).Count -ne 3) { throw "expected 3 basic-data GPT partitions" }
    Start-Sleep 2
    $i = 0; foreach ($d in @($L1, $L2, $L3)) { Set-PartLetter $disk $parts0[$i].Offset $d | Out-Null; $i++ }
    Start-Sleep 1
    $i = 0; foreach ($d in @($L1, $L2, $L3)) {
        Compare-Hashes $h0[$d] (Get-Hashes $d) 'MBR->GPT'
        chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー'
        $i++
    }

    Write-Host '--- convert mbr --apply (3 partitions -> 3 primaries)'
    PM convert $disk --to mbr --apply --yes --log $log
    if ((Get-Disk $disk).PartitionStyle -ne 'MBR') { throw "still not MBR" }
    Compare-Ranges $parts0 (Get-Ranges $disk) 'GPT->MBR'
    Start-Sleep 2
    $i = 0; foreach ($d in @($L1, $L2, $L3)) { Set-PartLetter $disk $parts0[$i].Offset $d | Out-Null; $i++ }
    Start-Sleep 1
    foreach ($d in @($L1, $L2, $L3)) {
        Compare-Hashes $h0[$d] (Get-Hashes $d) 'GPT->MBR'
        chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー'
    }

    Write-Host '--- crash mid MBR->GPT (--crash-after 2): LBA 0 still reads MBR'
    & $exe convert $disk --to gpt --apply --crash-after 2 --yes --log $log | Out-Null
    if ($LASTEXITCODE -ne 99) { throw "expected simulated crash (exit 99), got $LASTEXITCODE" }
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr`nattach vdisk" | Out-Null
    Start-Sleep 2
    $disk = (Get-DiskImage $vhd | Get-Disk).Number
    $style = (Get-Disk $disk).PartitionStyle
    if ($style -notin 'MBR', 'GPT') { throw "disk does not parse after the crash ($style)" }
    if (@(Get-Ranges $disk).Count -eq 0) { throw "no partitions readable after the crash" }
    Write-Host "    crashed disk reads as $style with all partitions"

    Write-Host '--- re-run convert gpt finishes the crashed conversion'
    PM convert $disk --to gpt --apply --yes --log $log
    if ((Get-Disk $disk).PartitionStyle -ne 'GPT') { throw "re-run did not finish" }
    Compare-Ranges $parts0 (Get-Ranges $disk) 're-run'
    Start-Sleep 2
    Restore-OnlineParts
    $i = 0; foreach ($d in @($L1, $L2, $L3)) { Set-PartLetter $disk $parts0[$i].Offset $d | Out-Null; $i++ }
    foreach ($d in @($L1, $L2, $L3)) { Compare-Hashes $h0[$d] (Get-Hashes $d) 'crash+re-run' }

    Write-Host '--- crash mid GPT->MBR (--crash-after 1): only the new MBR landed'
    & $exe convert $disk --to mbr --apply --crash-after 1 --yes --log $log | Out-Null
    if ($LASTEXITCODE -ne 99) { throw "expected simulated crash (exit 99), got $LASTEXITCODE" }
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr`nattach vdisk" | Out-Null
    Start-Sleep 2
    $disk = (Get-DiskImage $vhd | Get-Disk).Number
    $style = (Get-Disk $disk).PartitionStyle
    if ($style -notin 'MBR', 'GPT') { throw "disk does not parse after the crash ($style)" }
    if (@(Get-Ranges $disk).Count -eq 0) { throw "no partitions readable after the crash" }
    Write-Host "    crashed disk reads as $style with all partitions"

    Write-Host '--- re-run convert mbr finishes (wipes the GPT remnants too)'
    PM convert $disk --to mbr --apply --yes --log $log
    if ((Get-Disk $disk).PartitionStyle -ne 'MBR') { throw "re-run did not finish" }
    Compare-Ranges $parts0 (Get-Ranges $disk) 're-run'
    Start-Sleep 2
    Restore-OnlineParts
    $i = 0; foreach ($d in @($L1, $L2, $L3)) { Set-PartLetter $disk $parts0[$i].Offset $d | Out-Null; $i++ }
    foreach ($d in @($L1, $L2, $L3)) {
        Compare-Hashes $h0[$d] (Get-Hashes $d) 'crash+re-run'
        chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー'
    }

    Write-Host '--- refusals'
    $sys = (Get-Disk | Where-Object IsSystem).Number
    $out = & $exe convert $sys --to mbr 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -eq 0 -or -not ($out -match 'running Windows')) { $out; throw "system disk not refused" }
    $out = & $exe convert $disk --to bogus 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -eq 0 -or -not ($out -match '--to must be')) { $out; throw "bogus --to not refused" }
    $jev = & $exe convert $disk --to mbr --json | Parse-JsonLines
    if ($jev[0].already -ne $true -or $jev[-1].event -notin 'dry_run', 'done') { throw "already-MBR plan wrong: $($jev.event -join ',')" }

    Write-Host 'PASS: convert round-trip kept every partition byte range and file; crashes left a readable disk that re-running finished'
} finally {
    if (Test-Path $vhd) {
        Remove-TestLetters
        Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd
    }
}
