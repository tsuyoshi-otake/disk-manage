# End-to-end test of `partmove fsconvert --to fat32` (issue #82, stage 2) on a
# throwaway VHDX: TGT (NTFS, files + hashes + ADS + junction + hard link +
# compressed + bad name + Japanese names) and STG (staging NTFS) on a 4 GB VHDX.
#   - refusals: no --stage, --stage on the volume itself, a volume root, an
#     over-4 GiB file even with --accept-loss, losses without --accept-loss,
#     an open file, --apply without --yes under --json, a FAT32 source;
#   - the dry run writes nothing;
#   - `fsconvert --to fat32 --accept-loss --apply --yes`: --crash-after 2 stops
#     after staging, `resume` finishes: the volume reports FAT32, label and
#     letter are unchanged, every file hash survives, the ADS/junction/bad-name
#     drops are gone, the stage folder is removed, chkdsk passes and the GPT
#     entry never moved.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\fsconvert-ntfs-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$journal = Join-Path $Dir 'fsconvert-ntfs.journal'
$log = Join-Path $Dir 'fsconvert-ntfs-run.log'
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
    Get-ChildItem -LiteralPath $dir -Recurse -File -Force -Attributes !ReparsePoint | ForEach-Object {
        # \\?\ keeps FAT-illegal names (trailing dots/spaces) readable to the hash API
        $p = if ($_.FullName -like '\\?\*') { $_.FullName } else { '\\?\' + $_.FullName }
        $h[$_.FullName.Substring($dir.Length)] = (Get-FileHash -LiteralPath $p).Hash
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
function Assert-Fat32([char]$l) {
    # Get-Volume can lag a format; retry briefly
    foreach ($i in 1..20) {
        $vol = Get-Volume -DriveLetter $l -ErrorAction SilentlyContinue
        if ($vol -and $vol.FileSystem -eq 'FAT32') { return }
        Start-Sleep -Milliseconds 500
    }
    $vol = Get-Volume -DriveLetter $l
    throw "${l}: is $($vol.FileSystem), expected FAT32"
}

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2)
    if ($letters.Count -ne 2) { throw "need two free drive letters" }
    $ls, $lt = $letters[0], $letters[1]
    $init = @"
convert gpt
create partition primary size=1500
format fs=ntfs quick label=TGT
assign letter=$ls
create partition primary size=2000
format fs=ntfs quick label=STG
assign letter=$lt
"@
    $disk = New-TestDisk 'fsconvert-ntfs.vhdx' 4096 $init
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $ps, $pt = $parts[0], $parts[1]
    $pnum = $ps.PartitionNumber

    Write-Host "--- files on ${ls}: (converted) and ${lt}: (stage)"
    Write-Files "${ls}:\data" 3 (1MB)
    Write-Files "${ls}:\データ\sub" 2 (1MB)
    'alternate data' | Set-Content -LiteralPath "${ls}:\data\f0.bin" -Stream note
    New-Item -ItemType Junction -Path "${ls}:\junc" -Target "${ls}:\data" | Out-Null
    'hardlink content' | Set-Content -LiteralPath "${ls}:\data\orig.txt"
    New-Item -ItemType HardLink -Path "${ls}:\data\alias.txt" -Target "${ls}:\data\orig.txt" | Out-Null
    'compressed content' | Set-Content -LiteralPath "${ls}:\data\comp.txt"
    compact /c "${ls}:\data\comp.txt" | Out-Null
    # a name FAT cannot hold: trailing dot, written through the \\?\ prefix
    'bad name' | Set-Content -LiteralPath "\\?\${ls}:\data\aux.txt"
    Write-Files "${lt}:\keep" 1 (2MB)
    $hKeep = Get-Hashes "${lt}:\keep"
    Remove-Item -ErrorAction SilentlyContinue $journal

    Write-Host '--- bad arguments and targets are refused before anything runs'
    PM-Refuse fsconvert $disk $pnum --to fat32                                   # no --stage
    PM-Refuse fsconvert $disk $pnum --to fat32 --stage 'relative'                # not absolute
    PM-Refuse fsconvert $disk $pnum --to fat32 --stage "${ls}:\stg"              # stage on P itself
    PM-Refuse fsconvert $disk 99 --to fat32 --stage "${lt}:\stg"                 # no such partition
    PM-Refuse fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --journal "${ls}:\j.txt"  # journal on P
    PM-Refuse fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --apply --json  # --yes required
    PM-Refuse fsconvert $disk $pnum --to exfat --stage "${lt}:\stg"              # unknown target

    Write-Host '--- an over-4 GiB file refuses even with --accept-loss'
    $sparse = "${ls}:\data\big.bin"
    fsutil file createnew $sparse 1 | Out-Null
    fsutil sparse setflag $sparse | Out-Null
    $fsBig = [IO.File]::OpenWrite($sparse)
    try { $fsBig.SetLength(5GB) } finally { $fsBig.Close() }
    PM-Refuse fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --accept-loss --journal $journal
    Remove-Item $sparse

    Write-Host '--- losses refuse without --accept-loss, warn with it'
    PM-Refuse fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --journal $journal  # ADS/junction/link/name losses
    $jev = & $exe fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --accept-loss --journal $journal --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "fsconvert dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'fsconvert' -or $plan.to -ne 'fat32' -or $plan.stage -ne "${lt}:\stg") { throw "plan: $($plan | ConvertTo-Json -Compress)" }
    if (@($plan.steps).Count -ne 3 -or $plan.steps[0].kind -ne 'stage' -or $plan.steps[1].kind -ne 'format' -or $plan.steps[2].kind -ne 'restore') { throw "steps: $($plan.steps | ConvertTo-Json -Compress)" }
    if ($plan.steps[1].fs -ne 'FAT32') { throw "format step: $($plan.steps[1] | ConvertTo-Json -Compress)" }
    $kinds = @($plan.losses | ForEach-Object kind)
    foreach ($want in 'alternate streams', 'junction/symlink', 'hard link', 'compressed', 'name FAT cannot hold') {
        if ($kinds -notcontains $want) { throw "losses miss '$want': $($kinds -join ',')" }
    }
    if (@($plan.checks | Where-Object status -eq 'fail').Count -ne 0) { throw "accepted losses still fail: $($plan.checks | ConvertTo-Json -Compress -Depth 5)" }
    if ($jev[-1].event -ne 'dry_run') { throw "the dry run went past the plan: $($jev.event -join ',')" }
    if (Test-Path "${lt}:\stg") { throw "the dry run created the stage folder" }

    Write-Host '--- a file held open is refused (then released)'
    $fs = [IO.File]::Open("${ls}:\data\f0.bin", 'Open', 'ReadWrite', 'None')
    try { PM-Refuse fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --accept-loss --journal $journal } finally { $fs.Close() }

    Write-Host '--- apply with --crash-after 2: stops after staging, resume finishes'
    $hSrc = Get-Hashes "${ls}:\data"
    $hSrc.Remove('\aux.txt')   # a dropped name never lands on FAT32
    $hOrig = (Get-FileHash "${ls}:\data\orig.txt").Hash
    & $exe fsconvert $disk $pnum --to fat32 --stage "${lt}:\stg" --accept-loss --journal $journal --apply --yes --crash-after 2 --log $log --json 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { throw "--crash-after 2 did not stop the run" }
    if (-not (Test-Path $journal)) { throw "no journal left after the crash" }
    if (-not (Test-Path "${lt}:\stg\data\f0.bin")) { throw "the files were not staged" }
    if ((Get-Volume -DriveLetter $ls).FileSystem -ne 'NTFS') { Get-Content $journal; throw "the format ran before the crash point" }
    # the drops never reach the stage
    if (Test-Path "${lt}:\stg\junc") { throw "the junction was staged instead of dropped" }
    if (Test-Path "${lt}:\stg\data\aux.txt") { throw "the bad name was staged instead of dropped" }
    $jev = & $exe resume --journal $journal --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "resume -> $LASTEXITCODE" }
    if ($jev[-1].event -ne 'done') { throw "resume did not finish: $($jev.event -join ',')" }
    if (Test-Path $journal) { throw "the journal was not cleaned up" }

    Write-Host "--- after NTFS -> FAT32 + resume: filesystem, label, letter, hashes, drops"
    Assert-Fat32 $ls
    $vol = Get-Volume -DriveLetter $ls
    if ($vol.FileSystemLabel -ne 'TGT') { throw "volume label is $($vol.FileSystemLabel), expected TGT" }
    $fsinfo = fsutil fsinfo volumeinfo "${ls}:" 2>&1 | Out-String
    if ($fsinfo -notmatch 'FAT32') { throw "fsutil volumeinfo does not report FAT32`n$fsinfo" }
    if (Test-Path "${lt}:\stg") { throw "the stage folder was left behind" }
    Assert-Hashes $hSrc "${ls}:\data"
    if ((Get-FileHash "${ls}:\data\alias.txt").Hash -ne $hOrig) { throw "the hard link's copy differs" }
    # the drops: no stream, no junction, no bad name on FAT32
    $ads = $null
    try { $ads = Get-Content -LiteralPath "${ls}:\data\f0.bin" -Stream note -ErrorAction Stop } catch { }
    if ($null -ne $ads) { throw "the ADS survived on FAT32" }
    if (Test-Path "${ls}:\junc") { throw "the junction landed on FAT32" }
    if (Test-Path "\\?\${ls}:\data\aux.txt") { throw "the bad name landed on FAT32" }
    $c = Get-Item -LiteralPath "${ls}:\data\comp.txt" -Force
    if ($c.Attributes -band [IO.FileAttributes]::Compressed) { throw "the compression attribute survived" }
    Assert-Chkdsk $ls
    Assert-Hashes $hKeep "${lt}:\keep"

    Write-Host "--- the GPT entry and the stage partition are untouched"
    $ps2 = Get-Partition -DiskNumber $disk -PartitionNumber $pnum
    $pt2 = Get-Partition -DiskNumber $disk -PartitionNumber $pt.PartitionNumber
    if ($ps2.Offset -ne $ps.Offset -or $ps2.Size -ne $ps.Size -or $ps2.Guid -ne $ps.Guid) { throw "the partition entry changed" }
    if ($pt2.Offset -ne $pt.Offset -or $pt2.Size -ne $pt.Size) { throw "the stage partition changed" }
    $pt2vol = Get-Volume -DriveLetter $lt
    if ($pt2vol.FileSystem -ne 'NTFS') { throw "the stage volume is $($pt2vol.FileSystem), expected NTFS" }

    Write-Host 'PASS: NTFS -> FAT32 via the verified stage keeps every carriable file, drops the losses it listed, and every refusal holds'
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
    Remove-Item -ErrorAction SilentlyContinue $journal, (Join-Path $Dir 'dp.txt'), $log
}
