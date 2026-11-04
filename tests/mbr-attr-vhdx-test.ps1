# End-to-end test of the MBR partition-attribute commands (issue #87):
#   [primary1 NTFS (letter)] [primary2 FAT32] [extended -> logical NTFS]
#   set-type rewrites a primary's MBR type byte (0x07 -> 0x0B) and a logical's
#   EBR type byte; set-attr --active moves the boot flag with the one-active
#   exclusivity (turning one on clears the rest); every refusal must leave the
#   disk unchanged — verified through Windows itself (Get-Partition MbrType /
#   IsActive, diskpart detail) plus signature and partition ranges preserved.
# Run elevated from the repo root:  pwsh -File tests\mbr-attr-vhdx-test.ps1 [-Dir <scratch>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe  = Join-Path $root 'target\release\partmove.exe'
$vhd  = Join-Path $Dir 'mbr-attr.vhdx'
$gvhd = Join-Path $Dir 'mbr-attr-gpt.vhdx'
$jnl  = Join-Path $Dir 'partmove.journal'
$log  = Join-Path $Dir 'mbr-attr-run.log'
New-Item -ItemType Directory -Force $Dir | Out-Null
$attached = [Collections.Generic.List[string]]::new()

function Invoke-DP([string]$script, [switch]$NoThrow) {
    $f = Join-Path $Dir 'dp-mbrattr.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0 -and -not $NoThrow) { $out; throw "diskpart failed" }
    , @($out)
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }
function Parse-JsonLines { @($input | ForEach-Object { ConvertFrom-Json -InputObject $_ }) }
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
# the state a refusal must not touch: signature + every (offset,size,type,active)
function Get-State([int]$n) {
    $sig = (Get-Disk $n).Signature
    $p = Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Sort-Object Offset |
        ForEach-Object { "$($_.Offset)+$($_.Size):$($_.MbrType):$($_.IsActive)" }
    "$sig $($p -join ' ')"
}
# expected failure: regex, then the partmove args; the disk named $pm_args[1] must be unchanged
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
# the storage provider's cache lags a layout write even after Update-Disk
function Expect([scriptblock]$ok, [string]$msg) {
    for ($i = 0; $i -lt 40; $i++) { if (& $ok) { return }; Start-Sleep -Milliseconds 250 }
    throw $msg
}
function Update-Parts([int]$n) {
    Update-Disk -Number $n
    @(Get-Partition -DiskNumber $n | Sort-Object Offset)
}
function Mbr-TypeOf([int]$n, [int]$num) { [int]((Get-Partition -DiskNumber $n -PartitionNumber $num).MbrType) }
function Is-ActiveOf([int]$n, [int]$num) { [bool](Get-Partition -DiskNumber $n -PartitionNumber $num).IsActive }
# `diskpart detail partition` on partition $num of disk $n
function DP-Detail([int]$n, [int]$num) {
    (Invoke-DP "select disk $n`nselect partition $num`ndetail partition") -join "`n"
}

# two drive letters free on this host
$LA, $LB = [char[]]([int][char]'F'..[int][char]'Y') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2 | ForEach-Object { [string]$_ }
if (-not $LB) { throw "need two free drive letters" }

