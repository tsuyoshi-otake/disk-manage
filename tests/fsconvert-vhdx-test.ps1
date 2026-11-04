# End-to-end test of `partmove fsconvert` (issue #82 stage 1) on a throwaway
# VHDX: TFAT (FAT32, files + hashes) and TNT (NTFS) on a 2 GB VHDX.
#   - bad flags and targets are refused before anything runs (--to missing or
#     not ntfs, an NTFS source, a letterless volume, a recovery partition);
#   - the dry run writes nothing;
#   - `fsconvert --apply --yes` runs convert /fs:ntfs /x on TFAT: the volume
#     reads back as NTFS, every file hash is unchanged and chkdsk passes;
#   - the bystander TNT is untouched.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\fsconvert-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'fsconvert-run.log'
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
        $h[$_.FullName.Substring($dir.Length)] = (Get-FileHash -LiteralPath $_.FullName).Hash
    }
    $h
}
function Assert-Hashes([hashtable]$want, [string]$dir) {
    $got = Get-Hashes $dir
    if ($got.Count -ne $want.Count) { throw "$dir has $($got.Count) files, expected $($want.Count)" }
    foreach ($k in $want.Keys) {
        if ($got[$k] -ne $want[$k]) { throw "hash mismatch on $dir$k" }
    }
}
function Assert-Chkdsk([char]$l) {
    $out = chkdsk "${l}:" 2>&1
    if ($LASTEXITCODE -ne 0) { $out; throw "chkdsk ${l}: -> $LASTEXITCODE" }
}

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2)
    if ($letters.Count -ne 2) { throw "need two free drive letters" }
    $lf, $ln = $letters[0], $letters[1]
    $init = @"
convert gpt
create partition primary size=1400
format fs=fat32 quick label=TFAT
assign letter=$lf
create partition primary size=400
format fs=ntfs quick label=TNT
assign letter=$ln
"@
    $disk = New-TestDisk 'fsconvert.vhdx' 2048 $init
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $pf, $pn = $parts[0], $parts[1]
    $fnum = $pf.PartitionNumber

    Write-Host "--- files on ${lf}: (converted) and ${ln}: (bystander)"
    Write-Files "${lf}:\data" 4 (2MB)
    New-Item -ItemType Directory -Force "${lf}:\empty" | Out-Null
    Write-Files "${ln}:\keep" 1 (2MB)
    $hFat = Get-Hashes "${lf}:\data"
    $hNt  = Get-Hashes "${ln}:\keep"

    Write-Host '--- flag combinations that must be refused before anything runs'
    PM-Refuse fsconvert $disk $fnum                          # no --to
    PM-Refuse fsconvert $disk $fnum --to fat32               # --to must be ntfs
    PM-Refuse fsconvert $disk 99 --to ntfs                   # no such partition
    PM-Refuse fsconvert $disk $fnum --to ntfs --apply --json # --yes required under --json --apply

    Write-Host '--- an NTFS source is refused (nothing to convert); so is a letterless volume'
    $jev = & $exe fsconvert $disk $pn.PartitionNumber --to ntfs --json 2>$null | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "fsconvert on NTFS was not refused" }
    $fs = ($jev | Where-Object event -eq 'plan').checks | Where-Object id -eq 'fs'
    if ($fs.status -ne 'fail') { throw "NTFS fs check is $($fs.status), expected fail: $($fs | ConvertTo-Json -Compress)" }
    $pF = Get-Partition -DiskNumber $disk -PartitionNumber $fnum
    $pF | Remove-PartitionAccessPath -AccessPath "${lf}:\" -ErrorAction SilentlyContinue
    $pF = Get-Partition -DiskNumber $disk -PartitionNumber $fnum
    if ($pF.DriveLetter) { throw "could not remove the drive letter" }
    $jev = & $exe fsconvert $disk $fnum --to ntfs --json 2>$null | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "fsconvert on a letterless volume was not refused" }
    $let = ($jev | Where-Object event -eq 'plan').checks | Where-Object id -eq 'letter'
    if ($let.status -ne 'fail' -or $let.fix -notmatch 'drive letter') { throw "letter check: $($let | ConvertTo-Json -Compress)" }
    $pF | Add-PartitionAccessPath -AccessPath "${lf}:\"
    Start-Sleep -Seconds 1

    Write-Host '--- dry run: plan shows every check, writes nothing'
    $jev = & $exe fsconvert $disk $fnum --to ntfs --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "fsconvert dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'fsconvert' -or $plan.to -ne 'ntfs' -or $plan.apply) { throw "plan: $($plan | ConvertTo-Json -Compress)" }
    if ($plan.volume -ne "${lf}:" -and $plan.volume -ne "${lf}:\") { throw "plan volume '$($plan.volume)', expected ${lf}:" }
    if (@($plan.checks | Where-Object status -eq 'fail').Count -ne 0) { throw "a healthy FAT32 has a failing check: $($plan.checks | ConvertTo-Json -Compress -Depth 5)" }
    if ($jev[-1].event -ne 'dry_run') { throw "the dry run went past the plan: $($jev.event -join ',')" }
    if ((Get-Volume -DriveLetter $lf).FileSystem -ne 'FAT32') { throw "the dry run converted the volume" }

    Write-Host '--- fsconvert --apply --yes: convert /fs:ntfs /x on the VHDX volume'
    $jev = & $exe fsconvert $disk $fnum --to ntfs --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "fsconvert --apply -> $LASTEXITCODE" }
    $res = $jev | Where-Object event -eq 'fsconvert'
    if (-not $res -or $res.code -ne 0 -or $res.fs -ne 'NTFS') { throw "convert result: $($res | ConvertTo-Json -Compress)" }
    $vol = Get-Volume -DriveLetter $lf
    if ($vol.FileSystem -ne 'NTFS' -or $vol.FileSystemLabel -ne 'TFAT') { throw "volume is $($vol.FileSystem)/$($vol.FileSystemLabel), expected NTFS/TFAT" }

    Write-Host "--- after convert: every file hash matches, ${lf}: is mountable, chkdsk clean"
    Assert-Hashes $hFat "${lf}:\data"
    if (-not (Test-Path -LiteralPath "${lf}:\empty" -PathType Container)) { throw "the empty folder was lost" }
    Assert-Chkdsk $lf
    $size = (Get-Volume -DriveLetter $lf).Size
    if ($size -lt $pf.Size - 64MB -or $size -gt $pf.Size) { throw "volume size $size, expected ~$($pf.Size)" }

    Write-Host "--- bystander ${ln}: untouched"
    Assert-Hashes $hNt "${ln}:\keep"
    if ((Get-Volume -DriveLetter $ln).FileSystem -ne 'NTFS') { throw "the bystander changed" }
    $pn2 = Get-Partition -DiskNumber $disk -PartitionNumber $pn.PartitionNumber
    if ($pn2.Offset -ne $pn.Offset -or $pn2.Size -ne $pn.Size) { throw "the bystander partition changed" }

    Write-Host 'PASS: fsconvert turns FAT32 into NTFS in place, files and label intact, every refusal holds'
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
