# End-to-end test of `partmove backup` / `restore` / `image-info` (issue #85,
# stage 1) on throwaway VHDXs: SRC (NTFS, files + hashes + ADS + junction +
# Japanese names + label) on one VHDX and TGT + free space on another.
#   - refusals: missing --to/--part/--new, no such partition, output file on
#     the source partition itself, --apply without --yes under --json, a
#     corrupt/truncated image (restore writes nothing), --size below the
#     image, a non-image file to image-info;
#   - the dry run writes nothing (no image file, no partition);
#   - `backup --to img` (uncompressed AND --compress): used clusters only,
#     .tmp + verify + durable rename, image-info --verify passes;
#   - `restore --new` on the second VHDX: new partition in free space, GPT
#     entry published only after the data verifies; hashes + chkdsk match;
#   - `restore --part` overwriting TGT: delete/format-style protections, the
#     volume is dismounted, hashes + chkdsk match, the GPT entry is unchanged,
#     a bigger partition gets the NTFS extended;
#   - live C: gets a VSS dry run only — `backup --apply` is NEVER run on disk 0.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\backup-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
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
function PM-Refuse { & $exe @args 2>$null | Out-Null; if ($LASTEXITCODE -eq 0) { throw "partmove $args -> 0, expected a refusal" } }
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
function Write-Files([string]$dir, [int]$count, [int]$size) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    0..($count - 1) | ForEach-Object { $b = New-Object byte[] ($size + $_ * 4099); $rng.GetBytes($b); [IO.File]::WriteAllBytes("$dir\f$_.bin", $b) }
}
function Get-Hashes([string]$dir) {
    $h = @{}
    # VSS may create a protected System Volume Information between passes.
    # Exclude it before descent, but still surface errors on user files.
    Get-ChildItem -LiteralPath $dir -Force -Attributes !ReparsePoint |
        Where-Object { $_.Name -notin 'System Volume Information', '$RECYCLE.BIN' } |
        ForEach-Object {
            if ($_.PSIsContainer) {
                Get-ChildItem -LiteralPath $_.FullName -Recurse -File -Force -Attributes !ReparsePoint
            } else { $_ }
        } | ForEach-Object {
        $rel = $_.FullName.Substring($dir.Length)
        # System Volume Information / recycle bins are per-volume and unreadable
        if ($rel -notmatch '^(System Volume Information|\$RECYCLE\.BIN)[\\/]') {
            $p = if ($_.FullName -like '\\?\*') { $_.FullName } else { '\\?\' + $_.FullName }
            $h[$rel] = (Get-FileHash -LiteralPath $p).Hash
        }
    }
    $h
}
function Assert-Hashes([hashtable]$want, [string]$dir) {
    $got = Get-Hashes $dir
    if ($got.Count -ne $want.Count) { throw "$dir has $($got.Count) files, expected $($want.Count): $($got.Keys -join ',')" }
    foreach ($k in $want.Keys) {
        if ($got[$k] -ne $want[$k]) { throw "hash mismatch on $dir$k" }
    }
}
function Assert-Chkdsk([char]$l) {
    $out = chkdsk "${l}:" 2>&1
    if ($LASTEXITCODE -ne 0) { $out; throw "chkdsk ${l}: -> $LASTEXITCODE" }
}
# the drive letter the partition at `start` on `disk` currently has (waits for
# the mount manager a little; '' when it stays unmounted)
function Get-PartLetter([int]$disk, [uint64]$start) {
    foreach ($i in 1..30) {
        $p = Get-Partition -DiskNumber $disk | Where-Object { $_.Offset -eq $start }
        if ($p -and $p.DriveLetter) { return [string]$p.DriveLetter }
        Start-Sleep -Milliseconds 400
    }
    ''
}

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 3)
    if ($letters.Count -ne 3) { throw "need three free drive letters" }
    $ls, $lt, $ln = $letters[0], $letters[1], $letters[2]
    # SRC: 1500 MB NTFS with files. DST: 1600 MB TGT partition + free tail.
    $init = @"