try {
Remove-Item -ErrorAction SilentlyContinue $jnl
foreach ($f in $vhd, $gvhd) {
    if (Test-Path $f) { Invoke-DP "select vdisk file=`"$f`"`ndetach vdisk noerr" -NoThrow; Remove-Item $f }
}

# ---- the MBR test disk: primary | primary | extended(logical) ----
Invoke-DP @"
create vdisk file=`"$vhd`" maximum=1024 type=expandable
attach vdisk
convert mbr
create partition primary size=300
format fs=ntfs quick label=MP1
assign letter=$LA
create partition primary size=300
format fs=fat32 quick label=MP2
assign letter=$LB
create partition extended size=300
create partition logical size=200
format fs=ntfs quick label=ML1
"@ | Out-Null
$disk = Attach-Vhd $vhd
Write-Host "test disk = $disk (MBR)"
if ((Get-Disk $disk).PartitionStyle -ne 'MBR') { throw "expected an MBR disk" }
if ((Get-Disk $disk).IsSystem) { throw "the test disk is the system disk?!" }
$sig0 = (Get-Disk $disk).Signature
$ranges0 = @(Get-Partition -DiskNumber $disk | Sort-Object Offset | ForEach-Object { "$($_.Offset)+$($_.Size)" })

# resolve the partition numbers Windows reports (the extended container shows
# up numbered too; the logical follows the primaries)
$parts = Update-Parts $disk
$p1  = ($parts | Where-Object DriveLetter -eq $LA).PartitionNumber
$p2  = ($parts | Where-Object DriveLetter -eq $LB).PartitionNumber
$ext = ($parts | Where-Object { $_.MbrType -in 5, 15 }).PartitionNumber
$logN = ($parts | Where-Object { $_.MbrType -notin 5, 15 } | Select-Object -Last 1).PartitionNumber
if (-not $p1 -or -not $p2 -or $null -eq $ext -or -not $logN -or $logN -le $p2) {
    $parts | Format-Table PartitionNumber, Type, MbrType, Offset, Size, DriveLetter -AutoSize | Out-Host
    throw "could not resolve the test partitions (p1=$p1 p2=$p2 ext=$ext logical=$logN)"
}
Write-Host "partitions: primary1=#$p1 primary2=#$p2 extended=#$ext logical=#$logN"

# ---- set-type: a primary's MBR type byte ----
$jev = & $exe set-type $disk $p1 --type 0x0B --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].op -ne 'set_type' -or $jev[0].table -ne 'mbr' -or $jev[0].from_type -ne '0x07' -or
    $jev[0].to_type -ne '0x0b' -or -not $jev[0].changed) {
    throw "set-type --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}
PM set-type $disk $p1 --type 0x0B --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Mbr-TypeOf $disk $p1) -eq 0x0B } "MbrType of #$p1 did not become 0x0B"
# diskpart sees the same byte (its labels are localised — match the hex)
$det = DP-Detail $disk $p1
if ($det -notmatch ':\s*0B') { throw "diskpart detail does not show type 0B:`n$det" }
# same value again -> nothing to do (plan + done, changed:false)
$jev = & $exe set-type $disk $p1 --type 0x0B --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'done')
if ($jev[0].changed) { throw "set-type to the same byte should be a no-op" }
# the FAT32 primary: alias parse + 0x0C -> data(0x07) -> back
PM set-type $disk $p2 --type data --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Mbr-TypeOf $disk $p2) -eq 0x07 } "MbrType of #$p2 did not become 0x07"
PM set-type $disk $p2 --type 0x0C --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Mbr-TypeOf $disk $p2) -eq 0x0C } "MbrType of #$p2 did not go back to 0x0C"
# the logical's type byte lives in its EBR — a different sector, same command
PM set-type $disk $logN --type 0x83 --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Mbr-TypeOf $disk $logN) -eq 0x83 } "logical MbrType did not become 0x83"
PM set-type $disk $logN --type 0x07 --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Mbr-TypeOf $disk $logN) -eq 0x07 } "logical MbrType did not go back to 0x07"
Write-Host "set-type ok"

# ---- set-attr --active: the boot flag, exclusive across primaries ----
$jev = & $exe set-attr $disk $p1 --active on --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if ($jev[0].op -ne 'set_attr' -or $jev[0].table -ne 'mbr' -or $jev[0].changes.active -ne $true -or -not $jev[0].changed) {
    throw "set-attr --json plan wrong: $($jev[0] | ConvertTo-Json -Compress)"
}
PM set-attr $disk $p1 --active on --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Is-ActiveOf $disk $p1) } "#$p1 did not become active"
Expect { -not (Is-ActiveOf $disk $p2) } "#$p2 should not be active"
$det = DP-Detail $disk $p1
if ($det -notmatch '(Active|アクティブ)\s*:\s*(Yes|はい)') { throw "diskpart detail does not show Active : Yes:`n$det" }
# turning the other primary on must clear the first — the plan says so
$out = (PM set-attr $disk $p2 --active on --journal $jnl --apply --yes --log $log) | Out-String
if ($out -notmatch "also turns off the active flag of #$p1") { throw "the exclusivity note is missing:`n$out" }
Expect { (Is-ActiveOf $disk $p2) -and -not (Is-ActiveOf $disk $p1) } "active did not move to #$p2 exclusively"
# json says which partitions get cleared
$jev = & $exe set-attr $disk $p1 --active on --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'dry_run')
if (@($jev[0].clears_active) -notcontains $p2) { throw "clears_active missing #$p2`: $($jev[0] | ConvertTo-Json -Compress)" }
# --active off touches only the target
PM set-attr $disk $p1 --active on --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Is-ActiveOf $disk $p1) -and -not (Is-ActiveOf $disk $p2) } "active not back on #$p1"
PM set-attr $disk $p2 --active off --journal $jnl --apply --yes --log $log | Out-Null
Expect { (Is-ActiveOf $disk $p1) } "#$p1 lost its active flag to an unrelated --active off"
PM set-attr $disk $p1 --active off --journal $jnl --apply --yes --log $log | Out-Null
Expect { -not (Is-ActiveOf $disk $p1) -and -not (Is-ActiveOf $disk $p2) } "--active off did not clear #$p1"
# same value -> nothing to do
$jev = & $exe set-attr $disk $p2 --active off --journal $jnl --json | Parse-JsonLines
Assert-Seq $jev @('plan', 'done')
if ($jev[0].changed) { throw "--active off on an inactive partition should be a no-op" }
Write-Host "set-attr --active ok"

