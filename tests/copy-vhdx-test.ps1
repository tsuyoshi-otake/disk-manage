# End-to-end test of `partmove copy`: an NTFS partition on one VHDX (mounted, so the
# VSS path runs) onto a second VHDX — first at the same size, then with --size +1 GiB
# so the copied NTFS is extended. The copies get fresh partition GUIDs; hashes and
# chkdsk verify the data. Also: the --json event sequence, first-fit placement, and
# the refusals (same disk, smaller --size, a partition that does not exist).
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\copy-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'copy-run.log'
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
        ForEach-Object { "$($_.PartitionNumber):$($_.Offset)+$($_.Size):$($_.GptType):$($_.Guid)" }
    "$((Get-Disk $n).PartitionStyle) $($p -join ' ')"
}

function Assert-Refused([string]$pattern, [int]$disk, [string[]]$arguments) {
    $before = Get-State $disk
    $out = & $exe @arguments 2>&1 | ForEach-Object { "$_" }
    $rc = $LASTEXITCODE
    Write-Host "partmove $arguments -> exit $rc"
    if ($rc -eq 0) { throw "accepted: partmove $arguments" }
    if (-not ($out -match $pattern)) { $out | ForEach-Object { Write-Host "    $_" }; throw "failed without '$pattern'" }
    if ((Get-State $disk) -ne $before) { throw "disk changed: $before -> $(Get-State $disk)" }
}

function Get-Hashes([string]$root) {
    Get-ChildItem $root -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch 'System Volume Information' } |
        ForEach-Object { [pscustomobject]@{ Path = $_.FullName.Substring(3); Hash = (Get-FileHash $_.FullName).Hash } }
}

