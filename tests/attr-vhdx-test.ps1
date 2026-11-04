# End-to-end test of the partition-attribute commands on a throwaway VHDX:
#   [data1 NTFS (W:)] [msr] [recov, attrs 0x8000000000000001] [fat32 (X:)] [odd, off-MiB start]
# letter/label/set-type/set-attr/align-check each get a dry run, an --apply, a read-back
# through Windows itself (Get-Partition / Get-Volume), plus the refusals (protected
# partitions, MOVING type, bad labels, taken letter, MBR, system disk, live journal) —
# a refusal must leave the disk state unchanged, like refuse-vhdx-test.ps1 checks.
# Run elevated from the repo root:  pwsh -File tests\attr-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env_ = $Dir # scratch VHDXs live off the system disk
$vhd  = Join-Path $env_ 'attr.vhdx'
$mbrv = Join-Path $env_ 'attr-mbr.vhdx'
$exe  = Join-Path $root 'target\release\partmove.exe'
$jnl  = Join-Path $env_ 'partmove.journal'
$log  = Join-Path $env_ 'run.log' # --apply run log, kept with the test files
$MOVING = '7061726d-6f76-4500-8000-6d6f76696e67'
# type GUIDs; T_ because PowerShell names are case-insensitive ($recov/$msr below are partition numbers)
$T_RECOV  = '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'
$T_BASIC  = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'
$T_MSR    = '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'
New-Item -ItemType Directory -Force $env_ | Out-Null
$attached = [Collections.Generic.List[string]]::new()

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $env_ 'dp-attr.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }
# the partition state a refusal must not touch (type, position, letter, attr flags)
function Get-State([int]$n) {
    $p = Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Sort-Object Offset |
        ForEach-Object { "$($_.Offset)+$($_.Size):$($_.GptType)$($_.MbrType):$($_.DriveLetter):$($_.IsHidden)$($_.IsReadOnly)$($_.NoDefaultDriveLetter)" }
    "$((Get-Disk $n).PartitionStyle) $($p -join ' ')"
}
# expected failure: first arg the regex to match in the output, then the partmove args
# (no declared parameters, like PM: `--foo` switches must reach $args verbatim).
# The disk named in the args (always $pm_args[1]) must be unchanged afterwards.
function Fail-PM {
    $want = $args[0]
    $pm_args = $args[1..($args.Count - 1)]
    $before = Get-State ([int]$pm_args[1])
    $out = & $exe @pm_args 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0) { throw "partmove $($pm_args -join ' ') unexpectedly succeeded" }
    if ($want -and $out -notmatch $want) { throw "partmove $($pm_args -join ' ') failed without /$want/: $out" }
    if ((Get-State ([int]$pm_args[1])) -ne $before) { throw "the refusal changed disk $($pm_args[1]): $before" }
    $out
}
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
# exactly these events, in this order
function Assert-Seq($ev, [string[]]$want) {
    if ($ev.Count -ne $want.Count) { throw "expected events [$($want -join ',')], got [$($ev.event -join ',')]" }
    for ($i = 0; $i -lt $want.Count; $i++) { if ($ev[$i].event -ne $want[$i]) { throw "event $i is $($ev[$i].event), want $($want[$i])" } }
}
# number of the disk the VHDX file is, after checking that number really is that file
function Attach-Vhd([string]$vhd) {
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) { throw "disk $($d.Number) is not $vhd" }
    $attached.Add($vhd)
    $d.Number
}
# one partition's row of `list --json`
function JPart($n) {
    $jdoc = & $exe list $disk --json | ConvertFrom-Json
    @($jdoc.disk.partitions | Where-Object number -eq $n)[0]
}
function Attrs($n) { (JPart $n).attrs }
# Get-Partition answers from the storage provider's cache, which lags a layout write even
# after Update-Disk: wait until it agrees with what partmove reads from the disk itself
# (type; for data partitions also hidden bit 62 / no-drive-letter bit 63 — Windows reports
# its own IsHidden for MSR/recovery regardless of the bits)
# retry a check while the cache catches up; `Settle` alone is not enough because a
# per-partition Get-Partition query lags separately from the disk-wide one
function Expect([scriptblock]$ok, [string]$msg) {
    for ($i = 0; $i -lt 40; $i++) { if (& $ok) { return }; Start-Sleep -Milliseconds 250 }
    throw $msg
}
function Settle {
    $want = (& $exe list $disk --json | ConvertFrom-Json).disk.partitions | ForEach-Object {
        $a = [Convert]::ToUInt64($_.attrs.Substring(2), 16)
        $bits = if ("{$($_.type_guid)}" -eq $T_BASIC) { " $(($a -shr 62) -band 1) $(($a -shr 63) -band 1)" } else { '' }
        "$($_.number) {$($_.type_guid)}$bits"
    }
    for ($i = 0; $i -lt 40; $i++) {
        Update-Disk -Number $disk
        $have = Get-Partition -DiskNumber $disk | ForEach-Object {
            $bits = if ($_.GptType -eq $T_BASIC) { " $([int]$_.IsHidden) $([int][bool]$_.NoDefaultDriveLetter)" } else { '' }
            "$($_.PartitionNumber) $($_.GptType)$bits"
        }
        if (-not (Compare-Object @($want) @($have))) { return }
        Start-Sleep -Milliseconds 250
    }
    throw "Get-Partition never caught up: want [$($want -join '; ')], have [$($have -join '; ')]"
}

