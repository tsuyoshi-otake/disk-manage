# ssdclone end-to-end on the host: clone the partmove test VHDX (mounted, VSS path) to a larger
# blank VHDX, detach the source, bring the clone online and compare every file + chkdsk.
# Run elevated from the repo root after tests\vhdx-test.ps1:  pwsh -File tests\clone-vhdx-test.ps1
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env_ = $Dir # same dir as tests\vhdx-test.ps1
$src  = Join-Path $env_ 'test.vhdx'
$dst  = Join-Path $env_ 'clone.vhdx'
$exe  = Join-Path $root 'target\release\ssdclone.exe'

function Invoke-DP([string]$script) {
    $f = Join-Path $env_ 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}

# --json (docs/json-protocol.md): every stdout line must parse as one JSON event.
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
function Assert-Seq($ev, [string[]]$want) {
    if ($ev.Count -ne $want.Count) { throw "expected events [$($want -join ',')], got [$($ev.event -join ',')]" }
    for ($i = 0; $i -lt $want.Count; $i++) { if ($ev[$i].event -ne $want[$i]) { throw "event $i is $($ev[$i].event), want $($want[$i])" } }
}

# an attached earlier clone has the same disk GUID: remove it before touching the source
if (Test-Path $dst) { Invoke-DP "select vdisk file=`"$dst`"`ndetach vdisk noerr"; Remove-Item $dst }
if (-not (Get-DiskImage $src).Attached) { Mount-DiskImage $src | Out-Null }
$srcDisk = (Get-DiskImage $src | Get-Disk).Number
function Set-Letters($disk) {
    $p = Get-Partition -DiskNumber $disk | Where-Object Type -eq 'Basic' | Sort-Object Offset
    for ($i = 0; $i -lt $p.Count; $i++) {
        $l = ('R', 'S')[$i]
        if ($p[$i].DriveLetter -ne $l) { $p[$i] | Set-Partition -NewDriveLetter $l }
    }
}
Set-Letters $srcDisk
# write some fresh data while the volume stays mounted, so VSS has something live to snapshot
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
$buf = New-Object byte[] (32MB); $rng.GetBytes($buf); [IO.File]::WriteAllBytes('S:\data\live.bin', $buf)
$before = Get-ChildItem R:\, S:\ -Recurse -File -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -notmatch 'System Volume Information' } |
    ForEach-Object { [pscustomobject]@{ Path = $_.FullName.Substring(3); Hash = (Get-FileHash $_.FullName).Hash } }

# the target gets the source's logical sector size (4Kn after vhdx-test.ps1 -SectorSize 4096)
$ss = (Get-Disk $srcDisk).LogicalSectorSize
if ($ss -eq 512) { Invoke-DP "create vdisk file=`"$dst`" maximum=5120 type=expandable`nattach vdisk" }
else {
    & "$PSScriptRoot\new-vhdx.ps1" -Path $dst -SizeMB 5120 -SectorSize $ss
    Invoke-DP "select vdisk file=`"$dst`"`nattach vdisk"
}
$dstDisk = (Get-DiskImage $dst | Get-Disk).Number
Write-Host "source disk $srcDisk -> target disk $dstDisk ($ss-byte sectors)"

# --json pass: a dry run, then the real clone; every stdout line parses as an event
$jev = & $exe clone $srcDisk $dstDisk --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "ssdclone --json dry run -> $LASTEXITCODE" }
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].apply -or $jev[0].source.number -ne $srcDisk -or $jev[0].target.number -ne $dstDisk) {
    throw "clone plan wrong: $($jev[0] | ConvertTo-Json -Compress -Depth 4)"
}
if (@($jev[0].partitions | Where-Object method_kind -eq 'vss').Count -lt 1) { throw "no vss partitions in the dry-run plan" }

$jev = & $exe clone $srcDisk $dstDisk --apply --yes --log (Join-Path $env_ 'run.log') --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "ssdclone failed" }
if ($jev[0].event -ne 'plan' -or -not $jev[0].apply) { throw "first event $($jev[0].event), want plan with apply" }
if ($jev[1].event -ne 'vss') { throw "second event $($jev[1].event), want vss" }
if ($jev[-1].event -ne 'done') { throw "last event $($jev[-1].event), want done" }
$bad = $jev[2..($jev.Count - 2)] | Where-Object { $_.event -notin 'warning', 'progress', 'partition_done' }
if ($bad) { throw "unexpected events mid-run: $($bad.event -join ',')" }
if (@($jev | Where-Object event -eq 'partition_done').Count -lt 4) { throw "expected 4 partition_done events" }
$prog = @($jev | Where-Object event -eq 'progress')
if (-not $prog -or $prog[-1].overall_done -ne $prog[-1].overall_total) { throw "no 100% progress event" }
if ($jev[-1].moved -or $jev[-1].bitlocker_reenable) { throw "done flags wrong: $($jev[-1] | ConvertTo-Json -Compress)" }

# swap: detach the source, bring the clone online (it was offline: same disk GUID)
Dismount-DiskImage $src | Out-Null
Start-Sleep 2
$d = Get-Disk $dstDisk
if ($d.IsOffline) { Set-Disk $dstDisk -IsOffline $false }
if ($d.IsReadOnly) { Set-Disk $dstDisk -IsReadOnly $false }
Start-Sleep 3
Set-Letters $dstDisk
Get-Partition -DiskNumber $dstDisk | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -Auto
$after = Get-ChildItem R:\, S:\ -Recurse -File -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -notmatch 'System Volume Information' } |
    ForEach-Object { [pscustomobject]@{ Path = $_.FullName.Substring(3); Hash = (Get-FileHash $_.FullName).Hash } }
foreach ($l in 'R', 'S') { chkdsk "${l}:" | Select-String 'found no problems|問題は見つかりませんでした|errors found|エラーが見つかり' }
$diff = Compare-Object $before $after -Property Path, Hash
if ($diff) { $diff; throw "MISMATCH" }
Write-Host "PASS: $($after.Count) files identical on the clone"
