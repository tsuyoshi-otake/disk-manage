# End-to-end test of `partmove create`/`delete`/`format` on a throwaway VHDX:
#   create (data NTFS, a free letter) -> write files + hashes -> format exFAT -> delete;
#   create --fs none --no-letter; create --type recovery; refusals (ESP/MSR/recovery,
#   delete and format, without --force-system) leaving the disk unchanged; then the
#   same deletes succeeding under --force-system.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\partops-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'partops-run.log'
New-Item -ItemType Directory -Force $Dir | Out-Null
$attached = [Collections.Generic.List[string]]::new()
$BASIC = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'
$EFI = '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
$MSR = '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'
$RECOVERY = '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'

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

function Get-Part([int]$disk, [string]$gptType) {
    Get-Partition -DiskNumber $disk | Where-Object GptType -eq $gptType
}

try {
    # a free drive letter for the volume the test creates (T: may be taken on the host)
    $letter = [char]([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 1)
    if (-not $letter) { throw "no free drive letter" }
    $init = @"
convert gpt
create partition efi size=100
format fs=fat32 quick label=TESP
create partition msr size=16
create partition primary size=400
format fs=ntfs quick label=TREC
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
"@
    $disk = New-TestDisk 'partops.vhdx' 4096 $init
    $esp = Get-Part $disk $EFI
    # `convert gpt` already made an MSR at the front: take the one created above
    $msr = Get-Part $disk $MSR | Sort-Object Offset | Select-Object -Last 1
    $rec = Get-Part $disk $RECOVERY
    if (-not $esp -or -not $msr -or -not $rec) { throw "test layout incomplete: $((Get-Partition -DiskNumber $disk | ForEach-Object GptType) -join ' ')" }

    Write-Host "--- create dry run, --json (letter ${letter}:)"
    $jev = & $exe create $disk --size 600M --label NEWT --letter $letter --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "create --json dry run -> $LASTEXITCODE" }
    if ($jev.Count -ne 2 -or $jev[0].event -ne 'plan' -or $jev[1].event -ne 'dry_run') { throw "create events: $($jev.event -join ',')" }
    $p = $jev[0]
    $used = @(Get-Partition -DiskNumber $disk | ForEach-Object PartitionNumber)
    $wantSlot = (1..128 | Where-Object { $_ -notin $used })[0]
    $tail = (Get-Partition -DiskNumber $disk | Sort-Object Offset | Select-Object -Last 1)
    $wantStart = [math]::Ceiling(($tail.Offset + $tail.Size) / 1MB) * 1MB
    if ($p.op -ne 'create' -or $p.partition -ne $wantSlot -or $p.start -ne $wantStart -or $p.length -ne 600MB -or
        $p.fs -ne 'ntfs' -or $p.letter -ne "${letter}:" -or -not $p.part_id) {
        throw "create plan wrong: $($p | ConvertTo-Json -Compress)"
    }

    Write-Host '--- create --apply'
    PM create $disk --size 600M --label NEWT --letter $letter --apply --yes --log $log
    $np = Get-Partition -DiskNumber $disk | Where-Object { $_.Offset -eq $wantStart }
    if (-not $np -or $np.GptType -ne $BASIC -or $np.DriveLetter -ne $letter) {
        throw "created partition wrong: $($np | Format-List | Out-String)"
    }
    $pnum = $np.PartitionNumber
    $v = Get-Volume -DriveLetter $letter
    if ($v.FileSystem -ne 'NTFS' -or $v.FileSystemLabel -ne 'NEWT') { throw "created volume wrong: $($v | Format-List | Out-String)" }

    Write-Host '--- files + hashes'
    New-Item -ItemType Directory -Force "${letter}:\data" | Out-Null
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    0..3 | ForEach-Object { $b = New-Object byte[] (16MB + $_); $rng.GetBytes($b); [IO.File]::WriteAllBytes("${letter}:\data\f$_.bin", $b) }
    $hashes = Get-ChildItem "${letter}:\data" -File | Get-FileHash | Select-Object Path, Hash
    $again = Get-ChildItem "${letter}:\data" -File | ForEach-Object { [PSCustomObject]@{ Path = $_.FullName; Hash = (Get-FileHash $_.FullName).Hash } }
    if (Compare-Object $hashes $again -Property Path, Hash) { throw "files on the new volume do not read back" }

    Write-Host '--- format exFAT --apply'
    PM format $disk $pnum --fs exfat --label REFMT --apply --yes --log $log
    $v = Get-Volume -DriveLetter $letter
    if ($v.FileSystem -ne 'exFAT' -or $v.FileSystemLabel -ne 'REFMT') { throw "format wrong: $($v | Format-List | Out-String)" }
    if (Test-Path "${letter}:\data") { throw "the old files survived the format" }
    'alive' | Set-Content "${letter}:\ok.txt"
    if ((Get-Content "${letter}:\ok.txt") -ne 'alive') { throw "the reformatted volume is not writable" }

    Write-Host '--- delete --apply (mounted volume)'
    PM delete $disk $pnum --apply --yes --log $log
    if (Get-Partition -DiskNumber $disk -PartitionNumber $pnum -ErrorAction SilentlyContinue) { throw "partition $pnum still there" }
    if (Get-Volume -DriveLetter $letter -ErrorAction SilentlyContinue) { throw "${letter}: still mounted" }

    Write-Host '--- create --fs none --no-letter, then delete it'
    PM create $disk --size 300M --fs none --no-letter --apply --yes --log $log
    $u = Get-Partition -DiskNumber $disk | Sort-Object Offset | Select-Object -Last 1
    if ($u.GptType -ne $BASIC -or $u.DriveLetter) { throw "letterless partition wrong: $($u | Format-List | Out-String)" }
    PM delete $disk $u.PartitionNumber --apply --yes --log $log

    Write-Host '--- create --type recovery at --offset'
    $tail = (Get-Partition -DiskNumber $disk | Sort-Object Offset | Select-Object -Last 1)
    $off = [math]::Ceiling(($tail.Offset + $tail.Size) / 1MB) * 1MB
    PM create $disk --size 256M --type recovery --fs none --offset $off --apply --yes --log $log
    $r2 = Get-Partition -DiskNumber $disk | Where-Object { $_.GptType -eq $RECOVERY -and $_.Offset -eq $off }
    if (-not $r2) { throw "recovery partition not at offset $off" }
    if ($r2.DriveLetter -and $r2.DriveLetter -ne [char]0) { throw "recovery partition got letter $($r2.DriveLetter):" }

    Write-Host '--- refusals without --force-system'
    Assert-Refused 'pre-check failed' $disk 'delete', $disk, $esp.PartitionNumber, '--apply', '--yes'
    Assert-Refused 'pre-check failed' $disk 'format', $disk, $esp.PartitionNumber, '--fs', 'fat32', '--apply', '--yes'
    Assert-Refused 'pre-check failed' $disk 'delete', $disk, $msr.PartitionNumber, '--apply', '--yes'
    Assert-Refused 'pre-check failed' $disk 'format', $disk, $msr.PartitionNumber, '--fs', 'ntfs', '--apply', '--yes'
    Assert-Refused 'pre-check failed' $disk 'delete', $disk, $rec.PartitionNumber, '--apply', '--yes'
    Assert-Refused 'pre-check failed' $disk 'format', $disk, $rec.PartitionNumber, '--fs', 'ntfs', '--apply', '--yes'
    Assert-Refused 'pre-check failed' $disk 'delete', $disk, $r2.PartitionNumber, '--apply', '--yes'
    # too big for the free space: refused, nothing written
    Assert-Refused 'pre-check failed|error' $disk 'create', $disk, '--size', '64G', '--apply', '--yes'

    Write-Host '--- forced deletes work on the test disk'
    PM delete $disk $esp.PartitionNumber --force-system --apply --yes --log $log
    PM delete $disk $msr.PartitionNumber --force-system --apply --yes --log $log
    PM delete $disk $r2.PartitionNumber --force-system --apply --yes --log $log
    # left: the MSR `convert gpt` made and the original recovery partition
    if (@(Get-Partition -DiskNumber $disk).Count -ne 2 -or -not (Get-Part $disk $RECOVERY)) {
        throw "unexpected survivors: $(Get-State $disk)"
    }

    Write-Host '--- format dry run, --json'
    $jev = & $exe format $disk $rec.PartitionNumber --fs exfat --json | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "format on recovery accepted" }
    if ($jev[0].op -ne 'format' -or $jev[-1].event -ne 'error') { throw "format refusal events wrong: $($jev.event -join ',')" }

    Write-Host "PASS: create/format/delete verified on a real volume; refusals held"
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