# three drive letters free on this host (fixed ones like X: may be real drives here)
$LA, $LB, $LC = [char[]]([int][char]'F'..[int][char]'Y') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 3 | ForEach-Object { [string]$_ }
if (-not $LC) { throw "need three free drive letters" }

try {
# ---- fresh GPT VHDX: data NTFS | msr | recovery (with attrs) | fat32 | odd offset ----
Remove-Item -ErrorAction SilentlyContinue $jnl
foreach ($f in $vhd, $mbrv) {
    if (Test-Path $f) { Invoke-DP "select vdisk file=`"$f`"`ndetach vdisk noerr" -NoThrow; Remove-Item $f }
}
Invoke-DP @"
create vdisk file=`"$vhd`" maximum=2048 type=expandable
attach vdisk
convert gpt
create partition primary size=400
format fs=ntfs quick label=DATA1
assign letter=$LA
create partition msr size=16
create partition primary size=200
format fs=ntfs quick label=REC1
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
create partition primary size=200
format fs=fat32 quick label=FATVOL
assign letter=$LB
"@
$disk = Attach-Vhd $vhd
Write-Host "test disk = $disk"
if ((Get-Disk $disk).IsSystem) { throw "the test disk is the system disk?!" }
# the misaligned one: start = 904 MiB + 64 KiB, i.e. off a 1 MiB boundary by 64 KiB
# (still on a 4 KiB one); a free gap before it so `move` can slide it down
$oddStart = 904MB + 64KB
$odd = New-Partition -DiskNumber $disk -Size 200MB -Offset $oddStart -AssignDriveLetter:$false
if ($odd.Offset % 1MB -eq 0) { throw "could not create a misaligned partition (offset $($odd.Offset))" }

$parts = Get-Partition -DiskNumber $disk
$d1    = ($parts | Where-Object DriveLetter -eq $LA).PartitionNumber
# `convert gpt` already made an MSR at the front (LBA 34 on a small disk): take the one created above
$msr   = ($parts | Where-Object GptType -eq $T_MSR | Sort-Object Offset | Select-Object -Last 1).PartitionNumber
$recov = ($parts | Where-Object GptType -eq $T_RECOV).PartitionNumber
$fat   = ($parts | Where-Object DriveLetter -eq $LB).PartitionNumber
$oddN  = $odd.PartitionNumber
Write-Host "partitions: data1=#$d1 msr=#$msr recov=#$recov fat=#$fat odd=#$oddN"
foreach ($n in $d1, $msr, $recov, $fat, $oddN) { if (-not $n) { throw "a test partition is missing" } }

# ---- list: the richer output ----
$listOut = (PM list $disk) | Out-String
foreach ($want in "${LA}:\", 'NTFS', 'FAT32', 'attrs:required,no_automount') {
    if ($listOut -notmatch [regex]::Escape($want)) { throw "list is missing '$want':`n$listOut" }
}
$j = JPart $d1
if ($j.volume.letters -notcontains "${LA}:" -or $j.volume.fs -ne 'NTFS' -or $j.volume.label -ne 'DATA1' -or
    -not $j.volume.capacity -or $j.attrs -ne '0x0000000000000000') { throw "list --json part #$d1 wrong: $($j | ConvertTo-Json -Compress)" }
if ((Attrs $recov) -ne '0x8000000000000001') { throw "list --json recov.attrs: $(Attrs $recov)" }

# ---- align-check: reports the odd partition and the move that would fix it ----
$adoc = & $exe align-check $disk --json | ConvertFrom-Json
# the odd partition, plus the front MSR `convert gpt` may have put at LBA 34
$wantOff = @($parts | Where-Object { $_.Offset % 1MB -ne 0 }).Count
if ($adoc.misaligned -ne $wantOff) { throw "align-check misaligned=$($adoc.misaligned), want $wantOff" }
$ao = @($adoc.parts | Where-Object number -eq $oddN)[0]
if ($ao.start -ne $oddStart -or $ao.off_mib -ne ($oddStart % 1MB) -or $ao.off_4k -ne 0 -or
    $ao.fix_to -ne ($oddStart - ($oddStart % 1MB))) {
    throw "align-check entry wrong: $($ao | ConvertTo-Json -Compress)"
}
$txt = (PM align-check $disk) | Out-String
if ($txt -notmatch "partmove move $disk $oddN --to $($ao.fix_to)") { throw "align-check text has no move suggestion:`n$txt" }
Write-Host "list + align-check ok"

# ---- letter ----
$jev = & $exe letter $disk $d1 --set $LC --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].op -ne 'letter' -or $jev[0].action -ne 'set' -or $jev[0].letter -ne "${LC}:" -or -not $jev[0].changed) {
    throw "letter --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}
$jev = & $exe letter $disk $d1 --set $LC --journal $jnl --apply --yes --log $log --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'done')
if ((Get-Partition -DiskNumber $disk -PartitionNumber $d1).DriveLetter -ne $LC) { throw "--set $LC did not stick" }
# setting the letter it already has is a no-op: plan with changed:false, then done
$jev = & $exe letter $disk $d1 --set $LC --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'done')
if ($jev[0].changed) { throw "--set $LC again should be a no-op" }
PM letter $disk $d1 --set $LA --journal $jnl --apply --yes --log $log | Out-Null
PM letter $disk $d1 --remove --journal $jnl --apply --yes --log $log | Out-Null
if ([int][char](Get-Partition -DiskNumber $disk -PartitionNumber $d1).DriveLetter -ne 0) { throw "--remove left a letter" }
PM letter $disk $d1 --set $LA --journal $jnl --apply --yes --log $log | Out-Null
# refusals (MSR has no Windows volume; C: is already mounted on the system volume)
Fail-PM 'no Windows volume' letter $disk $msr --set Z --journal $jnl
Fail-PM 'already mounted' letter $disk $d1 --set C --journal $jnl
Fail-PM 'exactly one of --set' letter $disk $d1 --journal $jnl
Fail-PM 'exactly one of --set' letter $disk $d1 --set $LC --remove --journal $jnl
$out = & $exe letter $disk $d1 --set $LC --journal $jnl --json --apply 2>&1 | Out-String
if ($LASTEXITCODE -eq 0 -or $out -notmatch 'requires --yes') { throw "--json --apply without --yes: $out" }
$out = 'WRONG' | & $exe letter $disk $d1 --set $LC --journal $jnl --apply 2>&1 | Out-String
if ($LASTEXITCODE -eq 0 -or $out -notmatch 'not an interactive console') { throw "--apply without --yes on a pipe: $out" }
Write-Host "letter ok"

