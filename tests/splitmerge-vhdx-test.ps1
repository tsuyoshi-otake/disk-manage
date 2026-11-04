# End-to-end test of `partmove split` / `merge` on a throwaway VHDX:
#   P (NTFS, folders Photos + Docs + keep, an ADS and a junction) and a bystander C.
#   - a file held open in Photos makes the split plan refuse and list it;
#   - split Photos + Docs off P: dry run writes nothing; --apply --crash-after 4
#     exits 99 mid-way (after the first folder moved), `resume --apply` finishes;
#     the new partition Q sits in P's old tail, files hash the same, the ADS and the
#     junction came along, P keeps only `keep`, both volumes pass chkdsk;
#   - merge Q back into P: --crash-after 2 (moved, not yet deleted), resume; Q is
#     gone, P has its old length again and \_merged_Photos holds Q's folders;
#   - the bystander's file never changes.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\splitmerge-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'splitmerge-run.log'
$jnl = Join-Path $Dir 'splitmerge.journal'
New-Item -ItemType Directory -Force $Dir | Out-Null
Remove-Item -ErrorAction SilentlyContinue $jnl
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
# relative path -> SHA-256 of every file under $dir (links not followed)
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
function Get-Letter($part) {
    $p = Get-Partition -DiskNumber $part.DiskNumber -PartitionNumber $part.PartitionNumber
    if ($p.DriveLetter -and $p.DriveLetter -ne [char]0) { [char]$p.DriveLetter } else { $null }
}

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2)
    if ($letters.Count -ne 2) { throw "need two free drive letters" }
    $lp, $lc = $letters[0], $letters[1]
    $init = @"
