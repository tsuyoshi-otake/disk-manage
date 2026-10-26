# End-to-end test of `partmove allocate` on a throwaway VHDX that mimics the
# real system disk: [C (R:)] [recovery] [D (S:)].
#   allocate --from D --to C --size N
#     = shrink D by N, slide D + recovery right by N, extend C by N.
#
# Run elevated from the repo root, under the heavy lock
# (X:\disk-manage-locks\heavy — see AGENTS-BRIEF.md):
#   pwsh -File tests\alloc-vhdx-test.ps1 [-SizeMB 600] [-SkipCrashRounds]
#
# Rounds:
#   1. one clean --apply run with every JSON event asserted;
#   2. a refusal battery (reversed from/to, non-MiB size, --json without --yes,
#      allocate while the journal exists, move-resume on an alloc journal);
#   3. for each step N: --apply --crash-after N (exit 99, journal kept), then
#      resume — hashes and layout verified after every round;
#   4. --crash-chunks inside the first move's copy loop, then resume.
param([int]$SizeMB = 600, [int]$RoundMB = 64, [switch]$SkipCrashRounds, [string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env_ = $Dir
$vhd  = Join-Path $env_ 'alloc-test.vhdx'
$exe  = Join-Path $root 'target\release\partmove.exe'
$jnl  = Join-Path $env_ 'alloc.journal'
$log  = Join-Path $env_ 'alloc-run.log'
New-Item -ItemType Directory -Force $env_ | Out-Null

function Invoke-DP([string]$script) {
    $f = Join-Path $env_ 'alloc-dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }

# --json (docs/json-protocol.md): every stdout line must parse as one JSON event/document.
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
function Assert-AllocPlan($ev, $disk, $from, $to, $sizeBytes, $apply, [switch]$Resume, $doneSteps = 0) {
    if ($ev.event -ne 'plan') { throw "first event is $($ev.event), want plan" }
    if ($ev.disk -ne $disk -or $ev.from -ne $from -or $ev.to -ne $to -or $ev.size -ne $sizeBytes) {
        throw "alloc plan header wrong: $($ev | ConvertTo-Json -Compress)"
    }
    if ([bool]$ev.apply -ne $apply) { throw "plan.apply = $($ev.apply)" }
    if ($Resume -and (-not $ev.resume -or $ev.done_steps -ne $doneSteps)) { throw "plan resume fields wrong" }
    if (-not $Resume -and $ev.resume) { throw "unexpected resume on a fresh plan" }
    if (-not $ev.target -or $ev.target.number -ne $disk) { throw "no target identity" }
    return $ev
}
# a finished run ends in `done`; before that only step/progress/warning events
function Assert-RunEvents($ev, [int]$nSteps, [int]$firstStep = 1) {
    if ($ev[0].event -ne 'plan') { throw "first event is $($ev[0].event), want plan" }
    if ($ev[-1].event -ne 'done') { throw "last event is $($ev[-1].event), want done: $($ev.event -join ',')" }
    $mid = $ev[1..($ev.Count - 2)]
    # pair up the step events: n=start, n=done for each remaining step, in order
    $steps = @($mid | Where-Object event -eq 'step')
    if ($steps.Count -ne 2 * ($nSteps - $firstStep + 1)) { throw "step events: $($steps.Count), want $((2 * ($nSteps - $firstStep + 1)))" }
    for ($i = $firstStep; $i -le $nSteps; $i++) {
        $k = 2 * ($i - $firstStep)
        if ($steps[$k].n -ne $i -or $steps[$k].state -ne 'start' -or $steps[$k + 1].n -ne $i -or $steps[$k + 1].state -ne 'done') {
            throw "step $i events wrong: $($steps[$k..($k+1)] | ConvertTo-Json -Compress)"
        }
    }
    $prog = @($mid | Where-Object event -eq 'progress')
    if (@($steps | Where-Object kind -eq 'move').Count -eq 0) {
        if ($prog) { throw "progress without a move step" }
        return
    }
    if (-not $prog) { throw "no progress events for a move step" }
    if ($prog[-1].done -ne $prog[-1].total -or $prog[-1].overall_done -ne $prog[-1].overall_total) {
        throw "no 100% progress event: $($prog[-1] | ConvertTo-Json -Compress)"
    }
    if (@($prog | Where-Object { $_.step -lt 1 -or $_.step -gt $nSteps }).Count) { throw "progress on a bad step" }
}
function Get-Layout($disk) {
    Get-Partition -DiskNumber $disk | Sort-Object Offset |
        Select-Object PartitionNumber, Offset, Size, DriveLetter, GptType
}
function Assert-Layout($disk, $cNum, $recNum, $dNum, $expect) {
    $parts = Get-Layout $disk
    $c = $parts | Where-Object PartitionNumber -eq $cNum
    $r = $parts | Where-Object PartitionNumber -eq $recNum
    $d = $parts | Where-Object PartitionNumber -eq $dNum
    if ($c.Size -ne $expect.cLen -or $r.Offset -ne $expect.rOff -or $d.Offset -ne $expect.dOff -or $d.Size -ne $expect.dLen) {
        $parts | Format-Table -Auto | Out-String | Write-Host
        throw "layout wrong: C size $($c.Size) want $($expect.cLen), rec off $($r.Offset) want $($expect.rOff), D off/size $($d.Offset)/$($d.Size) want $($expect.dOff)/$($expect.dLen)"
    }
    if ($c.DriveLetter -ne 'R' -or $d.DriveLetter -ne 'S') { throw "letters lost: C=$($c.DriveLetter) D=$($d.DriveLetter)" }
}
function Assert-Hashes($before) {
    $after = Get-ChildItem S:\data, R:\data -File | Get-FileHash | Select-Object Path, Hash
    $diff = Compare-Object $before $after -Property Path, Hash
    if ($diff) { $diff; throw "HASH MISMATCH" }
}

# fresh disk; the other test VHDXs may still be attached holding R:/S: — free the letters
Remove-Item -ErrorAction SilentlyContinue $jnl
foreach ($other in 'test.vhdx', 'clone.vhdx', 'alloc-test.vhdx') {
    $p = Join-Path $env_ $other
    if (Test-Path $p) { Invoke-DP "select vdisk file=`"$p`"`ndetach vdisk noerr"; Remove-Item $p }
}
Invoke-DP @"
create vdisk file=`"$vhd`" maximum=4096 type=expandable
attach vdisk
convert gpt
create partition primary size=1500
format fs=ntfs quick label=AC
assign letter=R
create partition primary size=300
format fs=ntfs quick label=AREC
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
create partition primary
format fs=ntfs quick label=AD
assign letter=S
"@
$disk = (Get-DiskImage $vhd | Get-Disk).Number
if ((Get-Disk $disk).BusType -ne 'File Backed Virtual') { throw "disk $disk is not the test VHDX" }
Write-Host "test disk = $disk"

# test data: random files on D (S:) and C (R:), hashes recorded
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
foreach ($d in 'S', 'R') {
    New-Item -ItemType Directory -Force "${d}:\data" | Out-Null
    $sizes = if ($d -eq 'S') { 64MB, 128MB, 256MB, 1MB, 4KB, 17 } else { 200MB }
    $i = 0
    foreach ($s in $sizes) {
        $buf = New-Object byte[] $s; $rng.GetBytes($buf)
        [IO.File]::WriteAllBytes("${d}:\data\f$i.bin", $buf); $i++
    }
}
$before = Get-ChildItem S:\data, R:\data -File | Get-FileHash | Select-Object Path, Hash

$parts = Get-Layout $disk
$cPart = $parts | Where-Object DriveLetter -eq 'R'
$recov = $parts | Where-Object { $_.GptType -eq '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}' }
$dPart = $parts | Where-Object DriveLetter -eq 'S'
$cNum, $recNum, $dNum = $cPart.PartitionNumber, $recov.PartitionNumber, $dPart.PartitionNumber
$expect = [pscustomobject]@{ cLen = $cPart.Size; rOff = $recov.Offset; dOff = $dPart.Offset; dLen = $dPart.Size }
Write-Host "C=#$cNum rec=#$recNum D=#$dNum; D $($expect.dOff)+$($expect.dLen)"
PM list $disk

# ---------- round 1: clean --apply with full JSON assertions ----------
$size = [int64]$SizeMB * 1MB
$jev = & $exe allocate $disk --from $dNum --to $cNum --size $size --journal $jnl --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { throw "allocate dry run -> $LASTEXITCODE" }
if ($jev.Count -ne 2 -or $jev[1].event -ne 'dry_run') { throw "dry run events wrong: $($jev.event -join ',')" }
$plan = Assert-AllocPlan $jev[0] $disk $dNum $cNum $size $false
$stepKinds = @($plan.steps | ForEach-Object kind)
if (($stepKinds -join ',') -ne 'shrink,move,move,extend') { throw "unexpected steps: $($stepKinds -join ',')" }
if ((@($plan.moves | Sort-Object) -join ',') -ne (@($recNum, $dNum | Sort-Object) -join ',')) { throw "moves wrong: $($plan.moves -join ',')" }
if ($plan.max_size -lt $size) { throw "max_size $([int64]$plan.max_size) < size" }
$fails = @($plan.checks | Where-Object status -eq 'fail')
if ($fails) { throw "unexpected failed checks on a healthy VHDX: $($fails | ConvertTo-Json -Compress)" }

$jev = & $exe allocate $disk --from $dNum --to $cNum --size $size --journal $jnl --apply --yes --log $log --json | Parse-JsonLines
if ($LASTEXITCODE -ne 0) { $jev | ForEach-Object { $_ | ConvertTo-Json -Compress }; throw "allocate --apply -> $LASTEXITCODE" }
$plan = Assert-AllocPlan $jev[0] $disk $dNum $cNum $size $true
Assert-RunEvents $jev 4
# the copy covers at most the moves' lengths: NTFS free clusters are skipped (#31)
$want = [int64]($plan.steps | Where-Object kind -eq 'move' | Measure-Object length -Sum).Sum
$last = @($jev | Where-Object event -eq 'progress')[-1]
if ($last.overall_total -le 0 -or $last.overall_total -gt $want) { throw "overall_total $($last.overall_total), want 1..$want" }
$jdoc = & $exe journal --journal $jnl --json | ConvertFrom-Json
if ($jdoc.exists) { throw "journal left after a clean run" }
$expect.dOff += $size; $expect.dLen -= $size; $expect.rOff += $size; $expect.cLen += $size
Assert-Layout $disk $cNum $recNum $dNum $expect
Assert-Hashes $before
PM list $disk
Write-Host "round 1 (clean apply) ok"

# ---------- refusals (read-only; safe after round 1 too) ----------
$jev = & $exe allocate $disk --from $cNum --to $dNum --size $RoundMB --journal $jnl --json | Parse-JsonLines
if ($LASTEXITCODE -eq 0) { throw "reversed from/to accepted" }
if ($jev[-1].event -ne 'error' -or -not @($jev[0].checks | Where-Object status -eq 'fail')) { throw "reversed plan should fail a check" }
$jev = & $exe allocate $disk --from $dNum --to $cNum --size 123 --journal $jnl --json | Parse-JsonLines
if ($LASTEXITCODE -eq 0) { throw "non-MiB size accepted" }
if (-not @($jev[0].checks | Where-Object { $_.status -eq 'fail' -and $_.id -eq 'size' })) { throw "size check missing" }
& $exe allocate $disk --from $dNum --to $cNum --size $RoundMB --journal $jnl --json --apply 2>$null | Out-Null
if ($LASTEXITCODE -eq 0) { throw "--json --apply without --yes accepted" }
& $exe allocate 99 --from 2 --to 3 --size $RoundMB 2>$null | Out-Null
if ($LASTEXITCODE -eq 0) { throw "allocate on a nonexistent disk accepted" }
Write-Host "refusals ok"

# ---------- crash at every step boundary, then resume ----------
if (-not $SkipCrashRounds) {
    $size = [int64]$RoundMB * 1MB
    $nSteps = 4
    foreach ($n in 1..$nSteps) {
        $jev = & $exe allocate $disk --from $dNum --to $cNum --size $size --journal $jnl --apply --yes --log $log --crash-after $n --json | Parse-JsonLines
        if ($LASTEXITCODE -ne 99) { throw "crash-after ${n}: exit $LASTEXITCODE, want 99 ($($jev.event -join ','))" }
        # crashed before step n: only n-1 done-pairs were emitted
        $steps = @($jev | Where-Object event -eq 'step')
        if ($steps.Count -ne 2 * ($n - 1) -or ($jev | Where-Object { $_.event -in 'done', 'error' })) {
            throw "crash-after $n events wrong: $($jev.event -join ',')"
        }
        $jdoc = & $exe journal --journal $jnl --json | ConvertFrom-Json
        if (-not $jdoc.exists -or $jdoc.kind -ne 'alloc' -or $jdoc.done_steps -ne ($n - 1)) {
            throw "journal after crash $n wrong: $($jdoc | ConvertTo-Json -Compress)"
        }
        # while the journal exists a fresh allocate must refuse
        & $exe allocate $disk --from $dNum --to $cNum --size $size --journal $jnl --apply --yes --log $log 2>$null | Out-Null
        if ($LASTEXITCODE -eq 0) { throw "allocate with a live journal accepted" }
        # a move-resume on an alloc journal must refuse too
        & $exe move $disk $dNum --by 1M --journal $jnl --apply --yes --log $log 2>$null | Out-Null
        if ($LASTEXITCODE -eq 0) { throw "move accepted with an alloc journal" }
        # resume picks it up
        $jev = & $exe resume --journal $jnl --apply --yes --log $log --json | Parse-JsonLines
        if ($LASTEXITCODE -ne 0) { $jev | ForEach-Object { $_ | ConvertTo-Json -Compress }; throw "resume after crash $n -> $LASTEXITCODE" }
        $plan = Assert-AllocPlan $jev[0] $disk $dNum $cNum $size $true -Resume -doneSteps ($n - 1)
        Assert-RunEvents $jev $nSteps ($n)
        $expect.dOff += $size; $expect.dLen -= $size; $expect.rOff += $size; $expect.cLen += $size
        Assert-Layout $disk $cNum $recNum $dNum $expect
        Assert-Hashes $before
        Write-Host "crash at step $n + resume ok"
    }

    # ---------- crash inside a move's copy loop ----------
    $jev = & $exe allocate $disk --from $dNum --to $cNum --size $size --journal $jnl --apply --yes --log $log --crash-chunks 2 --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 99) { throw "crash-chunks: exit $LASTEXITCODE, want 99" }
    $jdoc = & $exe journal --journal $jnl --json | ConvertFrom-Json
    if (-not $jdoc.exists -or $jdoc.kind -ne 'alloc' -or $jdoc.done_steps -ne 1 -or
        -not $jdoc.inner -or $jdoc.inner.phase -ne 'copy' -or $jdoc.inner.done -le 0) {
        throw "inner journal after chunk crash wrong: $($jdoc | ConvertTo-Json -Compress)"
    }
    Write-Host "--- mid-move crash journal:"; PM journal --journal $jnl
    $jev = & $exe resume --journal $jnl --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "resume after chunk crash -> $LASTEXITCODE" }
    Assert-RunEvents $jev 4 2
    $expect.dOff += $size; $expect.dLen -= $size; $expect.rOff += $size; $expect.cLen += $size
    Assert-Layout $disk $cNum $recNum $dNum $expect
    Assert-Hashes $before
    Write-Host "crash inside a move + resume ok"
}

# verify filesystems once more
foreach ($d in 'R', 'S') { chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー' }
Get-Volume -DriveLetter R, S | Format-Table DriveLetter, FileSystemLabel, @{n = 'SizeMB'; e = { [int]($_.Size / 1MB) } } -Auto
Assert-Hashes $before
Write-Host "PASS: all $($before.Count) files intact, allocate + crash/resume verified"