# ---- label ----
$jev = & $exe label $disk $d1 NEWTAG --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].op -ne 'label' -or $jev[0].label -ne 'NEWTAG' -or $jev[0].old_label -ne 'DATA1' -or $jev[0].fs -ne 'NTFS') {
    throw "label --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}
PM label $disk $d1 NEWTAG --journal $jnl --apply --yes --log $log | Out-Null
if ((Get-Volume -DriveLetter $LA).FileSystemLabel -ne 'NEWTAG') { throw "label did not stick" }
Fail-PM 'at most 32' label $disk $d1 ('n' * 33) --journal $jnl
Fail-PM 'at most 11' label $disk $fat ('n' * 12) --journal $jnl
PM label $disk $fat ('n' * 11) --journal $jnl --apply --yes --log $log | Out-Null
if ((Get-Volume -DriveLetter $LB).FileSystemLabel -ne 'NNNNNNNNNNN') { throw "FAT32 label did not stick" }
PM label $disk $d1 '' --journal $jnl --apply --yes --log $log | Out-Null
if ((Get-Volume -DriveLetter $LA).FileSystemLabel -ne '') { throw "empty label did not clear" }
Fail-PM 'no Windows volume|no readable filesystem' label $disk $msr X --journal $jnl
Write-Host "label ok"

# ---- set-type ----
$jev = & $exe set-type $disk $oddN --type recovery --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].op -ne 'set_type' -or $jev[0].from_name -ne 'data' -or $jev[0].to_name -ne 'recov' -or -not $jev[0].changed) {
    throw "set-type --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}
PM set-type $disk $oddN --type recovery --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Get-Partition -DiskNumber $disk -PartitionNumber $oddN).GptType -ne $T_RECOV) } "type did not become recovery"
PM set-type $disk $oddN --type data --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Get-Partition -DiskNumber $disk -PartitionNumber $oddN).GptType -ne $T_BASIC) } "type did not become data"
# a no-op: same type -> changed:false -> done without writing (a dry run emits done here)
$jev = & $exe set-type $disk $d1 --type data --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'done')
if ($jev[0].changed) { throw "set-type to the same type should be a no-op" }
# refusals: MOVING is reserved, boot machinery needs --force-system
Fail-PM 'reserved for partitions mid-move' set-type $disk $d1 --type $MOVING --journal $jnl
Fail-PM 'needs --force-system' set-type $disk $msr --type data --journal $jnl
PM set-type $disk $msr --type data --force-system --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Get-Partition -DiskNumber $disk -PartitionNumber $msr).GptType -ne $T_BASIC) } "--force-system did not retype the MSR"
PM set-type $disk $msr --type msr --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Get-Partition -DiskNumber $disk -PartitionNumber $msr).GptType -ne $T_MSR) } "MSR not restored"
Write-Host "set-type ok"

