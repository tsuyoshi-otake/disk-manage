# End-to-end test of `partmove recluster` (issue #84) on a throwaway VHDX:
# RC (NTFS, files + hashes + ADS + a junction) and STG (staging NTFS) on a 4 GB
# VHDX.
#   - refusals: bad/missing --cluster or --stage, the same cluster size, --stage
#     on the volume itself, the volume root, a journal on the partition, an
#     open file, --apply without --yes under --json;
#   - the dry run writes nothing;
#   - `recluster --apply --yes` 4K -> 64K: --crash-after 2 stops after staging,
#     `resume` finishes: the volume reports 64 KiB clusters, label and letter
#     are unchanged, every hash, the ADS and the junction survive;
#   - a clean 64K -> 4K run brings it back; chkdsk passes; the bystander
#     staging partition's GPT entry never moved.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\recluster-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$journal = Join-Path $Dir 'recluster.journal'
$log = Join-Path $Dir 'recluster-run.log'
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
function Get-Cluster([char]$l) {
    # bytes/sector * sectors/cluster straight out of the NTFS boot sector:
    # volume-info APIs keep stale values around across a quick format
    foreach ($i in 1..20) {
        try {
            $s = [IO.File]::OpenRead("\\.\${l}:")
            $b = New-Object byte[] 512
            $n = $s.Read($b, 0, 512)
            $s.Close()
            if ($n -ge 512 -and [Text.Encoding]::ASCII.GetString($b, 3, 4) -eq 'NTFS') {
                $bps = [BitConverter]::ToUInt16($b, 0x0B); $spc = $b[0x0D]
                if ($bps -gt 0 -and $spc -gt 0) { return [int64]$bps * $spc }
            }
        } catch { }
        Start-Sleep -Milliseconds 500
    }
    throw "no readable NTFS boot sector on ${l}:"
}

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2)
    if ($letters.Count -ne 2) { throw "need two free drive letters" }
    $ls, $lt = $letters[0], $letters[1]
    $init = @"
