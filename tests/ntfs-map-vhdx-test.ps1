# End-to-end test of `partmove ntfs-map` (issue #13 stage B) on a throwaway VHDX:
#   TMAP (NTFS, 1500 MB) and TFAT (FAT32, 300 MB) on a 2 GB VHDX.
#   - TMAP gets the shapes the walk has to follow: a folder of ~1500 files
#     (a non-resident $INDEX_ALLOCATION), a file in ~1000 fragments (its runs
#     overflow the base record into extension records via an attribute list),
#     300 hard links to one file ($FILE_NAMEs in extension records), a sparse
#     file, a sparse file of ~1500 islands (its $DATA split over extension
#     records, every segment flagged sparse), a compressed file and a 2 MB
#     alternate data stream;
#   - `ntfs-map` exits 0: no inconsistency, nothing pending, and the clusters
#     it finds data in are exactly the clusters Windows counts as used.
#     It met extension records and sparse runs;
#   - the walk wrote nothing: every hash (and the stream's) still matches and
#     chkdsk is clean;
#   - health: `fsutil dirty set` -> exit 2 until chkdsk /f clears it; a root
#     hiberfil.sys starting with HIBR -> exit 2, deleted -> exit 0;
#   - refusals: FAT32, an open file (the lock is refused, the volume never
#     dismounted: the handle still reads), the running Windows' partition
#     (refused at the plan, nothing locked), --apply, a missing partition.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\ntfs-map-vhdx-test.ps1 [-Dir <scratch dir>] [-SectorSize 4096]
param([string]$Dir = 'X:\disk-manage-testenv', [ValidateSet(512, 4096)] [int]$SectorSize = 512)
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$vhd = Join-Path $Dir 'ntfsmap.vhdx'
New-Item -ItemType Directory -Force $Dir | Out-Null
$BASIC = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
# One ntfs-map run: its exit code and its JSON events.
function Invoke-Map([int]$disk, [int]$part, [string[]]$extra = @()) {
    $lines = & $exe ntfs-map $disk $part --json @extra 2>$null
    $code = $LASTEXITCODE
    $ev = @($lines | Where-Object { $_ } | ForEach-Object { ConvertFrom-Json -InputObject $_ })
    [pscustomobject]@{
        Code  = $code
        Plan  = $ev | Where-Object event -eq 'plan'
        Map   = $ev | Where-Object event -eq 'ntfs_map'
        Error = $ev | Where-Object event -eq 'error'
        Text  = ($lines -join "`n")
    }
}
function Get-Check($r, [string]$id) { @($r.Plan.checks) | Where-Object id -eq $id }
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
# A fresh map that must come back clean, and own exactly the clusters Windows
# counts as used. The count is taken just before the walk: the dismount only
# flushes what the mounted volume already counts, while a remount afterwards
# lets services allocate again (System Volume Information). A volume an earlier
# walk or chkdsk dismounted mounts again on first touch, so touch it and let
# those writes land before counting.
function Assert-Clean([int]$disk, [int]$part, [string]$letter, [string]$what) {
    $null = Get-ChildItem -LiteralPath "${letter}:\" -Force
    Start-Sleep 10
    $free = Get-FreeClusters $letter
    $r = Invoke-Map $disk $part
    if ($r.Code -ne 0) { throw "${what}: ntfs-map -> $($r.Code)`n$($r.Text)" }
    $m = $r.Map
    if (-not $m -or $m.verdict -ne 'clean' -or @($m.problems).Count -or @($m.health).Count) { throw "${what}: $($m | ConvertTo-Json -Compress -Depth 4)" }
    $used = $m.clusters - $free
    if ($used -ne $m.owned) {
        $after = $m.clusters - (Get-FreeClusters $letter)
        throw "${what}: Windows counted $used used clusters before the walk ($after after it), the map owns $($m.owned)"
    }
    $r
}
# The $Bitmap's free count from FSCTL_GET_NTFS_VOLUME_DATA. DriveInfo's free
# space is short by the clusters NTFS holds in reserve, which are free in the
# bitmap; fsutil prints the same number but its labels are localized
function Get-FreeClusters([string]$letter) {
    if (-not ('NtfsVolData' -as [type])) {
        Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NtfsVolData {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateFileW(string n, uint a, uint s, IntPtr sa, uint d, uint f, IntPtr t);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool DeviceIoControl(IntPtr h, uint c, IntPtr i, uint il, byte[] o, uint ol, out uint r, IntPtr ov);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);
    public static long Free(string letter) {
        IntPtr h = CreateFileW(@"\\.\" + letter + ":", 0x80000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero);
        if (h == new IntPtr(-1)) throw new System.ComponentModel.Win32Exception();
        try {
            byte[] b = new byte[96]; uint r;
            // FSCTL_GET_NTFS_VOLUME_DATA: serial, sectors, total clusters, free clusters
            if (!DeviceIoControl(h, 0x00090064, IntPtr.Zero, 0, b, (uint)b.Length, out r, IntPtr.Zero))
                throw new System.ComponentModel.Win32Exception();
            return BitConverter.ToInt64(b, 24);
        } finally { CloseHandle(h); }
    }
}
'@
    }
    [NtfsVolData]::Free($letter)
}

