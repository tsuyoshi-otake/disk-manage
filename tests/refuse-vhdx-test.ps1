# What partmove and ssdclone must refuse, on small throwaway VHDXs: an MBR disk (both tools), a
# clone between 512-byte-sector and 4Kn disks (both directions), and a dynamic disk (both tools,
# as source and as clone target; skipped if this Windows edition cannot create dynamic disks).
# Every refused command runs with --apply, and the disks must be unchanged afterwards.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\refuse-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$pm = Join-Path $root 'target\release\partmove.exe'
$sc = Join-Path $root 'target\release\ssdclone.exe'
$jnl = Join-Path $Dir 'refuse.journal'
New-Item -ItemType Directory -Force $Dir | Out-Null
$attached = [Collections.Generic.List[string]]::new()

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}

# A new VHDX attached and set up by the diskpart lines in $init; returns its disk number, after
# checking that the number really is that file.
function New-TestDisk([string]$name, [int]$sectorSize, [string]$init = '') {
    $vhd = Join-Path $Dir $name
    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" | Out-Null; Remove-Item $vhd }
    & "$PSScriptRoot\new-vhdx.ps1" -Path $vhd -SizeMB 512 -SectorSize $sectorSize
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk`n$init" | Out-Null
    $attached.Add($vhd)
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd -or $d.LogicalSectorSize -ne $sectorSize) {
        throw "disk $($d.Number) is not the $sectorSize-byte-sector $vhd"
    }
    Write-Host "disk $($d.Number) = ${name}: $($d.PartitionStyle), $($d.LogicalSectorSize)-byte sectors"
    $d.Number
}

function Get-State([int]$n) {
    $p = Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Sort-Object Offset |
        ForEach-Object { "$($_.Offset)+$($_.Size):$($_.GptType)$($_.MbrType)" }
    "$((Get-Disk $n).PartitionStyle) $($p -join ' ')"
}

# Run a tool with --apply; it must fail with $pattern and leave the disks as they were.
function Assert-Refused([string]$pattern, [int[]]$disks, [string]$exe, [string[]]$arguments) {
    $before = $disks | ForEach-Object { Get-State $_ }
    $out = & $exe @arguments 2>&1 | ForEach-Object { "$_" }
    $rc = $LASTEXITCODE
    Write-Host "$(Split-Path -Leaf $exe) $arguments -> exit $rc"
    $out | ForEach-Object { Write-Host "    $_" }
    if ($rc -eq 0) { throw "accepted: $exe $arguments" }
    if (-not ($out -match $pattern)) { throw "failed without '$pattern'" }
    $after = $disks | ForEach-Object { Get-State $_ }
    if ("$before" -ne "$after") { throw "disk changed: $before -> $after" }
    if (Test-Path $jnl) { throw "a journal was written" }
}

try {
    Remove-Item -ErrorAction SilentlyContinue $jnl
    $ntfs = "create partition primary size=200`nformat fs=ntfs quick label=REFUSE"
    $blank512 = New-TestDisk 'refuse-blank512.vhdx' 512
    $blank4k = New-TestDisk 'refuse-blank4k.vhdx' 4096

    Write-Host '--- MBR'
    $mbr = New-TestDisk 'refuse-mbr.vhdx' 512 "convert mbr`n$ntfs"
    $mbrMsg = 'MBR disks are not supported'
    Assert-Refused $mbrMsg $mbr $pm 'list', $mbr
    Assert-Refused $mbrMsg $mbr $pm 'move', $mbr, 1, '--by', '100M', '--journal', $jnl, '--apply', '--yes'
    Assert-Refused $mbrMsg $mbr, $blank512 $sc 'clone', $mbr, $blank512, '--apply', '--yes'

    Write-Host '--- logical sector sizes 512 <-> 4096'
    $gpt512 = New-TestDisk 'refuse-gpt512.vhdx' 512 "convert gpt`n$ntfs"
    $gpt4k = New-TestDisk 'refuse-gpt4k.vhdx' 4096 "convert gpt`n$ntfs"
    Assert-Refused 'sector sizes differ \(source 512, target 4096\)' $gpt512, $blank4k $sc 'clone', $gpt512, $blank4k, '--apply', '--yes'
    Assert-Refused 'sector sizes differ \(source 4096, target 512\)' $gpt4k, $blank512 $sc 'clone', $gpt4k, $blank512, '--apply', '--yes'

    Write-Host '--- dynamic disk'
    $dyn = New-TestDisk 'refuse-dyn.vhdx' 512 'convert gpt'
    $out = Invoke-DP "select disk $dyn`nconvert dynamic" -NoThrow
    if ($LASTEXITCODE -ne 0) {
        $out | Select-String -Pattern '\S' | Select-Object -Last 3 | ForEach-Object { Write-Host "    $_" }
        Write-Host 'SKIP: this Windows cannot convert a disk to dynamic'
    } else {
        Get-Partition -DiskNumber $dyn | Format-Table PartitionNumber, Offset, Size, GptType -AutoSize | Out-Host
        $dynMsg = 'dynamic disks are not supported'
        # no volumes yet, so only the dynamic-disk check stands between ssdclone and this target
        Assert-Refused "target disk $dyn is a dynamic disk" $gpt512, $dyn $sc 'clone', $gpt512, $dyn, '--apply', '--yes'
        Invoke-DP "select disk $dyn`ncreate volume simple size=100`nformat fs=ntfs quick label=DYN" | Out-Null
        $ldm = (Get-Partition -DiskNumber $dyn | Where-Object GptType -eq '{af9b60a0-1431-4f62-bc68-3311714a69ad}' | Select-Object -First 1).PartitionNumber
        Assert-Refused $dynMsg $dyn $pm 'list', $dyn
        Assert-Refused $dynMsg $dyn $pm 'move', $dyn, $ldm, '--by', '100M', '--journal', $jnl, '--apply', '--yes'
        Assert-Refused $dynMsg $dyn, $blank512 $sc 'clone', $dyn, $blank512, '--apply', '--yes'
        # back to basic before detaching, so no dynamic disk group is left behind
        $d = Get-Disk $dyn
        if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne (Join-Path $Dir 'refuse-dyn.vhdx')) { throw "disk $dyn moved" }
        Invoke-DP "select disk $dyn`nclean" | Out-Null
    }
    Write-Host 'PASS: everything refused, disks unchanged'
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