convert gpt
create partition primary size=3000
format fs=ntfs quick label=SMP
assign letter=$lp
create partition primary size=600
format fs=ntfs quick label=SMC
assign letter=$lc
"@
    $disk = New-TestDisk 'splitmerge.vhdx' 4096 $init
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $pp, $pc = $parts[0], $parts[1]
    $pnum = $pp.PartitionNumber

    Write-Host "--- files on ${lp}: (Photos, Docs move; keep stays) and ${lc}: (bystander)"
    Write-Files "${lp}:\Photos" 6 (8MB)
    Write-Files "${lp}:\Photos\2025\summer" 3 (2MB)
    New-Item -ItemType Directory -Force "${lp}:\Photos\empty" | Out-Null
    Set-Content -LiteralPath "${lp}:\Photos\f0.bin" -Stream 'dm.tag' -Value 'alternate stream survives'
    Write-Files "${lp}:\Docs" 4 (1MB)
    Write-Files "${lp}:\keep" 2 (1MB)
    New-Item -ItemType Junction -Path "${lp}:\Photos\to-keep" -Target "${lp}:\keep" | Out-Null
    Write-Files "${lc}:\x" 1 (4MB)
    $hPhotos = Get-Hashes "${lp}:\Photos"
    $hDocs = Get-Hashes "${lp}:\Docs"
    $hKeep = Get-Hashes "${lp}:\keep"
    $hC = Get-Hashes "${lc}:\x"

    Write-Host '--- a file held open is listed and refuses the plan'
    $held = [IO.File]::Open("${lp}:\Photos\f1.bin", 'Open', 'Read', 'None')
    try {
        $jev = & $exe split $disk $pnum --dir Photos --dir Docs --journal $jnl --json 2>$null | Parse-JsonLines
        if ($LASTEXITCODE -eq 0) { throw "split with an open file was not refused" }
        $plan = $jev | Where-Object event -eq 'plan'
        if (-not ($plan.problems | Where-Object { $_.path -like '*f1.bin' })) { throw "the open file is not listed: $($plan.problems | ConvertTo-Json -Compress)" }
    } finally { $held.Close() }
    if (Test-Path $jnl) { throw "a refused plan wrote a journal" }

    Write-Host '--- split dry run, --json'
    $jev = & $exe split $disk $pnum --dir "${lp}:\Photos" --dir Docs --journal $jnl --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "split --json -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'split' -or (@($plan.steps.kind) -join ',') -ne 'resize,create,move,move') { throw "split plan wrong: $($plan | ConvertTo-Json -Compress -Depth 5)" }
    if ($jev[-1].event -ne 'dry_run') { throw "split dry run did not end read-only: $($jev.event -join ',')" }
    $create = $plan.steps | Where-Object kind -eq 'create'
    if ($create.label -ne 'Photos') { throw "default label '$($create.label)', expected Photos" }
    if ((Get-Partition -DiskNumber $disk -PartitionNumber $pnum).Size -ne $pp.Size -or (Test-Path $jnl)) { throw "the dry run wrote" }
    $qStart = [int64]$create.start
    Write-Host "    new partition: $($create.length) bytes at $qStart, letter $($create.letter)"

    Write-Host '--- split --apply --crash-after 4 (Photos moved, Docs not yet)'
    & $exe split $disk $pnum --dir Photos --dir Docs --journal $jnl --apply --yes --crash-after 4 --log $log
    if ($LASTEXITCODE -ne 99) { throw "split --crash-after 4 -> $LASTEXITCODE, expected 99" }
    $jd = & $exe journal --journal $jnl --json | ConvertFrom-Json
    if ($jd.kind -ne 'split' -or $jd.done_steps -ne 3) { throw "journal after the crash: $($jd | ConvertTo-Json -Compress -Depth 5)" }
    & $exe split $disk $pnum --dir Photos --journal $jnl 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { throw "a new split ran over an unfinished journal" }

    Write-Host '--- resume --apply'
    PM resume --journal $jnl --apply --yes --log $log
    if (Test-Path $jnl) { throw "the journal survived a finished split" }
    Start-Sleep -Seconds 2
    $pq = Get-Partition -DiskNumber $disk | Where-Object Offset -eq $qStart
    if (-not $pq -or $pq.GptType -ne $BASIC) { throw "no new partition at $qStart" }
    $pp2 = Get-Partition -DiskNumber $disk -PartitionNumber $pnum
    if ($pp2.Offset + $pp2.Size -ne $qStart -or $pq.Offset + $pq.Size -ne $pp.Offset + $pp.Size) { throw "P/Q do not tile P's old extent" }
    $lq = Get-Letter $pq
    if (-not $lq) { throw "the new partition has no drive letter" }
    if ((Get-Volume -DriveLetter $lq).FileSystemLabel -ne 'Photos') { throw "label of the new volume is not Photos" }

    Write-Host "--- after split: ${lq}: has Photos + Docs, ${lp}: only keep"
    Assert-Hashes $hPhotos "${lq}:\Photos"
    Assert-Hashes $hDocs "${lq}:\Docs"
    Assert-Hashes $hKeep "${lp}:\keep"
    if ((Get-Content -LiteralPath "${lq}:\Photos\f0.bin" -Stream 'dm.tag') -ne 'alternate stream survives') { throw "the ADS was lost" }
    $j = Get-Item -LiteralPath "${lq}:\Photos\to-keep" -Force
    if ($j.LinkType -ne 'Junction' -or "$($j.Target)".TrimEnd('\') -ne "${lp}:\keep") { throw "the junction did not come along as a junction: $($j.LinkType) -> $($j.Target)" }
    if (-not (Test-Path -LiteralPath "${lq}:\Photos\empty" -PathType Container)) { throw "the empty folder was lost" }
    if ((Test-Path "${lp}:\Photos") -or (Test-Path "${lp}:\Docs")) { throw "the source folders were not removed" }
    if (Get-ChildItem -LiteralPath "${lq}:\" -Recurse -Force -Filter '*.dm-partial' -ErrorAction SilentlyContinue) { throw "a .dm-partial file was left behind" }
    Assert-Chkdsk $lp
    Assert-Chkdsk $lq

    Write-Host "--- merge dry run: #$($pq.PartitionNumber) into #$pnum"
    $qnum = $pq.PartitionNumber
    $jev = & $exe merge $disk $pnum $qnum --journal $jnl --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "merge --json -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'merge' -or (@($plan.steps.kind) -join ',') -ne 'move,delete,resize') { throw "merge plan wrong: $($plan | ConvertTo-Json -Compress -Depth 5)" }
    $mv = $plan.steps | Where-Object kind -eq 'move'
    if ($mv.dst -ne '_merged_Photos') { throw "merge folder '$($mv.dst)', expected _merged_Photos" }
    if ($jev[-1].event -ne 'dry_run') { throw "merge dry run wrote: $($jev.event -join ',')" }
    & $exe merge $disk $qnum $pnum --journal $jnl 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { throw "merging the earlier partition into the later one was not refused" }

    Write-Host '--- merge --apply --crash-after 2 (moved, not yet deleted), resume'
    & $exe merge $disk $pnum $qnum --journal $jnl --apply --yes --crash-after 2 --log $log
    if ($LASTEXITCODE -ne 99) { throw "merge --crash-after 2 -> $LASTEXITCODE, expected 99" }
    if (-not (Get-Partition -DiskNumber $disk -PartitionNumber $qnum -ErrorAction SilentlyContinue)) { throw "Q was deleted before the crash point" }
    PM resume --journal $jnl --apply --yes --log $log
    if (Test-Path $jnl) { throw "the journal survived a finished merge" }
    Start-Sleep -Seconds 2
    if (Get-Partition -DiskNumber $disk | Where-Object Offset -eq $qStart) { throw "Q is still there" }
    $pp3 = Get-Partition -DiskNumber $disk -PartitionNumber $pnum
    if ($pp3.Size -ne $pp.Size) { throw "P is $($pp3.Size) bytes, expected its old $($pp.Size)" }
    if ((Get-Volume -DriveLetter $lp).Size -lt $pp.Size - 16MB) { throw "P's file system was not extended" }

    Write-Host "--- after merge: ${lp}:\_merged_Photos holds Photos + Docs"
    Assert-Hashes $hPhotos "${lp}:\_merged_Photos\Photos"
    Assert-Hashes $hDocs "${lp}:\_merged_Photos\Docs"
    Assert-Hashes $hKeep "${lp}:\keep"
    if ((Get-Content -LiteralPath "${lp}:\_merged_Photos\Photos\f0.bin" -Stream 'dm.tag') -ne 'alternate stream survives') { throw "the ADS was lost in the merge" }
    if ((Get-Item -LiteralPath "${lp}:\_merged_Photos\Photos\to-keep" -Force).LinkType -ne 'Junction') { throw "the junction was lost in the merge" }
    Assert-Chkdsk $lp

    Write-Host "--- bystander ${lc}: untouched"
    Assert-Hashes $hC "${lc}:\x"
    $pc2 = Get-Partition -DiskNumber $disk -PartitionNumber $pc.PartitionNumber
    if ($pc2.Offset -ne $pc.Offset -or $pc2.Size -ne $pc.Size) { throw "the bystander partition moved" }

    Write-Host "PASS: split (crash + resume) and merge (crash + resume) kept every file, stream and junction; chkdsk clean"
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