try {
    # the highest free letters, away from the ones Windows hands out on its own;
    # DriveInfo also lists the not-ready drives Test-Path would call free
    $used = [IO.DriveInfo]::GetDrives().Name | ForEach-Object { $_[0] }
    $L = @([char[]]([int][char]'Z'..[int][char]'G') | Where-Object { $_ -notin $used })
    if ($L.Count -lt 2) { throw "need two free drive letters G:-Z:" }
    $lt, $lf = $L[0], $L[1]

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" | Out-Null; Remove-Item $vhd }
    # diskpart cannot set the sector size, so 4Kn goes through virtdisk.dll
    $create = "create vdisk file=`"$vhd`" maximum=2048 type=expandable"
    if ($SectorSize -ne 512) {
        & "$PSScriptRoot\new-vhdx.ps1" -Path $vhd -SizeMB 2048 -SectorSize $SectorSize
        $create = "select vdisk file=`"$vhd`""
    }
    Invoke-DP @"
$create
attach vdisk
convert gpt
create partition primary size=1500
format fs=ntfs quick label=TMAP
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
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $tnum, $fnum = $parts[0].PartitionNumber, $parts[1].PartitionNumber
    Write-Host "test disk = $disk ($SectorSize-byte sectors): TMAP #$tnum ${lt}:, TFAT #$fnum ${lf}:"

    Write-Host '--- fill TMAP with 512 KiB files, free every other one, write one file into the holes'
    $fill = "${lt}:\fill"
    New-Item -ItemType Directory $fill | Out-Null
    $buf = [byte[]]::new(512KB)
    [Random]::new(13).NextBytes($buf)
    $drive = [IO.DriveInfo]::new("$lt")
    $n = 0
    try {
        while ($drive.AvailableFreeSpace -gt 16MB) { [IO.File]::WriteAllBytes("$fill\f$n.bin", $buf); $n++ }
    } catch [IO.IOException] { Write-Host "    the volume filled up at file $n" }
    for ($i = 0; $i -lt $n; $i += 2) { Remove-Item -LiteralPath "$fill\f$i.bin" }
    $frag = "${lt}:\fragmented.bin"
    $big = [byte[]]::new([int]([Math]::Floor($drive.AvailableFreeSpace * 0.7 / 1MB) * 1MB))
    [Random]::new(17).NextBytes($big)
    [IO.File]::WriteAllBytes($frag, $big)
    $big = $null
    $nfrag = @(fsutil file queryextents $frag).Count
    Write-Host "    $n files written, $([Math]::Ceiling($n / 2)) freed, fragmented.bin in $nfrag extents"
    if ($nfrag -lt 400) { throw "fragmented.bin has only $nfrag extents; the attribute-list path would go untested" }

    Write-Host '--- hard links, a sparse file, a compressed file, an alternate data stream'
    $hl = "${lt}:\links"
    New-Item -ItemType Directory $hl | Out-Null
    [IO.File]::WriteAllText("$hl\target.txt", 'linked ' * 1000)
    foreach ($i in 1..300) { fsutil hardlink create "$hl\link-$i.txt" "$hl\target.txt" | Out-Null; if ($LASTEXITCODE) { throw "hard link $i failed" } }
    $sp = "${lt}:\sparse.bin"
    [IO.File]::WriteAllBytes($sp, [byte[]]@())
    fsutil sparse setflag $sp | Out-Null
    if ($LASTEXITCODE) { throw "fsutil sparse setflag failed" }
    $fs = [IO.File]::Open($sp, 'Open', 'ReadWrite')
    try { $fs.SetLength(256MB); $fs.Write($buf, 0, $buf.Length); $fs.Position = 200MB; $fs.Write($buf, 0, $buf.Length) } finally { $fs.Close() }
    # ~3000 runs of mapping pairs cannot fit one record: the sparse $DATA is
    # split into extension records, whose segments must carry its sparse flag
    $sps = "${lt}:\sparse-split.bin"
    [IO.File]::WriteAllBytes($sps, [byte[]]@())
    fsutil sparse setflag $sps | Out-Null
    if ($LASTEXITCODE) { throw "fsutil sparse setflag failed" }
    $fs = [IO.File]::Open($sps, 'Open', 'ReadWrite')
    try { $fs.SetLength(1500MB); foreach ($i in 0..1499) { $fs.Position = $i * 1MB; $fs.Write($buf, 0, 4096) }; $fs.Flush($true) } finally { $fs.Close() }
    # (queryextents shows the cached writes as one hole until the lazy writer
    # allocates them; queryrange counts the data ranges)
    $nsps = @(fsutil sparse queryrange $sps).Count
    if ($nsps -lt 1000) { throw "sparse-split.bin has only $nsps data ranges; its attribute would not be split" }
    $cz = "${lt}:\compressed.txt"
    [IO.File]::WriteAllText($cz, (('compressible line ' * 16) + "`n") * 40000)
    compact /c /q $cz | Out-Null
    if ($LASTEXITCODE) { throw "compact failed" }
    # 64 KiB compression units each half random, half zeros: every unit
    # compresses to a run and a hole, ~2000 runs — a split compressed $DATA
    $czs = "${lt}:\compressed-split.bin"
    $unit = [byte[]]::new(64KB)
    $fs = [IO.File]::Open($czs, 'CreateNew', 'Write')
    try { foreach ($i in 0..999) { [Random]::new($i).NextBytes($unit); [Array]::Clear($unit, 32KB, 32KB); $fs.Write($unit, 0, $unit.Length) } } finally { $fs.Close() }
    compact /c /q $czs | Out-Null
    if ($LASTEXITCODE) { throw "compact of compressed-split.bin failed" }
    Set-Content -LiteralPath "${lt}:\ads.txt" -Value 'main stream'
    Set-Content -LiteralPath "${lt}:\ads.txt" -Stream big -Value ([string]::new([char]'s', 2MB)) -NoNewline
    $h0 = Get-Hashes $lt
    Write-Host "    $($h0.Count) hashes recorded"

    Write-Host '--- ntfs-map on the populated volume: consistent, quiescent, every used cluster accounted for'
    $r = Assert-Clean $disk $tnum $lt 'populated'
    $m = $r.Map
    Write-Host "    $($m.records) records ($($m.extension_records) extension), $($m.segments) segments, $($m.runs) runs ($($m.sparse_runs) sparse), $($m.owned) of $($m.clusters) clusters"
    # after the walk's dismount every write is allocated: 1000+ data extents
    # cannot fit one record (even 4 KiB), so both $DATAs were split and the
    # clean verdict covered their continuation segments' flags
    foreach ($f in $sps, $czs) {
        $ext = @(fsutil file queryextents $f | Where-Object { $_ -match 'LCN: 0x' -and $_ -notmatch 'LCN: 0xffffffffffffffff' }).Count
        Write-Host "    $(Split-Path -Leaf $f): $ext data extents"
        if ($ext -lt 1000) { throw "$f has only $ext data extents: its `$DATA need not be split" }
    }
    if ($m.extension_records -lt 2) { throw "only $($m.extension_records) extension records: the fragmented file and the hard links should need some" }
    if ($m.sparse_runs -lt 2) { throw "only $($m.sparse_runs) sparse runs: the sparse and compressed files should have some" }
    if ($m.volume.major -ne 3 -or $m.volume.minor -ne 1 -or $null -ne $m.hiberfil) { throw "volume $($m.volume | ConvertTo-Json -Compress), hiberfil '$($m.hiberfil)'" }
    if ($r.Plan.op -ne 'ntfs-map' -or $r.Plan.apply -or @($r.Plan.checks | Where-Object status -ne 'ok').Count) { throw "plan: $($r.Plan | ConvertTo-Json -Compress -Depth 5)" }

    Write-Host '--- the walk changed no file: hashes and chkdsk'
    Compare-Hashes $h0 (Get-Hashes $lt) 'after ntfs-map'
    $out = chkdsk "${lt}:" 2>&1
    if ($LASTEXITCODE -ne 0) { $out; throw "chkdsk ${lt}: after ntfs-map -> $LASTEXITCODE" }

    Write-Host '--- text mode prints the same verdict'
    $txt = & $exe ntfs-map $disk $tnum
    if ($LASTEXITCODE -ne 0 -or -not ($txt -match 'map: consistent') -or -not ($txt -match 'verdict: clean')) { throw "text output:`n$($txt -join "`n")" }

    Write-Host '--- a dirty volume: exit 2 (pending work) until chkdsk /f clears it'
    fsutil dirty set "${lt}:" | Out-Null
    if ($LASTEXITCODE) { throw "fsutil dirty set failed" }
    $r = Invoke-Map $disk $tnum
    if ($r.Code -ne 2 -or $r.Map.verdict -ne 'not_quiescent' -or -not (@($r.Map.health) -match 'pending work')) { throw "dirty: $($r.Code) $($r.Map | ConvertTo-Json -Compress -Depth 4)" }
    if (-not ($r.Map.volume.flags -band 1)) { throw "the dirty bit is not in the volume flags: $($r.Map.volume | ConvertTo-Json -Compress)" }
    # 0 no errors, 1 fixed, 2 cleanup done: each clears the dirty bit
    $out = chkdsk "${lt}:" /f /x 2>&1
    if ($LASTEXITCODE -gt 2) { $out; throw "chkdsk /f ${lt}: -> $LASTEXITCODE" }
    Assert-Clean $disk $tnum $lt 'after chkdsk /f' | Out-Null

    Write-Host '--- a hibernation image in \hiberfil.sys: exit 2; deleted: exit 0'
    $hb = [byte[]]::new(64KB)
    [Text.Encoding]::ASCII.GetBytes('HIBR').CopyTo($hb, 0)
    [IO.File]::WriteAllBytes("${lt}:\hiberfil.sys", $hb)
    $r = Invoke-Map $disk $tnum
    if ($r.Code -ne 2 -or $r.Map.hiberfil -ne 'HIBR' -or -not (@($r.Map.health) -match 'hibernation image')) { throw "hiberfil: $($r.Code) $($r.Map | ConvertTo-Json -Compress -Depth 4)" }
    Remove-Item -LiteralPath "${lt}:\hiberfil.sys"
    Assert-Clean $disk $tnum $lt 'hiberfil.sys deleted' | Out-Null

    Write-Host '--- an open file: the lock is refused, and the volume is never dismounted'
    $held = [IO.File]::Open("${lt}:\ads.txt", 'Open', 'Read', 'Read')
    try {
        $r = Invoke-Map $disk $tnum
        if ($r.Code -ne 1 -or $r.Map -or -not ("$($r.Error.message)" -match 'cannot lock')) { throw "open file: $($r.Code)`n$($r.Text)" }
        $held.Position = 0
        if ($held.ReadByte() -ne [byte][char]'m') { throw "the held handle no longer reads its file" }
    } finally { $held.Close() }

    Write-Host '--- refusals: FAT32, --apply, a missing partition, the running Windows partition'
    $r = Invoke-Map $disk $fnum
    if ($r.Code -ne 1 -or $r.Map -or (Get-Check $r 'fs').status -ne 'fail') { throw "FAT32: $($r.Code)`n$($r.Text)" }
    $r = Invoke-Map $disk $tnum @('--apply')
    if ($r.Code -eq 0 -or $r.Map) { throw "--apply was not refused" }
    $r = Invoke-Map $disk 99
    if ($r.Code -eq 0 -or $r.Map) { throw "partition 99 was not refused" }
    # read-only on disk 0: the plan reads the layout and the first sector, and
    # the windows check fails before anything is locked
    $sys = Get-Partition -DriveLetter C
    $r = Invoke-Map $sys.DiskNumber $sys.PartitionNumber
    if ($r.Code -ne 1 -or $r.Map -or (Get-Check $r 'windows').status -ne 'fail') { throw "C: was not refused at the plan: $($r.Code)`n$($r.Text)" }
    if (-not (Test-Path C:\Windows)) { throw "C: is not readable after the refusal" }

    Compare-Hashes $h0 (Get-Hashes $lt) 'at the end'
    Write-Host 'PASS: ntfs-map accounts for every used cluster exactly, reports dirty and hibernated volumes, writes nothing, and refuses what it cannot read'
} finally {
    if (Test-Path $vhd) {
        # take the letters off first: volumes detached with them stayed behind as
        # not-ready drives until a reboot
        $d = Get-DiskImage $vhd -ErrorAction SilentlyContinue | Get-Disk -ErrorAction SilentlyContinue
        if ($d -and $d.BusType -eq 'File Backed Virtual') {
            foreach ($p in @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue)) {
                if ($p.DriveLetter -and "$($p.DriveLetter)" -in @("$lt", "$lf")) {
                    Remove-PartitionAccessPath -DiskNumber $d.Number -PartitionNumber $p.PartitionNumber -AccessPath "$($p.DriveLetter):\" -ErrorAction SilentlyContinue
                }
            }
        }
        Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null
        Remove-Item -ErrorAction SilentlyContinue $vhd
    }
}