# ---- set-attr: bits 62/60/63, everything else preserved ----
$jev = & $exe set-attr $disk $d1 --hidden on --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].op -ne 'set_attr' -or $jev[0].to_attrs -ne '0x4000000000000000' -or $jev[0].changes.hidden -ne $true) {
    throw "set-attr --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}
PM set-attr $disk $d1 --hidden on --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not (-not (Get-Partition -DiskNumber $disk -PartitionNumber $d1).IsHidden) } "IsHidden not set"
if ((Attrs $d1) -ne '0x4000000000000000') { throw "attrs now $(Attrs $d1)" }
PM set-attr $disk $d1 --hidden off --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Get-Partition -DiskNumber $disk -PartitionNumber $d1).IsHidden) } "IsHidden not cleared"
# the recovery partition keeps platform-required + no-automount under a hidden toggle
PM set-attr $disk $recov --hidden on --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Attrs $recov) -ne '0xc000000000000001') } "recov attrs now $(Attrs $recov)"
PM set-attr $disk $recov --hidden off --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Attrs $recov) -ne '0x8000000000000001') } "recov attrs now $(Attrs $recov)"
# two flags in one run on the letterless odd partition
PM set-attr $disk $oddN --read-only on --no-automount on --journal $jnl --apply --yes --log $log | Out-Null
Settle
$op = Get-Partition -DiskNumber $disk -PartitionNumber $oddN
if (-not $op.IsReadOnly -or -not $op.NoDefaultDriveLetter) { throw "read-only/no-automount not set: $op" }
if ((Attrs $oddN) -ne '0x9000000000000000') { throw "odd attrs now $(Attrs $oddN)" }
PM set-attr $disk $oddN --read-only off --no-automount off --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not ((Attrs $oddN) -ne '0x0000000000000000') } "odd attrs now $(Attrs $oddN)"
# refusals
Fail-PM 'nothing to change' set-attr $disk $d1 --journal $jnl
Fail-PM 'want on|off' set-attr $disk $d1 --hidden maybe --journal $jnl
Fail-PM 'needs --force-system' set-attr $disk $msr --hidden on --journal $jnl
PM set-attr $disk $msr --hidden on --force-system --journal $jnl --apply --yes --log $log | Out-Null
Settle
Expect { -not (-not (Get-Partition -DiskNumber $disk -PartitionNumber $msr).IsHidden) } "--force-system did not hide the MSR"
PM set-attr $disk $msr --hidden off --force-system --journal $jnl --apply --yes --log $log | Out-Null
Settle
Write-Host "set-attr ok"

