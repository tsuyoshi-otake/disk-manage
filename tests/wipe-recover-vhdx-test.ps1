# End-to-end test of `partmove wipe`/`recover` on a throwaway VHDX:
#   two NTFS partitions + files + hashes -> `delete` one -> `recover` finds it in
#   unallocated space (never inside the surviving partition) -> `--apply --pick`
#   recreates the GPT entry (basic data, fresh GUID) -> mount -> hashes + chkdsk;
#   then `wipe` the other partition --verify (best-effort --trim): its GPT entry
#   stays, its bytes read back zero, and the recovered volume is untouched;
#   finally a whole-disk `wipe --apply` clears the partition table too.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\wipe-recover-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'wiperec-run.log'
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

function Read-DiskBytes([int]$n, [int64]$off, [int]$len) {
    $fs = [IO.File]::OpenRead("\\.\PhysicalDrive$n")
    try {
        $fs.Position = $off
        $buf = New-Object byte[] $len
        $done = 0
        while ($done -lt $len) {
            $r = $fs.Read($buf, $done, $len - $done)
            if ($r -le 0) { throw "short read at $off" }
            $done += $r
        }
        , $buf
    } finally { $fs.Close() }
}
function Test-AllZero([byte[]]$buf) {
    foreach ($b in $buf) { if ($b -ne 0) { return $false } }
    $true
}
function Write-Files([string]$dir, [int]$count, [int]$size) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    0..($count - 1) | ForEach-Object { $b = New-Object byte[] ($size + $_); $rng.GetBytes($b); [IO.File]::WriteAllBytes("$dir\f$_.bin", $b) }
}
function Test-Hashes([hashtable]$hashes, [string]$dir) {
    foreach ($name in $hashes.Keys) {
        $cur = (Get-FileHash "$dir\$name").Hash
        if ($cur -ne $hashes[$name]) { throw "hash mismatch on $dir\$name" }
    }
    $true
}

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2)
    if ($letters.Count -ne 2) { throw "need two free drive letters" }
    $la, $lb = $letters[0], $letters[1]
    $init = @"
