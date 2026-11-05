# End-to-end test of `partmove ntfs-shrink` (issue #13 stage B) on a throwaway
# VHDX: TSHR (NTFS, 1200 MB) and TFAT (FAT32, 300 MB) on a 2 GB VHDX.
#   - TSHR is filled to the end with 512 KiB files, every other one freed, then
#     given a fragmented file, hard links, a sparse file split over extension
#     records, a split compressed file and an alternate data stream: plenty of
#     extents past any new end, records with attribute lists, $LogFile mid-volume;
#   - dry run: the plan prints and nothing is written (no journal, letter still
#     there, hashes unchanged);
#   - refusals: the journal on the volume being shrunk, an open file (the lock
#     is refused, nothing written), FAT32, a size off the cluster size, a size
#     not below the partition, the running Windows' partition (at the plan);
#   - --apply --crash-after 3 -> exit 99 with the partition MOVING and both boot
#     sectors masked; `resume --crash-after 2` -> 99 again; `resume` finishes;
#   - after: the GPT entry is --size long and basic data again, the volume
#     mounts at that size, chkdsk is clean, ntfs-map is clean, every hash matches;
#   - a second shrink straight through, and Windows' own extend grows it back
#     with chkdsk still clean.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\shrink-vhdx-test.ps1 [-Dir <scratch dir>] [-SectorSize 4096]
param([string]$Dir = 'X:\disk-manage-testenv', [ValidateSet(512, 4096)] [int]$SectorSize = 512)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$vhd = Join-Path $Dir 'shrink.vhdx'
$journal = Join-Path $Dir 'shrink.journal'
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
    $s = Get-Content -LiteralPath "${letter}:\ads.txt" -Stream big -AsByteStream -Raw
    $h['ads.txt:big'] = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([byte[]]$s))
    $h
}
function Compare-Hashes($a, $b, [string]$what) {
    if ($a.Count -ne $b.Count) { throw "${what}: $($a.Count) files before, $($b.Count) after" }
    foreach ($k in $a.Keys) { if ($a[$k] -ne $b[$k]) { throw "${what}: $k changed" } }
}
function Get-Part([int]$disk, [string]$id) { Get-Partition -DiskNumber $disk | Where-Object Guid -eq $id }
# The first sector of the partition, read raw: masked or NTFS.
function Get-Oem([int]$disk, [long]$offset) {
    $f = [IO.File]::Open("\\.\PhysicalDrive$disk", 'Open', 'Read', 'ReadWrite')
    try { $b = [byte[]]::new($SectorSize); $f.Position = $offset; [void]$f.Read($b, 0, $b.Length) } finally { $f.Close() }
    [Text.Encoding]::ASCII.GetString($b, 3, 8)
}
# The volume back under its letter (Windows may remount it without one).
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
function Assert-Shrunk([int]$disk, [string]$id, [string]$letter, [long]$size, $h0, [string]$what) {
    $p = Get-Part $disk $id
    if ($p.Size -ne $size -or $p.GptType -ne $BASIC) { throw "${what}: partition is $($p.Size) bytes of $($p.GptType), want $size of basic data" }
    Restore-Letter $disk $id $letter
    $v = Get-Volume -DriveLetter $letter
    if ($v.FileSystem -ne 'NTFS' -or $v.Size -gt $size -or $v.Size -lt $size - 1MB) { throw "${what}: volume $($v.FileSystem) $($v.Size) bytes in a $size partition" }
    # chkdsk first: reading a file whose record is corrupt can hang in the kernel
    $out = chkdsk "${letter}:" 2>&1
    if ($LASTEXITCODE -ne 0) { $out; throw "${what}: chkdsk ${letter}: -> $LASTEXITCODE" }
    Compare-Hashes $h0 (Get-Hashes $letter) $what
    $r = Invoke-PM @('ntfs-map', "$disk", "$($p.PartitionNumber)")
    if ($r.Code -ne 0) { throw "${what}: ntfs-map -> $($r.Code)`n$($r.Text)" }
    Restore-Letter $disk $id $letter
    Write-Host "    ${what}: $([Math]::Round($size / 1MB)) MiB, chkdsk + ntfs-map clean, $($h0.Count) hashes match"
}

