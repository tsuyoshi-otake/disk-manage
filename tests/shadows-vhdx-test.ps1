# End-to-end test of the shrink-blocker diagnosis (issue #13 stage A) on the VSS side:
# a shadow copy on an NTFS VHDX volume is listed by `partmove shadows`, a resize under the
# Windows shrink floor names it in a blocker_shadow row with the shadows_delete action, a
# --delete dry run leaves it, and `shadows --delete --apply` removes exactly that volume's
# shadow copies. The pagefile/hiberfil rows change the host itself and are left to VMware.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\shadows-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
New-Item -ItemType Directory -Force $Dir | Out-Null
$vhd = Join-Path $Dir 'shadows.vhdx'
$BASIC = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp-shadows.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
}
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
function Get-Shadows([string]$dev) {
    # Win32_ShadowCopy.VolumeName is the \\?\Volume{guid}\ path of the shadowed volume
    @(Get-CimInstance Win32_ShadowCopy | Where-Object { $_.VolumeName.TrimEnd('\') -eq $dev })
}
function Get-Row($doc, [string]$dev) { $doc.volumes | Where-Object { $_.volume -eq $dev } }

$shadowIds = @()
try {
    $used = [IO.Directory]::GetLogicalDrives() | ForEach-Object { $_[0] }
    $L = [char[]]([int][char]'M'..[int][char]'Z') | Where-Object { $_ -notin $used } | Select-Object -First 1
    if (-not $L) { throw "no free drive letter" }

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow; Remove-Item $vhd }
    Invoke-DP "create vdisk file=`"$vhd`" maximum=2048 type=expandable`nattach vdisk`nconvert gpt`ncreate partition primary size=1500`nformat fs=ntfs quick label=TSHADOW`nassign letter=$L"
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) { throw "disk $($d.Number) is not the $vhd VHDX" }
    $p = Get-Partition -DiskNumber $d.Number | Where-Object GptType -eq $BASIC
    if (-not $p -or $p.DriveLetter -ne $L) { throw "partition not set up" }
    $dev = (Get-Volume -Partition $p).Path.TrimEnd('\')
    Write-Host "disk $($d.Number), partition #$($p.PartitionNumber) at ${L}: = $dev"

    # 400 MB of data so the shrink floor sits well above the size asked for below
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    0..3 | ForEach-Object { $b = New-Object byte[] 100MB; $rng.GetBytes($b); [IO.File]::WriteAllBytes("${L}:\f$_.bin", $b) }

    Write-Host '--- shadows: nothing yet'
    $doc = & $exe shadows --json | Parse-JsonLines | Select-Object -First 1
    if ($LASTEXITCODE -ne 0) { throw "shadows --json -> $LASTEXITCODE" }
    $row = Get-Row $doc $dev
    if (-not $row -or $row.error -or $row.snapshots -ne 0) { throw "before: $($row | ConvertTo-Json -Compress)" }

    Write-Host "--- create a shadow copy of ${L}: (Win32_ShadowCopy.Create)"
    $r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{ Volume = "${L}:\"; Context = 'ClientAccessible' }
    if ($r.ReturnValue -ne 0) { throw "Win32_ShadowCopy.Create -> $($r.ReturnValue)" }
    $shadowIds += $r.ShadowID
    # churn after the snapshot so the diff area holds data
    $b = New-Object byte[] 50MB; $rng.GetBytes($b); [IO.File]::WriteAllBytes("${L}:\f0.bin", $b)
    if ((Get-Shadows $dev).Count -ne 1) { throw "expected one shadow copy on $dev" }

    Write-Host '--- shadows lists it'
    $doc = & $exe shadows --json | Parse-JsonLines | Select-Object -First 1
    $row = Get-Row $doc $dev
    if (-not $row -or $row.snapshots -ne 1 -or $row.allocated -le 0 -or ($row.letters -notcontains "${L}:")) {
        throw "shadows row: $($row | ConvertTo-Json -Compress)"
    }
    & $exe shadows | Select-String "${L}:"

    Write-Host '--- resize under the shrink floor: blocker_shadow with the delete action'
    $jev = & $exe resize $d.Number $p.PartitionNumber --size 100M --json | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "a shrink to 100 MiB under 400 MB of data was accepted" }
    $plan = $jev | Where-Object event -eq 'plan'
    $shrink = $plan.checks | Where-Object id -eq 'shrink'
    $bs = $plan.checks | Where-Object id -eq 'blocker_shadow'
    if (-not $shrink -or $shrink.status -ne 'fail') { throw "no failing shrink row: $($plan.checks.id -join ',')" }
    if (-not $bs -or $bs.status -ne 'fail' -or $bs.action.kind -ne 'shadows_delete' -or $bs.action.volume -ne $dev) {
        throw "blocker_shadow row: $($bs | ConvertTo-Json -Compress -Depth 5)"
    }
    if ($plan.checks | Where-Object { $_.id -in 'blocker_pagefile', 'blocker_hibernation' -and $_.status -eq 'fail' }) {
        throw "pagefile/hibernation blamed on a data VHDX: $($plan.checks.id -join ',')"
    }
    Write-Host "    $($bs.detail)"

    Write-Host '--- shadows --delete dry run keeps it'
    $doc = & $exe shadows --delete "${L}:" --json | Parse-JsonLines | Select-Object -First 1
    if ($LASTEXITCODE -ne 0 -or $doc.applied -or $doc.deleted -ne 0) { throw "dry run: $($doc | ConvertTo-Json -Compress)" }
    if ((Get-Shadows $dev).Count -ne 1) { throw "the dry run deleted the shadow copy" }

    Write-Host '--- shadows --delete --apply'
    $doc = & $exe shadows --delete "${L}:" --apply --yes --json | Parse-JsonLines | Select-Object -First 1
    if ($LASTEXITCODE -ne 0 -or -not $doc.applied -or $doc.deleted -ne 1) { throw "delete: $($doc | ConvertTo-Json -Compress)" }
    if ((Get-Shadows $dev).Count -ne 0) { throw "the shadow copy survived --apply" }
    $shadowIds = @()

    Write-Host '--- no blocker_shadow row any more'
    $jev = & $exe resize $d.Number $p.PartitionNumber --size 100M --json | Parse-JsonLines
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.checks | Where-Object { $_.id -eq 'blocker_shadow' -and $_.status -eq 'fail' }) { throw "blocker_shadow after the delete" }

    Write-Host '--- refusals'
    $out = & $exe shadows --apply 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -eq 0 -or -not ($out -match 'needs --delete')) { throw "--apply without --delete accepted: $out" }
    $out = & $exe shadows --delete 'not-a-volume' 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -eq 0) { throw "a bad volume name was accepted" }

    Write-Host "PASS: shadow copy listed, named as the shrink blocker, kept by the dry run, deleted by --apply"
} finally {
    # a failed run must not leave its shadow copy behind
    foreach ($id in $shadowIds) { Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $id | Remove-CimInstance -ErrorAction SilentlyContinue }
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow
    Remove-Item -ErrorAction SilentlyContinue $vhd
}