# ---- the align-check suggestion applied: move the odd partition onto its boundary ----
PM move $disk $oddN --to ($oddStart - ($oddStart % 1MB)) --journal $jnl --apply --yes --log $log | Out-Null
$adoc = & $exe align-check $disk --json | ConvertFrom-Json
if ($adoc.misaligned -ne $wantOff - 1) { throw "still misaligned after the fix move: $($adoc.misaligned)" }
if ((Get-Partition -DiskNumber $disk -PartitionNumber $oddN).Offset % 1MB -ne 0) { throw "move did not land on a MiB boundary" }
Write-Host "align-check + move ok"

# ---- refusals that need no write at all ----
# the running Windows' disk refuses any of these commands without --allow-system-disk
Fail-PM 'holds the running Windows' letter 0 1 --set Z --journal $jnl
Fail-PM 'holds the running Windows' set-attr 0 1 --hidden on --journal $jnl
# a live journal refuses the small writes just like a move
Set-Content -Encoding ascii $jnl "disk=1`npart_id=01234567-89ab-cdef-fedc-ba9876543210`nphase=copy`n"
try {
    Fail-PM 'journal' letter $disk $d1 --set $LC --journal $jnl
} finally { Remove-Item -ErrorAction SilentlyContinue $jnl }
# MBR disk: list/align-check/letter stay GPT-only; since #87 set-type rewrites
# the MBR type byte and set-attr knows --active (the GPT bits stay refused)
Invoke-DP "create vdisk file=`"$mbrv`" maximum=256 type=expandable`nattach vdisk`nconvert mbr`ncreate partition primary"
try {
    $mdisk = Attach-Vhd $mbrv
    Fail-PM 'MBR' list $mdisk
    Fail-PM 'MBR' align-check $mdisk
    Fail-PM 'MBR' letter $mdisk 1 --set Z --journal $jnl
    $jev = & $exe set-type $mdisk 1 --type 0x0B --journal $jnl --json | Parse-JsonLines
    Assert-Seq $jev @('plan', 'dry_run')
    if ($jev[0].table -ne 'mbr') { throw "MBR set-type plan wrong: $($jev[0] | ConvertTo-Json -Compress)" }
    Fail-PM 'GPT attribute bits' set-attr $mdisk 1 --hidden on --journal $jnl
} finally {
    Invoke-DP "select vdisk file=`"$mbrv`"`ndetach vdisk noerr" -NoThrow
    $attached.Remove($mbrv) | Out-Null
    Remove-Item $mbrv
}
Write-Host "refusals ok"
Write-Host "PASS"
} finally {
    foreach ($f in @($attached)) { Invoke-DP "select vdisk file=`"$f`"`ndetach vdisk noerr" -NoThrow; Remove-Item -ErrorAction SilentlyContinue $f }
}