try {
    $used = [IO.DriveInfo]::GetDrives().Name | ForEach-Object { $_[0] }
    $L = @([char[]]([int][char]'Z'..[int][char]'G') | Where-Object { $_ -notin $used })
    if ($L.Count -lt 2) { throw "need two free drive letters G:-Z:" }
    $lt, $lf = "$($L[0])", "$($L[1])"
    foreach ($f in $journal, "$journal.plan") { if (Test-Path $f) { Remove-Item $f } }

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" | Out-Null; Remove-Item $vhd }
    $create = "create vdisk file=`"$vhd`" maximum=2048 type=expandable"
    if ($SectorSize -ne 512) {
        & "$PSScriptRoot\new-vhdx.ps1" -Path $vhd -SizeMB 2048 -SectorSize $SectorSize
        $create = "select vdisk file=`"$vhd`""
    }
    Invoke-DP @"
$create
attach vdisk
convert gpt
create partition primary size=1200
format fs=ntfs quick label=TSHR
assign letter=$lt
create partition primary size=300
format fs=fat32 quick label=TFAT
assign letter=$lf
"@ | Out-Null
    $img = Get-DiskImage $vhd | Get-Disk
    if ($img.BusType -ne 'File Backed Virtual' -or $img.Location -ne $vhd) { throw "disk $($img.Number) is not the test VHDX" }
    $disk = $img.Number
    if ($img.LogicalSectorSize -ne $SectorSize) { throw "expected $SectorSize-byte sectors, got $($img.LogicalSectorSize)" }
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions" }
    $tnum, $fnum = $parts[0].PartitionNumber, $parts[1].PartitionNumber
    $tid, $toff, $tlen = $parts[0].Guid, $parts[0].Offset, $parts[0].Size
    Write-Host "test disk = $disk ($SectorSize-byte sectors): TSHR #$tnum ${lt}: ($tlen bytes), TFAT #$fnum ${lf}:"

    # the packed split files first, low on the volume: their extension records are
    # full, and v1 cannot grow a full record (the plan refuses), so no new end may reach them
    $buf = [byte[]]::new(512KB)
    Write-Host '--- hard links, a split sparse file, a split compressed file, an alternate data stream'
    $hl = "${lt}:\links"
    New-Item -ItemType Directory $hl | Out-Null
    [IO.File]::WriteAllText("$hl\target.txt", 'linked ' * 1000)
    foreach ($i in 1..300) { fsutil hardlink create "$hl\link-$i.txt" "$hl\target.txt" | Out-Null; if ($LASTEXITCODE) { throw "hard link $i failed" } }
    $sps = "${lt}:\sparse-split.bin"
    [IO.File]::WriteAllBytes($sps, [byte[]]@())
    fsutil sparse setflag $sps | Out-Null
    if ($LASTEXITCODE) { throw "fsutil sparse setflag failed" }
    $fs = [IO.File]::Open($sps, 'Open', 'ReadWrite')
    try { $fs.SetLength(1500MB); foreach ($i in 0..1499) { $fs.Position = $i * 1MB; $fs.Write($buf, 0, 4096) }; $fs.Flush($true) } finally { $fs.Close() }
    $czs = "${lt}:\compressed-split.bin"
    $unit = [byte[]]::new(64KB)
    $fs = [IO.File]::Open($czs, 'CreateNew', 'Write')
    try { foreach ($i in 0..999) { [Random]::new($i).NextBytes($unit); [Array]::Clear($unit, 32KB, 32KB); $fs.Write($unit, 0, $unit.Length) } } finally { $fs.Close() }
    compact /c /q $czs | Out-Null
    if ($LASTEXITCODE) { throw "compact failed" }
    Set-Content -LiteralPath "${lt}:\ads.txt" -Value 'main stream'
    Set-Content -LiteralPath "${lt}:\ads.txt" -Stream big -Value ([string]::new([char]'s', 2MB)) -NoNewline
    Write-Host '--- fill TSHR to the end with 512 KiB files, free every other one'
    $fill = "${lt}:\fill"
    New-Item -ItemType Directory $fill | Out-Null
    $drive = [IO.DriveInfo]::new($lt)
    $n = 0
    try {
        while ($drive.AvailableFreeSpace -gt 16MB) { [Random]::new($n).NextBytes($buf); [IO.File]::WriteAllBytes("$fill\f$n.bin", $buf); $n++ }
    } catch [IO.IOException] { Write-Host "    the volume filled up at file $n" }
    for ($i = 0; $i -lt $n; $i += 2) { Remove-Item -LiteralPath "$fill\f$i.bin" }
    # and fewer still: two of every three left go, so the shrink has room
    for ($i = 1; $i -lt $n; $i += 2) { if ($i % 3) { Remove-Item -LiteralPath "$fill\f$i.bin" } }
    $frag = "${lt}:\fragmented.bin"
    $big = [byte[]]::new(48MB)
    [Random]::new(17).NextBytes($big)
    [IO.File]::WriteAllBytes($frag, $big)
    $big = $null
    Write-Host "    $n files written, $(@(Get-ChildItem $fill).Count) kept; fragmented.bin in $(@(fsutil file queryextents $frag).Count) extents"

    $h0 = Get-Hashes $lt
    $usedB = $drive.TotalSize - $drive.TotalFreeSpace
    # the new size: what is used plus a margin, 1 MiB aligned
    $new = [long]([Math]::Ceiling(($usedB * 1.25 + 64MB) / 1MB) * 1MB)
    $new2 = [long]([Math]::Ceiling(($usedB * 1.1 + 32MB) / 1MB) * 1MB)
    Write-Host "    $($h0.Count) hashes; $([Math]::Round($usedB / 1MB)) MiB used: shrink to $($new / 1MB) MiB, then $($new2 / 1MB) MiB"

    Write-Host '--- dry run: the plan, nothing written'
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$new", '--journal', $journal)
    if ($r.Code -ne 0 -or $r.Text -notmatch 'dry run' -or $r.Text -notmatch 'plan: .*, (\d+) extents') { throw "dry run -> $($r.Code)`n$($r.Text)" }
    $steps = [int]$Matches[1]
    Write-Host "    $steps extents to move"
    if ($steps -lt 50) { throw "only $steps extents past the new end: the test would move too little" }
    if (Test-Path $journal) { throw "the dry run wrote a journal" }
    Restore-Letter $disk $tid $lt
    Compare-Hashes $h0 (Get-Hashes $lt) 'after the dry run'

    Write-Host '--- refusals'
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$new", '--journal', "${lt}:\j.journal", '--apply', '--yes')
    if ($r.Code -ne 1 -or $r.Text -notmatch 'on the volume being shrunk') { throw "journal on the target: $($r.Code)`n$($r.Text)" }
    $held = [IO.File]::Open("${lt}:\ads.txt", 'Open', 'Read', 'Read')
    try {
        $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$new", '--journal', $journal, '--apply', '--yes')
        if ($r.Code -ne 1 -or $r.Text -notmatch 'cannot lock') { throw "open file: $($r.Code)`n$($r.Text)" }
        $held.Position = 0
        if ($held.ReadByte() -ne [byte][char]'m') { throw "the held handle no longer reads its file" }
    } finally { $held.Close() }
    if (Test-Path $journal) { throw "a refused run wrote a journal" }
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$fnum", '--size', '100M', '--journal', $journal)
    if ($r.Code -ne 1 -or $r.Text -notmatch '\[XX\] Filesystem') { throw "FAT32: $($r.Code)`n$($r.Text)" }
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$($new + 512)", '--journal', $journal)
    if ($r.Code -ne 1 -or $r.Text -notmatch 'multiple of the cluster size') { throw "unaligned size: $($r.Code)`n$($r.Text)" }
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$tlen", '--journal', $journal)
    if ($r.Code -ne 1) { throw "a size not below the partition: $($r.Code)`n$($r.Text)" }
    $sys = Get-Partition -DriveLetter C
    $r = Invoke-PM @('ntfs-shrink', "$($sys.DiskNumber)", "$($sys.PartitionNumber)", '--size', '1G', '--journal', $journal, '--allow-system-disk')
    if ($r.Code -ne 1 -or $r.Text -notmatch '\[XX\] Running Windows') { throw "C: was not refused at the plan: $($r.Code)`n$($r.Text)" }
    if (Test-Path $journal) { throw "a refused run wrote a journal" }
    Restore-Letter $disk $tid $lt
    Compare-Hashes $h0 (Get-Hashes $lt) 'after the refusals'

    Write-Host '--- --apply --crash-after 3: exit 99, MOVING, masked'
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$tnum", '--size', "$new", '--journal', $journal, '--apply', '--yes', '--crash-after', '3')
    if ($r.Code -ne 99) { throw "crash run -> $($r.Code)`n$($r.Text)" }
    $p = Get-Part $disk $tid
    if ($p.GptType -eq $BASIC -or $p.Size -ne $tlen) { throw "after the crash: $($p.GptType) $($p.Size)" }
    $oem = Get-Oem $disk $toff
    if ($oem -eq 'NTFS    ') { throw "after the crash the primary boot sector is unmasked" }
    if (-not (Test-Path $journal) -or -not (Test-Path "$journal.plan")) { throw "the journal or its plan file is missing" }

    Write-Host '--- resume dry run, resume --crash-after 2 (99), resume'
    $r = Invoke-PM @('resume', '--journal', $journal)
    if ($r.Code -ne 0 -or $r.Text -notmatch 'resume: ntfs-shrink .* 3/\d+ extents') { throw "resume dry run -> $($r.Code)`n$($r.Text)" }
    $r = Invoke-PM @('resume', '--journal', $journal, '--apply', '--yes', '--crash-after', '2')
    if ($r.Code -ne 99) { throw "resume crash -> $($r.Code)`n$($r.Text)" }
    $r = Invoke-PM @('resume', '--journal', $journal, '--apply', '--yes')
    if ($r.Code -ne 0) { throw "resume -> $($r.Code)`n$($r.Text)" }
    if ((Test-Path $journal) -or (Test-Path "$journal.plan")) { throw "the journal outlived the shrink" }
    Assert-Shrunk $disk $tid $lt $new $h0 'shrunk after two crashes'

    Write-Host '--- a second shrink straight through'
    $r = Invoke-PM @('ntfs-shrink', "$disk", "$((Get-Part $disk $tid).PartitionNumber)", '--size', "$new2", '--journal', $journal, '--apply', '--yes')
    if ($r.Code -ne 0) { throw "second shrink -> $($r.Code)`n$($r.Text)" }
    Assert-Shrunk $disk $tid $lt $new2 $h0 'shrunk again'

    Write-Host "--- Windows' own extend grows it back"
    $p = Get-Part $disk $tid
    Resize-Partition -DiskNumber $disk -PartitionNumber $p.PartitionNumber -Size $tlen
    Assert-Shrunk $disk $tid $lt $tlen $h0 'extended by Windows'
    Write-Host 'PASS: ntfs-shrink moves every extent past the new end, survives crashes via resume, and leaves a clean NTFS with every file intact'
} finally {
    if (Test-Path $vhd) {
        $d = Get-DiskImage $vhd -ErrorAction SilentlyContinue | Get-Disk -ErrorAction SilentlyContinue
        if ($d -and $d.BusType -eq 'File Backed Virtual') {
            foreach ($p in @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue)) {
                if ($p.DriveLetter -and "$($p.DriveLetter)" -in @($lt, $lf)) {
                    Remove-PartitionAccessPath -DiskNumber $d.Number -PartitionNumber $p.PartitionNumber -AccessPath "$($p.DriveLetter):\" -ErrorAction SilentlyContinue
                }
            }
        }
        Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null
        Remove-Item -ErrorAction SilentlyContinue $vhd
    }
}