convert gpt
create partition primary size=1500
format fs=ntfs quick label=RC
assign letter=$ls
create partition primary size=2000
format fs=ntfs quick label=STG
assign letter=$lt
"@
    $disk = New-TestDisk 'recluster.vhdx' 4096 $init
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $ps, $pt = $parts[0], $parts[1]
    $pnum = $ps.PartitionNumber
    $c0 = Get-Cluster $ls
    if ($c0 -ne 4096) { throw "${ls}: is at $c0 bytes/cluster, expected 4096" }

    Write-Host "--- files on ${ls}: (reclustered) and ${lt}: (stage)"
    Write-Files "${ls}:\data" 4 (2MB)
    Write-Files "${ls}:\data\sub" 2 (1MB)
    New-Item -ItemType Junction -Path "${ls}:\junc" -Target "${ls}:\data" | Out-Null
    'alternate data' | Set-Content -LiteralPath "${ls}:\data\f0.bin" -Stream note
    Write-Files "${lt}:\keep" 1 (2MB)
    $hSrc = Get-Hashes "${ls}:\data"
    $hKeep = Get-Hashes "${lt}:\keep"
    Remove-Item -ErrorAction SilentlyContinue $journal

    Write-Host '--- bad arguments and targets are refused before anything runs'
    PM-Refuse recluster $disk $pnum                                        # no --cluster/--stage
    PM-Refuse recluster $disk $pnum --cluster 65536                        # no --stage
    PM-Refuse recluster $disk $pnum --stage "${lt}:\stg"                   # no --cluster
    PM-Refuse recluster $disk $pnum --cluster 4097 --stage "${lt}:\stg"    # not a power of two
    PM-Refuse recluster $disk $pnum --cluster 131072 --stage "${lt}:\stg"  # over 64 KiB
    PM-Refuse recluster $disk $pnum --cluster 4096 --stage "${lt}:\stg"    # same size
    PM-Refuse recluster $disk $pnum --cluster 65536 --stage "${lt}:\"      # a volume root
    PM-Refuse recluster $disk $pnum --cluster 65536 --stage 'relative'     # not absolute
    PM-Refuse recluster $disk $pnum --cluster 65536 --stage "${ls}:\stg"   # stage on P itself
    PM-Refuse recluster $disk $pnum --cluster 65536 --stage "${lt}:\stg" --journal "${ls}:\j.txt"  # journal on P
    PM-Refuse recluster $disk 99 --cluster 65536 --stage "${lt}:\stg"      # no such partition
    PM-Refuse recluster $disk $pnum --cluster 65536 --stage "${lt}:\stg" --apply --json  # --yes required

    Write-Host '--- a file held open is refused (then released)'
    $fs = [IO.File]::Open("${ls}:\data\f0.bin", 'Open', 'ReadWrite', 'None')
    try { PM-Refuse recluster $disk $pnum --cluster 65536 --stage "${lt}:\stg" --journal $journal } finally { $fs.Close() }

    Write-Host '--- dry run: the 3 steps and the checks, nothing written'
    $jev = & $exe recluster $disk $pnum --cluster 65536 --stage "${lt}:\stg" --journal $journal --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "recluster dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'recluster' -or $plan.cluster_to -ne 65536 -or $plan.cluster_from -ne 4096) { throw "plan: $($plan | ConvertTo-Json -Compress)" }
    if (@($plan.steps).Count -ne 3 -or $plan.steps[0].kind -ne 'stage' -or $plan.steps[1].kind -ne 'format' -or $plan.steps[2].kind -ne 'restore') { throw "steps: $($plan.steps | ConvertTo-Json -Compress)" }
    if (@($plan.checks | Where-Object status -eq 'fail').Count -ne 0) { throw "a healthy volume has a failing check: $($plan.checks | ConvertTo-Json -Compress -Depth 5)" }
    if ($jev[-1].event -ne 'dry_run') { throw "the dry run went past the plan: $($jev.event -join ',')" }
    if (Test-Path "${lt}:\stg") { throw "the dry run created the stage folder" }
    $cd = Get-Cluster $ls
    if ($cd -ne $c0) { throw "the dry run changed the cluster size to $cd" }

    Write-Host '--- apply with --crash-after 2: stops after staging, resume finishes'
    & $exe recluster $disk $pnum --cluster 65536 --stage "${lt}:\stg" --journal $journal --apply --yes --crash-after 2 --log $log --json 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { throw "--crash-after 2 did not stop the run" }
    if (-not (Test-Path $journal)) { throw "no journal left after the crash" }
    if (-not (Test-Path "${lt}:\stg\data\f0.bin")) { throw "the files were not staged" }
    $cc = Get-Cluster $ls
    if ($cc -ne 4096) { Get-Content $journal; throw "the format ran before the crash point ($cc)" }
    $jev = & $exe resume --journal $journal --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "resume -> $LASTEXITCODE" }
    if ($jev[-1].event -ne 'done') { throw "resume did not finish: $($jev.event -join ',')" }
    if (Test-Path $journal) { throw "the journal was not cleaned up" }

    Write-Host "--- after 4K -> 64K + resume: cluster size, label, letter, hashes, ADS, junction"
    $c1 = Get-Cluster $ls
    if ($c1 -ne 65536) { throw "cluster size is $c1, expected 65536" }
    $fsinfo = fsutil fsinfo ntfsinfo "${ls}:" 2>&1 | Out-String
    if ($fsinfo -notmatch '(?:Per Cluster|クラスターあたり)[^\d]*(\d+)') { throw "fsutil ntfsinfo: no cluster line`n$fsinfo" }
    if ([int64]$Matches[1] -ne 65536) { throw "fsutil reports $($Matches[1]) bytes per cluster, expected 65536" }
    $vol = Get-Volume -DriveLetter $ls
    if ($vol.FileSystem -ne 'NTFS' -or $vol.FileSystemLabel -ne 'RC') { throw "volume is $($vol.FileSystem)/$($vol.FileSystemLabel), expected NTFS/RC" }
    if (Test-Path "${lt}:\stg") { throw "the stage folder was left behind" }
    Assert-Hashes $hSrc "${ls}:\data"
    if ((Get-Content -LiteralPath "${ls}:\data\f0.bin" -Stream note) -ne 'alternate data') { throw "the ADS was lost" }
    $j = Get-Item -LiteralPath "${ls}:\junc" -Force
    if ($j.LinkType -ne 'Junction' -or $j.Target -notmatch 'data') { throw "the junction: $($j.LinkType) -> $($j.Target)" }
    Assert-Chkdsk $ls
    Assert-Hashes $hKeep "${lt}:\keep"

    Write-Host '--- and back: 64K -> 4K without a crash'
    $jev = & $exe recluster $disk $pnum --cluster 4096 --stage "${lt}:\stg" --journal $journal --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "recluster 64K -> 4K -> $LASTEXITCODE" }
    if ($jev[-1].event -ne 'done') { throw "did not finish: $($jev.event -join ',')" }
    $c2 = Get-Cluster $ls
    if ($c2 -ne 4096) { throw "cluster size is $c2, expected 4096" }
    Assert-Hashes $hSrc "${ls}:\data"
    Assert-Chkdsk $ls

    Write-Host "--- bystander: ${lt}: contents and both GPT entries untouched"
    Assert-Hashes $hKeep "${lt}:\keep"
    $ps2 = Get-Partition -DiskNumber $disk -PartitionNumber $pnum
    $pt2 = Get-Partition -DiskNumber $disk -PartitionNumber $pt.PartitionNumber
    if ($ps2.Offset -ne $ps.Offset -or $ps2.Size -ne $ps.Size -or $ps2.Guid -ne $ps.Guid) { throw "the partition entry changed" }
    if ($pt2.Offset -ne $pt.Offset -or $pt2.Size -ne $pt.Size) { throw "the stage partition changed" }

    Write-Host 'PASS: recluster changes the NTFS cluster size both ways, files/ADS/junction/label survive, every refusal holds'
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
    Remove-Item -ErrorAction SilentlyContinue $journal
}