convert gpt
create partition primary size=700
format fs=ntfs quick label=WRECA
assign letter=$la
create partition primary size=700
format fs=ntfs quick label=WRECB
assign letter=$lb
"@
    $disk = New-TestDisk 'wiperec.vhdx' 2048 $init
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $pa, $pb = $parts[0], $parts[1]

    Write-Host "--- files + hashes on ${la}: (recover target) and ${lb}: (wipe target)"
    Write-Files "${la}:\data" 4 16MB
    $hashes = @{}
    Get-ChildItem "${la}:\data" -File | ForEach-Object { $hashes[$_.Name] = (Get-FileHash $_.FullName).Hash }
    Write-Files "${lb}:\data" 1 4MB | Out-Null

    Write-Host "--- partmove delete partition #$($pa.PartitionNumber) (the recover target)"
    PM delete $disk $pa.PartitionNumber --apply --yes --log $log
    if (Get-Partition -DiskNumber $disk -PartitionNumber $pa.PartitionNumber -ErrorAction SilentlyContinue) { throw "partition still there" }
    if (Test-Path "${la}:\data") { throw "the volume still mounts" }

    Write-Host '--- recover scan (fast), --json'
    $jev = & $exe recover $disk --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "recover --json -> $LASTEXITCODE" }
    $cev = $jev | Where-Object event -eq 'candidates'
    $cands = @($cev.candidates)
    $hit = $cands | Where-Object { $_.fs -eq 'ntfs' -and $_.start -eq $pa.Offset -and $_.length -eq $pa.Size }
    if (-not $hit) { throw "deleted partition not found: $($cev.candidates | ConvertTo-Json -Compress)" }
    # a cleanly deleted NTFS still has its backup boot sector and $MFT/$MFTMirr:
    # confidence high, and the $Volume record still carries the label
    if ($hit.confidence -ne 'high') { throw "confidence $($hit.confidence), expected high" }
    if ($hit.label -ne 'WRECA') { throw "label '$($hit.label)', expected WRECA" }
    Write-Host "    candidate #$($hit.n): ntfs $($hit.length) at $($hit.start), $($hit.confidence), label $($hit.label)"
    $pick = $hit.n
    # nothing may be reported inside the surviving partition — its bytes were never scanned
    foreach ($c in $cands) {
        if ($c.start -lt $pb.Offset + $pb.Size -and $pb.Offset -lt $c.start + $c.length) { throw "candidate inside the live partition: $($c | ConvertTo-Json -Compress)" }
    }
    if ($jev[-1].event -ne 'dry_run') { throw "recover dry run did not end read-only: $($jev.event -join ',')" }
    if (Get-Partition -DiskNumber $disk | Where-Object Offset -eq $pa.Offset) { throw "the scan wrote a partition entry" }

    Write-Host '--- recover scan (deep): same candidate through its backup sector too'
    $jev = & $exe recover $disk --deep --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "recover --deep -> $LASTEXITCODE" }
    $deep = @(($jev | Where-Object event -eq 'candidates').candidates)
    if (-not ($deep | Where-Object { $_.start -eq $pa.Offset -and $_.length -eq $pa.Size })) { throw "deep scan lost the candidate" }

    Write-Host "--- recover --apply --pick $pick"
    $out = & $exe recover $disk --apply 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -eq 0 -or -not ($out -match 'pick')) { throw "--apply without --pick was not refused: $out" }
    PM recover $disk --apply --pick $pick --yes --log $log
    Start-Sleep -Seconds 2
    $rp = Get-Partition -DiskNumber $disk | Where-Object Offset -eq $pa.Offset
    if (-not $rp -or $rp.GptType -ne $BASIC -or $rp.Size -ne $pa.Size) { throw "restored partition wrong: $($rp | Format-List | Out-String)" }
    if (-not $rp.Guid -or $rp.Guid -eq $pa.Guid) { throw "the restored entry kept the old partition GUID ($($rp.Guid))" }
    if (-not $rp.DriveLetter -or $rp.DriveLetter -eq [char]0) { $rp | Set-Partition -NewDriveLetter $la }
    $rl = if ($rp.DriveLetter -and $rp.DriveLetter -ne [char]0) { [char]$rp.DriveLetter } else { $la }

    Write-Host "--- recovered volume at ${rl}: hashes + chkdsk"
    Test-Hashes $hashes "${rl}:\data" | Out-Null
    chkdsk "${rl}:" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "chkdsk on the recovered volume -> $LASTEXITCODE" }

    Write-Host "--- wipe dry run of partition #$($pb.PartitionNumber), --json"
    $jev = & $exe wipe $disk $pb.PartitionNumber --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "wipe --json -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'wipe' -or $plan.partition -ne $pb.PartitionNumber -or $plan.start -ne $pb.Offset -or $plan.length -ne $pb.Size) {
        throw "wipe plan wrong: $($plan | ConvertTo-Json -Compress)"
    }
    if ($jev[-1].event -ne 'dry_run') { throw "wipe dry run wrote: $($jev.event -join ',')" }
    if (-not (Get-Content "${lb}:\data\f0.bin" -TotalCount 1 -ErrorAction SilentlyContinue)) { throw "a dry run destroyed data" }

    Write-Host "--- wipe partition #$($pb.PartitionNumber) --verify --trim --apply"
    $jev = & $exe wipe $disk $pb.PartitionNumber --verify --trim --apply --yes --json --log $log | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "wipe --apply -> $LASTEXITCODE" }
    $done = $jev | Where-Object event -eq 'done'
    if (-not $done.verified) { throw "--verify did not verify" }
    if ($done.trim -ne 'done') { throw "--trim on a VHDX: $($done.trim), expected done" }
    Write-Host "    done: verified, trim = $($done.trim)"
    if (-not (Get-Partition -DiskNumber $disk -PartitionNumber $pb.PartitionNumber -ErrorAction SilentlyContinue)) {
        throw "the GPT entry vanished: a partition wipe must keep it"
    }

    Write-Host '--- wiped range reads back zero; recovered volume untouched'
    foreach ($o in @($pb.Offset, ($pb.Offset + 8MB), ($pb.Offset + $pb.Size - 1MB))) {
        if (-not (Test-AllZero (Read-DiskBytes $disk $o 1MB))) { throw "non-zero bytes in the wiped range at $o" }
    }
    $boot = Read-DiskBytes $disk $rp.Offset 512
    if ([Text.Encoding]::ASCII.GetString($boot[3..10]) -ne 'NTFS    ') { throw "the recovered partition's boot sector was wiped" }
    Test-Hashes $hashes "${rl}:\data" | Out-Null

    Write-Host '--- whole-disk wipe --apply: mounted volume locked, table cleared too'
    PM wipe $disk --apply --yes --log $log
    Start-Sleep -Seconds 2
    if (@(Get-Partition -DiskNumber $disk -ErrorAction SilentlyContinue).Count -ne 0) { throw "the partition table survived a whole-disk wipe" }
    if (-not (Test-AllZero (Read-DiskBytes $disk 0 1MB))) { throw "the first MiB is not zero" }

    Write-Host "PASS: deleted partition recovered (hashes + chkdsk), partition wiped + verified, whole disk wiped"
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