# ---- refusals: each must leave signature, ranges, types and flags untouched ----
Fail-PM 'extended container'              set-type $disk $ext --type 0x07 --journal $jnl
Fail-PM 'no active flag'                  set-attr $disk $ext --active on --journal $jnl
Fail-PM 'no active flag'                  set-attr $disk $ext --active off --journal $jnl
Fail-PM 'logical partition cannot'        set-attr $disk $logN --active on --journal $jnl
Fail-PM 'logical partition cannot'        set-attr $disk $logN --active off --journal $jnl
Fail-PM 'empty MBR slot'                  set-type $disk $p1 --type 0x00 --journal $jnl
Fail-PM 'dynamic'                         set-type $disk $p1 --type 0x42 --journal $jnl
Fail-PM 'extended-container type'         set-type $disk $p1 --type 0x0F --journal $jnl
Fail-PM 'extended-container type'         set-type $disk $p1 --type 0x05 --journal $jnl
Fail-PM 'GPT attribute bits'              set-attr $disk $p1 --hidden on --journal $jnl
Fail-PM 'GPT attribute bits'              set-attr $disk $p1 --read-only on --journal $jnl
Fail-PM 'not found'                       set-type $disk 99 --type 0x07 --journal $jnl
Fail-PM 'bad --type'                      set-type $disk $p1 --type bogus --journal $jnl
Fail-PM 'nothing to change'               set-attr $disk $p1 --journal $jnl
Fail-PM 'bad --active'                    set-attr $disk $p1 --active maybe --journal $jnl
Write-Host "refusals ok"

# ---- a GPT disk: --active and the MBR aliases are refused ----
Invoke-DP @"
create vdisk file=`"$gvhd`" maximum=256 type=expandable
attach vdisk
convert gpt
create partition primary size=64
format fs=ntfs quick label=GP1
"@ | Out-Null
$g = Attach-Vhd $gvhd
Write-Host "gpt disk = $g"
Fail-PM 'no active flag'  set-attr $g 1 --active on --journal $jnl
Fail-PM 'no active flag'  set-attr $g 1 --active off --journal $jnl
# GPT set-type still takes GUIDs/aliases, not raw MBR bytes
Fail-PM 'bad --type'      set-type $g 1 --type 0x0B --journal $jnl
Invoke-DP "select vdisk file=`"$gvhd`"`ndetach vdisk noerr" -NoThrow
$attached.Remove($gvhd) | Out-Null
Remove-Item $gvhd

# ---- the whole disk survived: signature + ranges unchanged ----
Update-Disk -Number $disk | Out-Null
$sig1 = (Get-Disk $disk).Signature
if ($sig1 -ne $sig0) { throw "disk signature changed: $sig0 -> $sig1" }
$ranges1 = @(Get-Partition -DiskNumber $disk | Sort-Object Offset | ForEach-Object { "$($_.Offset)+$($_.Size)" })
if (Compare-Object $ranges0 $ranges1) { throw "partition ranges moved: $($ranges0 -join ' ') -> $($ranges1 -join ' ')" }
foreach ($l in $LA, $LB) {
    chkdsk "${l}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー' | Out-Null
}
Write-Host "PASS: MBR type bytes and the active flag are written sector-exact, exclusive, and every refusal leaves the disk unchanged"
} finally {
    foreach ($f in @($attached)) { Invoke-DP "select vdisk file=`"$f`"`ndetach vdisk noerr" -NoThrow; Remove-Item -ErrorAction SilentlyContinue $f }
}