convert gpt
create partition primary size=1500
format fs=ntfs quick label=SRC
assign letter=$ls
"@
    $src = New-TestDisk 'backup-src.vhdx' 2048 $init
    $init = @"
convert gpt
create partition primary size=1600
format fs=ntfs quick label=TGT
assign letter=$lt
"@
    $dst = New-TestDisk 'backup-dst.vhdx' 4096 $init
    $psrc = @(Get-Partition -DiskNumber $src | Where-Object GptType -eq $BASIC)[0]
    $ptgt = @(Get-Partition -DiskNumber $dst | Where-Object GptType -eq $BASIC)[0]
    $pnum_s, $pnum_t = $psrc.PartitionNumber, $ptgt.PartitionNumber
    $tgt_entry = $ptgt.Guid

    Write-Host "--- files on ${ls}: (imaged)"
    Write-Files "${ls}:\data" 4 (1MB)
    Write-Files "${ls}:\データ\sub" 2 (1MB)
    'alternate data' | Set-Content -LiteralPath "${ls}:\data\f0.bin" -Stream note
    New-Item -ItemType Junction -Path "${ls}:\junc" -Target "${ls}:\data" | Out-Null
    Write-Files "${lt}:\tkeep" 1 (2MB)
    $hSrc = Get-Hashes "${ls}:\"
    $imgRaw = Join-Path $Dir 'src-raw.pmimg'
    $imgZ = Join-Path $Dir 'src-z.pmimg'
    Remove-Item -ErrorAction SilentlyContinue $imgRaw, "$imgRaw.tmp", $imgZ, "$imgZ.tmp"

    Write-Host '--- bad arguments and targets are refused before anything runs'
    PM-Refuse backup $src $pnum_s                                   # no --to
    PM-Refuse backup $src 99 --to $imgRaw                            # no such partition
    PM-Refuse backup $src $pnum_s --to "${ls}:\x.pmimg"              # output on the source partition
    PM-Refuse backup $src $pnum_s --to $imgRaw --apply --json        # --yes required
    PM-Refuse restore $imgRaw $dst                                 # neither --part nor --new
    PM-Refuse restore $imgRaw $dst --part 99                       # no such partition
    PM-Refuse image-info $imgRaw                                   # missing file / not an image

    Write-Host '--- dry runs write nothing'
    $jev = & $exe backup $src $pnum_s --to $imgRaw --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "backup dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'backup' -or $plan.partition -ne $pnum_s -or $plan.file -ne $imgRaw) { throw "plan: $($plan | ConvertTo-Json -Compress)" }
    if ($plan.method -notmatch 'VSS|bitmap|raw') { throw "method: $($plan.method)" }
    if (@($plan.checks | Where-Object status -eq 'fail').Count -ne 0) { throw "plan checks fail: $($plan.checks | ConvertTo-Json -Compress -Depth 5)" }
    if ($jev[-1].event -ne 'dry_run') { throw "the dry run went past the plan: $($jev.event -join ',')" }
    if ((Test-Path $imgRaw) -or (Test-Path "$imgRaw.tmp")) { throw "the dry run created the image" }
    PM-Refuse restore $imgRaw $dst --new                           # image still does not exist

    Write-Host '--- backup: uncompressed, then --compress'
    PM backup $src $pnum_s --to $imgRaw --apply --yes --log (Join-Path $Dir 'backup.log')
    if (-not (Test-Path $imgRaw)) { throw "no image written to $imgRaw" }
    if (Test-Path "$imgRaw.tmp") { throw "the .tmp was not renamed" }
    PM backup $src $pnum_s --to $imgZ --compress --apply --yes
    if (-not (Test-Path $imgZ)) { throw "no compressed image written to $imgZ" }
    if (Test-Path "$imgZ.tmp") { throw "the compressed .tmp was not renamed" }
    $lenR = (Get-Item $imgRaw).Length; $lenZ = (Get-Item $imgZ).Length
    Write-Host "  image sizes: raw $lenR, deflate $lenZ"
    if ($lenZ -ge $lenR) { throw "compressed image ($lenZ) is not smaller than raw ($lenR)" }

    Write-Host '--- image-info: header + --verify'
    $info = & $exe image-info $imgRaw --json | Parse-JsonLines
    if ($info.part_length -ne $psrc.Size) { throw "part_length $($info.part_length) != $($psrc.Size)" }
    if ($info.part_guid -ne $psrc.Guid.Trim('{}')) { throw "part_guid $($info.part_guid) != $($psrc.Guid)" }
    if ($info.compressed) { throw "raw image marked compressed" }
    PM image-info $imgRaw --verify | Out-Null
    PM image-info $imgZ --verify | Out-Null
    $infoz = & $exe image-info $imgZ --json | Parse-JsonLines
    if (-not $infoz.compressed) { throw "compressed image not marked compressed" }
    PM-Refuse restore $imgRaw $dst --new --size 100000              # smaller than the image
    PM-Refuse restore $imgRaw $dst --part $pnum_s --keep-guids     # --keep-guids is --new only

    Write-Host '--- a corrupt image refuses the restore before writing anything'
    $imgBad = Join-Path $Dir 'src-bad.pmimg'
    Copy-Item $imgRaw $imgBad
    $nParts0 = @(Get-Partition -DiskNumber $dst).Count
    $f = [IO.File]::Open($imgBad, 'Open', 'ReadWrite', 'None')
    try { $f.Position = [int]($f.Length / 2); $b = $f.ReadByte(); $f.Position--; $f.WriteByte(($b -bxor 0x5A) -band 0xFF) } finally { $f.Close() }
    PM-Refuse image-info $imgBad --verify
    PM-Refuse restore $imgBad $dst --new --apply --yes
    if (@(Get-Partition -DiskNumber $dst).Count -ne $nParts0) { throw "a corrupt image still wrote a partition" }
    Remove-Item $imgBad
    # a truncated image fails the same way
    $imgBad = Join-Path $Dir 'src-trunc.pmimg'
    Copy-Item $imgRaw $imgBad
    $f = [IO.File]::Open($imgBad, 'Open', 'ReadWrite', 'None')
    try { $f.SetLength($f.Length - 100) } finally { $f.Close() }
    PM-Refuse image-info $imgBad --verify
    PM-Refuse restore $imgBad $dst --new --apply --yes
    Remove-Item $imgBad

    Write-Host '--- restore --new: a fresh partition in the dst disk free space'
    $jev = & $exe restore $imgRaw $dst --new --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "restore --new dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'restore' -or $plan.mode -ne 'new' -or -not $plan.part_id) { throw "restore plan: $($plan | ConvertTo-Json -Compress)" }
    if ($jev[-1].event -ne 'dry_run') { throw "the dry run went past the plan" }
    if (@(Get-Partition -DiskNumber $dst).Count -ne $nParts0) { throw "the dry run created a partition" }
    $startNew = [uint64]$plan.start
    PM restore $imgRaw $dst --new --apply --yes --log (Join-Path $Dir 'restore-new.log')
    $pn = @(Get-Partition -DiskNumber $dst | Where-Object { $_.Offset -eq $startNew })
    if (-not $pn) { throw "no partition created at offset $startNew" }
    if ($pn[0].Guid -eq $psrc.Guid) { throw "the restored partition reused the source's GUID" }
    $lNew = Get-PartLetter $dst $startNew
    if (-not $lNew) {
        # no automount letter — assign one deterministically
        PM letter $dst $pn[0].PartitionNumber --set $ln
        $lNew = Get-PartLetter $dst $startNew
    }
    if (-not $lNew) { throw "the restored partition never mounted" }
    Assert-Hashes $hSrc "${lNew}:\"
    Assert-Chkdsk ([char]$lNew[0])

    Write-Host '--- restore --part: overwrite TGT (bigger partition -> NTFS extends)'
    $jev = & $exe restore $imgZ $dst --part $pnum_t --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "restore --part dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'restore' -or $plan.mode -ne 'part' -or $plan.partition -ne $pnum_t) { throw "restore --part plan: $($plan | ConvertTo-Json -Compress)" }
    PM restore $imgZ $dst --part $pnum_t --apply --yes --log (Join-Path $Dir 'restore-part.log')
    $pn2 = @(Get-Partition -DiskNumber $dst | Where-Object PartitionNumber -eq $pnum_t)[0]
    if ($pn2.Guid -ne $tgt_entry) { throw "the GPT entry moved: $tgt_entry -> $($pn2.Guid)" }
    $lTgt = Get-PartLetter $dst $pn2.Offset
    if (-not $lTgt) { PM letter $dst $pnum_t --set $lt; $lTgt = Get-PartLetter $dst $pn2.Offset }
    if (-not $lTgt) { throw "the overwritten partition never remounted" }
    Assert-Hashes $hSrc "${lTgt}:\"
    Assert-Chkdsk ([char]$lTgt[0])
    # NTFS extended to the bigger partition: its size should read back near 1600 MB
    $vol = Get-Partition -DiskNumber $dst -PartitionNumber $pnum_t | Get-Volume
    if ($vol -and $vol.Size -lt 1550MB) { throw "the NTFS did not extend to the bigger partition ($($vol.Size))" }

    Write-Host '--- live disk-0 dry runs only (backup --apply is never run on disk 0)'
    # C: itself: the VSS plan must come out. This dev box lacks the ~270 GB of
    # scratch the C: image would need, so the destination-space refusal is the
    # only acceptable failure — anything else means the plan path is broken.
    $pc = Get-Partition -DiskNumber 0 | Where-Object DriveLetter -eq 'C'
    if (-not $pc) { throw 'no C: partition on disk 0' }
    $jev = & $exe backup 0 $pc.PartitionNumber --to (Join-Path $Dir 'c.pmimg') --json | Parse-JsonLines
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'backup' -or $plan.partition -ne $pc.PartitionNumber) { throw "C: plan: $($plan | ConvertTo-Json -Compress)" }
    if ($plan.method -notmatch 'VSS') { throw "C: must plan through a VSS snapshot: $($plan.method)" }
    if ($LASTEXITCODE -ne 0) {
        $err = $jev | Where-Object event -eq 'error'
        if (-not $err -or $err.message -notmatch 'Destination space') { throw "C: dry run refused for a reason other than scratch space: $($jev[-1] | ConvertTo-Json -Compress)" }
    }
    if (Test-Path (Join-Path $Dir 'c.pmimg')) { throw "the dry run wrote a C: image" }
    # a smaller mounted NTFS on the same disk takes the full VSS dry run to
    # dry_run when the estimate fits the scratch volume
    $pd = Get-Partition -DiskNumber 0 | Where-Object DriveLetter -eq 'D'
    if ($pd) {
        $jev = & $exe backup 0 $pd.PartitionNumber --to (Join-Path $Dir 'd.pmimg') --json | Parse-JsonLines
        $rc = $LASTEXITCODE
        $plan = $jev | Where-Object event -eq 'plan'
        if ($plan.method -notmatch 'VSS') { throw "D: must plan through a VSS snapshot: $($plan.method)" }
        if ($rc -ne 0) {
            # The host's D: can also be larger than the test volume. Only
            # accept that specific refusal, with a valid VSS plan and no writes.
            $failures = @($plan.checks | Where-Object status -eq 'fail')
            if ($jev[-1].event -ne 'error' -or $failures.Count -ne 1 -or $failures[0].id -ne 'space') {
                throw "D: unexpected dry-run failure: $($jev[-1] | ConvertTo-Json -Compress)"
            }
        } elseif ($jev[-1].event -ne 'dry_run') { throw "the D: dry run went past the plan" }
        if (Test-Path (Join-Path $Dir 'd.pmimg')) { throw "the dry run wrote a D: image" }
    }

    Write-Host ''
    Write-Host 'PASS: backup images only used clusters (VSS or raw bitmap), restore verifies then publishes, and every refusal holds'
} finally {
    foreach ($v in $attached) {
        Invoke-DP "select vdisk file=`"$v`"`ndetach vdisk noerr" -NoThrow | Out-Null
    }
}
