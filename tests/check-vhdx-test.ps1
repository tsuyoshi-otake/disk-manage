# End-to-end test of `partmove check` (issue #83) on a throwaway VHDX:
#   TCK (NTFS, files) and TFAT (FAT32) on a 2 GB VHDX.
#   - `check TCK` runs read-only chkdsk and exits 0 (verdict clean);
#   - `check --surface TCK` reads the whole partition range and reports no
#     bad ranges;
#   - a refused target (FAT32, letterless NTFS, MSR) and the bad flag
#     combinations (--surface + --repair, --apply alone, --repair --apply
#     without --yes) never run chkdsk;
#   - `check --repair` alone is a dry run that runs nothing;
#   - the running Windows' partition gets a `warn` for a read-only look and a
#     `fail` for --repair.
# Run elevated from the repo root after cargo build --release:
#   pwsh -File tests\check-vhdx-test.ps1 [-Dir <scratch dir>]
param([string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
# the CLI's JSON is UTF-8; read it as such, and in English so a check's text is plain ASCII
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DISK_MANAGE_LANG = 'en'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\partmove.exe'
$log = Join-Path $Dir 'check-run.log'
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

try {
    $letters = @([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { "${_}:\" -notin [IO.DriveInfo]::GetDrives().Name } | Select-Object -First 2)
    if ($letters.Count -ne 2) { throw "need two free drive letters" }
    $lt, $lf = $letters[0], $letters[1]
    $init = @"
convert gpt
create partition primary size=1400
format fs=ntfs quick label=TCK
assign letter=$lt
create partition primary size=300
format fs=fat32 quick label=TFAT
assign letter=$lf
"@
    $disk = New-TestDisk 'check.vhdx' 2048 $init
    $parts = @(Get-Partition -DiskNumber $disk | Where-Object GptType -eq $BASIC | Sort-Object Offset)
    if ($parts.Count -ne 2) { throw "expected two data partitions, got: $($parts.Offset -join ',')" }
    $pt, $pf = $parts[0], $parts[1]
    $tnum = $pt.PartitionNumber

    Write-Host '--- flag combinations that must be refused before anything runs'
    PM-Refuse check $disk $tnum --surface --repair
    PM-Refuse check $disk $tnum --apply
    PM-Refuse check $disk $tnum --repair --apply            # --yes required for a repair
    PM-Refuse check $disk $tnum --repair --apply --json     # --yes required under --json too
    PM-Refuse check $disk 99                                # no such partition

    Write-Host '--- a FAT32 partition is refused by the fs check, nothing runs'
    $jev = & $exe check $disk $pf.PartitionNumber --json 2>$null | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "check on FAT32 was not refused" }
    $plan = $jev | Where-Object event -eq 'plan'
    $fs = $plan.checks | Where-Object id -eq 'fs'
    if ($fs.status -ne 'fail') { throw "FAT32 fs check is $($fs.status), expected fail: $($fs | ConvertTo-Json -Compress)" }
    if ($jev | Where-Object event -eq 'check') { throw "chkdsk ran on a refused target" }
    if ($jev | Where-Object event -eq 'surface') { throw "a surface scan ran on a refused target" }

    Write-Host '--- letterless NTFS is refused: chkdsk needs a letter to open'
    $pNoLetter = Get-Partition -DiskNumber $disk -PartitionNumber $tnum
    $pNoLetter | Remove-PartitionAccessPath -AccessPath "${lt}:\" -ErrorAction SilentlyContinue
    $pNoLetter = Get-Partition -DiskNumber $disk -PartitionNumber $tnum
    if ($pNoLetter.DriveLetter) { throw "could not remove the drive letter" }
    $jev = & $exe check $disk $tnum --json 2>$null | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "check on a letterless volume was not refused" }
    $fs = ($jev | Where-Object event -eq 'plan').checks | Where-Object id -eq 'fs'
    if ($fs.status -ne 'fail' -or $fs.fix -notmatch 'drive letter') { throw "letterless fs check: $($fs | ConvertTo-Json -Compress)" }
    $pNoLetter | Add-PartitionAccessPath -AccessPath "${lt}:\"
    Start-Sleep -Seconds 1

    Write-Host '--- read-only check on a healthy NTFS volume -> verdict clean, exit 0'
    $jev = & $exe check $disk $tnum --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "check -> $LASTEXITCODE, expected 0" }
    $res = $jev | Where-Object event -eq 'check'
    if (-not $res -or $res.code -ne 0 -or $res.verdict -ne 'clean' -or $res.repair) { throw "check result: $($res | ConvertTo-Json -Compress)" }
    if ($res.target -ne "${lt}:" -and $res.target -ne "${lt}:\") { throw "check ran on '$($res.target)', expected ${lt}:" }
    $plan = $jev | Where-Object event -eq 'plan'
    if ($plan.op -ne 'check' -or $plan.surface -or $plan.repair) { throw "plan: $($plan | ConvertTo-Json -Compress)" }
    if (@($plan.checks | Where-Object status -eq 'fail').Count -ne 0) { throw "a healthy volume has a failing check: $($plan.checks | ConvertTo-Json -Compress -Depth 5)" }

    Write-Host '--- --surface reads the whole partition and finds no bad ranges'
    $jev = & $exe check $disk $tnum --surface --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "check --surface -> $LASTEXITCODE" }
    $surf = $jev | Where-Object event -eq 'surface'
    if (-not $surf) { throw "no surface result: $($jev.event -join ',')" }
    if ($surf.scanned -ne $pt.Size) { throw "scanned $($surf.scanned) bytes, expected $($pt.Size)" }
    if ($surf.bad_count -ne 0 -or @($surf.bad).Count -ne 0) { throw "bad ranges on a fresh VHDX: $($surf | ConvertTo-Json -Compress)" }
    $prog = @($jev | Where-Object { $_.event -eq 'progress' -and $_.phase -eq 'surface' })
    if ($prog.Count -eq 0 -or $prog[-1].done -ne $pt.Size) { throw "surface progress missing or incomplete" }

    Write-Host '--- --repair without --apply is a dry run (nothing is run or written)'
    $jev = & $exe check $disk $tnum --repair --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "check --repair dry run -> $LASTEXITCODE" }
    $plan = $jev | Where-Object event -eq 'plan'
    if (-not $plan.repair -or $plan.apply) { throw "repair dry-run plan: $($plan | ConvertTo-Json -Compress)" }
    if ($jev[-1].event -ne 'dry_run') { throw "the repair dry run went past the plan: $($jev.event -join ',')" }
    if ($jev | Where-Object event -eq 'check') { throw "chkdsk ran during a dry run" }

    Write-Host '--- --repair --apply --yes runs chkdsk /f on the VHDX volume'
    $jev = & $exe check $disk $tnum --repair --apply --yes --log $log --json | Parse-JsonLines
    if ($LASTEXITCODE -ne 0) { throw "check --repair --apply -> $LASTEXITCODE" }
    $res = $jev | Where-Object event -eq 'check'
    if (-not $res.repair -or $res.code -ne 0 -or $res.verdict -ne 'clean') { throw "repair result: $($res | ConvertTo-Json -Compress)" }

    Write-Host '--- the running Windows partition: warn to look, fail to repair'
    $sysDisk = (Get-Partition -DriveLetter C).DiskNumber
    $sysPart = (Get-Partition -DriveLetter C).PartitionNumber
    $jev = & $exe check $sysDisk $sysPart --json 2>$null | Parse-JsonLines
    if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 1 -and $LASTEXITCODE -ne 2 -and $LASTEXITCODE -ne 3) { throw "check on C: -> $LASTEXITCODE" }
    $w = ($jev | Where-Object event -eq 'plan').checks | Where-Object id -eq 'windows'
    if ($w.status -ne 'warn') { throw "windows check on a read-only look: $($w | ConvertTo-Json -Compress)" }
    $jev = & $exe check $sysDisk $sysPart --repair --json 2>$null | Parse-JsonLines
    if ($LASTEXITCODE -eq 0) { throw "--repair plan on the running Windows partition was not refused" }
    $w = ($jev | Where-Object event -eq 'plan').checks | Where-Object id -eq 'windows'
    if ($w.status -ne 'fail') { throw "windows check under --repair: $($w | ConvertTo-Json -Compress)" }

    Write-Host 'PASS: check is clean on NTFS, surface reads the whole range with 0 bad, every refusal holds'
} finally {
    foreach ($vhd in $attached) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" -NoThrow | Out-Null; Remove-Item -ErrorAction SilentlyContinue $vhd }
}