try {
    # two free drive letters: the source volume (so it is mounted -> VSS) and --letter
    # GetLogicalDrives also lists stale DOS-device links a dead volume left behind
    $used = [IO.Directory]::GetLogicalDrives() | ForEach-Object { $_[0] }
    $free = [char[]]([int][char]'M'..[int][char]'Z') | Where-Object { $_ -notin $used }
    if ($free.Count -lt 2) { throw "need two free drive letters" }
    $srcLetter = [char]$free[0]; $copyLetter = [char]$free[1]

    # the source: MSR (from convert gpt) then a 1024 MB NTFS volume with files
    $init = @"
convert gpt
create partition primary size=1024
format fs=ntfs quick label=TCOPY
assign letter=$srcLetter
"@
    $src = New-TestDisk 'copysrc.vhdx' 4096 $init
    $sp = Get-Partition -DiskNumber $src | Where-Object GptType -eq $BASIC
    if (-not $sp -or $sp.DriveLetter -ne $srcLetter) { throw "source partition not set up: $($sp | Format-List | Out-String)" }
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    New-Item -ItemType Directory -Force "${srcLetter}:\data" | Out-Null
    0..3 | ForEach-Object { $b = New-Object byte[] (24MB + $_); $rng.GetBytes($b); [IO.File]::WriteAllBytes("${srcLetter}:\data\f$_.bin", $b) }
    'live' | Set-Content "${srcLetter}:\note.txt"
    $hashes = Get-Hashes "${srcLetter}:\"

    # the target: MSR + a small basic partition, so first-fit lands after it
    $init = @"
convert gpt
create partition primary size=500
"@
    $dst = New-TestDisk 'copydst.vhdx' 4096 $init
    $tail = Get-Partition -DiskNumber $dst | Sort-Object Offset | Select-Object -Last 1
    $wantStart = [math]::Ceiling(($tail.Offset + $tail.Size) / 1MB) * 1MB
    $srcLen = $sp.Size

    Write-Host '--- copy dry run, --json'
    $jev = & $exe copy $src $sp.PartitionNumber $dst --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "copy --json dry run -> $LASTEXITCODE" }
    if ($jev.Count -ne 2 -or $jev[0].event -ne 'plan' -or $jev[1].event -ne 'dry_run') { throw "copy events: $($jev.event -join ',')" }
    $p = $jev[0]
    if ($p.op -ne 'copy' -or $p.src_disk -ne $src -or $p.src_partition -ne $sp.PartitionNumber -or
        $p.disk -ne $dst -or $p.start -ne $wantStart -or $p.length -ne $srcLen -or $p.requested -ne $null -or
        $p.letter -ne 'none' -or $p.method_kind -ne 'vss' -or $p.apply -or
        $p.part_id -eq $p.src_part_id -or -not $p.part_id) {
        throw "copy plan wrong: $($p | ConvertTo-Json -Compress)"
    }
    if (-not ($p.checks | Where-Object { $_.id -eq 'commit' -and $_.status -eq 'ok' })) { throw "no commit-order check in the plan" }

    Write-Host '--- refusals (disks must not change)'
    Assert-Refused 'pre-check failed|error' $src 'copy', $src, $sp.PartitionNumber, $src, '--apply', '--yes'
    Assert-Refused 'pre-check failed|error' $dst 'copy', $src, $sp.PartitionNumber, $dst, '--size', '512M', '--apply', '--yes'
    Assert-Refused 'not found|error' $dst 'copy', $src, '99', $dst, '--apply', '--yes'

    Write-Host '--- copy --apply, same size (--json)'
    $jev = & $exe copy $src $sp.PartitionNumber $dst --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "copy failed" }
    if ($jev[0].event -ne 'plan' -or -not $jev[0].apply) { throw "first event $($jev[0].event), want plan with apply" }
    if ($jev[1].event -ne 'vss') { throw "second event $($jev[1].event), want vss" }
    if ($jev[-1].event -ne 'done' -or $jev[-1].op -ne 'copy') { throw "last event $($jev[-1].event), want copy done" }
    $bad = $jev[2..($jev.Count - 2)] | Where-Object { $_.event -notin 'warning', 'progress', 'partition_done' }
    if ($bad) { throw "unexpected events mid-run: $($bad.event -join ',')" }
    $pd = $jev | Where-Object event -eq 'partition_done'
    if (-not $pd -or -not $pd[0].verified) { throw "no verified partition_done" }
    $prog = @($jev | Where-Object event -eq 'progress')
    if (-not $prog -or $prog[-1].done -ne $prog[-1].total) { throw "no 100% progress event" }

    $np = Get-Partition -DiskNumber $dst | Where-Object { $_.Offset -eq $wantStart }
    if (-not $np -or $np.GptType -ne $BASIC -or $np.Size -ne $srcLen) {
        throw "copied partition wrong: $($np | Format-List | Out-String)"
    }
    if ($np.Guid -eq $sp.Guid) { throw "the copy reused the source's partition GUID" }
    if ($np.DriveLetter -and $np.DriveLetter -ne [char]0) { throw "letterless copy got letter $($np.DriveLetter):" }

    Write-Host '--- same-size copy: hashes + chkdsk'
    $np | Set-Partition -NewDriveLetter $copyLetter
    $after = Get-Hashes "${copyLetter}:\"
    $diff = Compare-Object $hashes $after -Property Path, Hash
    if ($diff) { $diff; throw "MISMATCH on the same-size copy" }
    chkdsk "${copyLetter}:" | Select-String 'found no problems|問題は見つかりませんでした|errors found|エラーが見つかり'
    Write-Host "  $($after.Count) files identical"
    # drop the letter again so the second copy's --letter is free
    Remove-PartitionAccessPath -DiskNumber $dst -PartitionNumber $np.PartitionNumber -AccessPath "${copyLetter}:\"

    Write-Host '--- copy --apply, --size +1 GiB, --letter'
    $growLen = $srcLen + 1GB
    $jev = & $exe copy $src $sp.PartitionNumber $dst --size $growLen --letter $copyLetter --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "grown copy failed" }
    $p = $jev[0]
    if ($p.requested -ne $growLen -or $p.length -ne $growLen -or $p.letter -ne "${copyLetter}:") {
        throw "grown copy plan wrong: $($p | ConvertTo-Json -Compress)"
    }
    if (-not ($p.checks | Where-Object { $_.id -eq 'grow' -and $_.status -eq 'ok' })) { throw "no grow check in the plan" }
    if ($jev[-1].event -ne 'done') { throw "last event $($jev[-1].event), want done" }

    $gp = Get-Partition -DiskNumber $dst | Where-Object Size -eq $growLen
    if (-not $gp -or $gp.DriveLetter -ne $copyLetter -or $gp.Guid -eq $sp.Guid) {
        throw "grown copy wrong: $($gp | Format-List | Out-String)"
    }
    $v = Get-Volume -DriveLetter $copyLetter
    if ($v.Size -lt $growLen - 8MB) { throw "the copied NTFS did not extend: volume is $($v.Size) bytes" }

    Write-Host '--- grown copy: hashes + chkdsk'
    $after = Get-Hashes "${copyLetter}:\"
    $diff = Compare-Object $hashes $after -Property Path, Hash
    if ($diff) { $diff; throw "MISMATCH on the grown copy" }
    chkdsk "${copyLetter}:" | Select-String 'found no problems|問題は見つかりませんでした|errors found|エラーが見つかり'
    Write-Host "  $($after.Count) files identical on the grown copy"

    Write-Host '--- copy --json dry run onto a full layout reports the refusal in-band'
    Assert-Refused 'pre-check failed|error|no free space|収まり' $dst 'copy', $src, $sp.PartitionNumber, $dst, '--size', '8G', '--apply', '--yes'

    Write-Host "PASS: same-size and +1 GiB copies verified; fresh GUIDs, first-fit placement, refusals held"
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
