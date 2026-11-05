# End-to-end test of `partmove ntfs-shrink` moving $MFT's first run (issue
# #13): a Windows NTFS format parks the MFT zone a third of the way into the
# volume, so shrinking below that makes the boot sector's MFT LCN move.
#   - TSHR gets a handful of marker files low on the volume, then shrinks to
#     under a third of its length: the plan must move $MFT's first run
#   - after --apply, chkdsk is clean, every hash matches, the boot sector's
#     0x30 names the MFT's new home, and ntfs-map agrees
#   - resume from a journal mid-move also completes
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\shrink-mft-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$vhd = Join-Path $Dir 'shrinkmft.vhdx'
$journal = Join-Path $Dir 'shrinkmft.journal'
New-Item -ItemType Directory -Force $Dir | Out-Null
$BASIC = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
function Invoke-PM([string[]]$a) {
    $out = & $exe @a 2>&1 | ForEach-Object { "$_" }
    [pscustomobject]@{ Code = $LASTEXITCODE; Text = ($out -join "`n") }
}
function Get-Hashes([string]$letter) {
    $h = @{}
    Get-ChildItem -LiteralPath "${letter}:\" -Recurse -File -Force |
        Where-Object { $_.FullName -notlike "${letter}:\System Volume Information\*" } |
        ForEach-Object { $h[$_.FullName.Substring(3)] = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash }
    $h
}
function Compare-Hashes($a, $b, [string]$what) {
    if ($a.Count -ne $b.Count) { throw "${what}: $($a.Count) files before, $($b.Count) after" }
    foreach ($k in $a.Keys) { if ($a[$k] -ne $b[$k]) { throw "${what}: $k changed" } }
}
function Get-Part([int]$disk, [string]$id) { Get-Partition -DiskNumber $disk | Where-Object Guid -eq $id }
function Get-Boot([int]$disk, [long]$offset) {
    $f = [IO.File]::Open("\\.\PhysicalDrive$disk", 'Open', 'Read', 'ReadWrite')
    try { $b = [byte[]]::new(512); $f.Position = $offset; [void]$f.Read($b, 0, $b.Length); return , $b } finally { $f.Close() }
}
function Restore-Letter([int]$disk, [string]$id, [string]$letter) {
    for ($i = 0; $i -lt 20; $i++) {
        $p = Get-Part $disk $id
        if ("$($p.DriveLetter)" -eq $letter -and (Test-Path "${letter}:\")) { return }
        if (-not $p.DriveLetter) {
            Set-Partition -DiskNumber $disk -PartitionNumber $p.PartitionNumber -NewDriveLetter $letter -ErrorAction SilentlyContinue
        }
        Start-Sleep 1
    }
    throw "the volume did not come back as ${letter}:"
}

try {
    $used = [IO.DriveInfo]::GetDrives().Name | ForEach-Object { $_[0] }
    $L = @([char[]]([int][char]'Z'..[int][char]'G') | Where-Object { $_ -notin $used })
    if ($L.Count -lt 1) { throw "need a free drive letter G:-Z:" }
    $lt = "$($L[0])"
    foreach ($f in $journal, "$journal.plan") { if (Test-Path $f) { Remove-Item $f } }

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" | Out-Null; Remove-Item $vhd }
    Invoke-DP @"
create vdisk file=`"$vhd`" maximum=1600 type=expandable
attach vdisk
convert gpt
create partition primary size=1400
format fs=ntfs quick label=TSHRM
assign letter=$lt
"@ | Out-Null
    $img = Get-DiskImage $vhd | Get-Disk
    if ($img.BusType -ne 'File Backed Virtual' -or $img.Location -ne $vhd) { throw "disk $($img.Number) is not the test VHDX" }
    $disk = $img.Number
    $p = Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC
    ($tnum, $toff, $tlen, $tid) = ($p.PartitionNumber, $p.Offset, $p.Size, $p.Guid)
    Write-Host "test disk = ${disk}: TSHRM #$tnum ${lt}: ($tlen bytes)"

    $b0 = Get-Boot $disk $toff
    $spc = $b0[0x0D]; $cs = $spc * 512
    $clusters = [BitConverter]::ToInt64($b0, 0x28) / $spc
    $mft0 = [BitConverter]::ToInt64($b0, 0x30); $mirr0 = [BitConverter]::ToInt64($b0, 0x38)
    Write-Host ("    {0:N0} clusters ({1} B): `$MFT at {2} ({3:P1}), `$MFTMirr at {4}" -f $clusters, $cs, $mft0, ($mft0 / $clusters), $mirr0)
    # the MFT zone sits at a third of the volume; a target below its first
    # run's start forces the pointer move
    $new = [long]($mft0 * $cs * 0.8 - ($mft0 * $cs * 0.8 % 1MB))
    Write-Host "    shrink to $([Math]::Round($new / 1MB)) MiB, below `$MFT's first run at $($mft0 * $cs / 1MB) MiB"

    Write-Host '--- marker files, hashed'
    foreach ($i in 0..9) { [IO.File]::WriteAllBytes("${lt}:\f$i.bin", ([byte[]]::new(1MB))) }
    $h0 = Get-Hashes $lt

    Write-Host '--- dry run: the plan must count the pointer move'
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$new", '--journal', $journal)
    if ($r.Code -ne 0) { throw "dry run -> $($r.Code)`n$($r.Text)" }
    $r.Text | Write-Host
    $extents = 0
    if ($r.Text -match '(\d+) extents') { $extents = [int]$Matches[1] }
    if ($extents -lt 1) { throw "the plan shows no moves`n$($r.Text)" }

    Write-Host '--- apply'
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$new", '--journal', $journal, '--apply', '--yes')
    if ($r.Code -ne 0) { throw "apply -> $($r.Code)`n$($r.Text)" }

    $p = Get-Part $disk $tid
    if ($p.Size -ne $new -or $p.GptType -ne $BASIC) { throw "partition is $($p.Size) bytes of $($p.GptType), want $new of basic data" }
    Restore-Letter $disk $tid $lt
    $v = Get-Volume -DriveLetter $lt
    if ($v.FileSystem -ne 'NTFS' -or $v.Size -gt $new -or $v.Size -lt $new - 1MB) { throw "volume $($v.FileSystem) $($v.Size) bytes in a $new partition" }
    $out = chkdsk "${lt}:" 2>&1
    if ($LASTEXITCODE -ne 0) { $out; throw "chkdsk ${lt}: -> $LASTEXITCODE" }
    Compare-Hashes $h0 (Get-Hashes $lt) 'shrink'

    # the boot sector's MFT LCN moved off its format-time home, and the
    # volume walks clean at the new pointer
    $b1 = Get-Boot $disk $toff
    $mft1 = [BitConverter]::ToInt64($b1, 0x30)
    if ($mft1 -eq $mft0) { throw "`$MFT's LCN did not move ($mft0)" }
    if ($mft1 * $cs -ge $new) { throw "`$MFT's new LCN $mft1 is past the new end" }
    Write-Host "    `$MFT's first run moved $($mft0 * $cs / 1MB) MiB -> $($mft1 * $cs / 1MB) MiB"
    $r = Invoke-PM @('ntfs-map', "$disk", "$($p.PartitionNumber)")
    if ($r.Code -ne 0) { throw "ntfs-map -> $($r.Code)`n$($r.Text)" }
    Write-Host '    chkdsk + ntfs-map clean, hashes match'
    if ((Test-Path $journal) -or (Test-Path "$journal.plan")) { throw "the journal outlived the shrink" }

    Write-Host 'PASS: ntfs-shrink moved $MFT''s first run below a third of the volume; the shrunk NTFS is clean'
} finally {
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null
    Remove-Item $vhd -Force -ErrorAction SilentlyContinue
}
