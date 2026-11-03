# Scheduled backups (issue #85) on the existing preos-test VM
# (X:\Virtual Machines\preos-test — the Windows 11 + Data partition machine
# built by tests\vmware\preos-test.ps1). payload refreshes partmove.exe and the
# guest scripts in C:\ssdtest while the disk is attached, then sched boots the
# VM once: tests\vmware\schedule-guest.ps1 runs the whole flow as SYSTEM —
# add from the uninstalled exe refused, add from Program Files, task XML +
# protected DACL inspected, the task itself fires at its minute, the image's
# own DACL is SYSTEM/Administrators-only, a manual /Run makes an incremental,
# `schedule list` shows last, another /Run makes a full that retires the old
# chain, unrelated/corrupt files survive, a prefix-twin definition never
# collides, image-info --verify, restore --new onto a guest VHD with hash
# compare, a Users-write ACL gets the run refused, dead GUIDs fail cleanly,
# and remove leaves the images. COM1 lands in
# <Dir>\serial-sched.log as `guest | ...`.
#
# Elevated, from the repo root:  pwsh -File tests\vmware\schedule-test.ps1 [-Stage payload,sched]
#   payload: rebuild partmove.exe (static CRT) + refresh C:\ssdtest on the disk
#   sched:   boot the VM; schedule-guest.ps1 does a-i, prints 'PHASE sched OK', powers off
param(
    [string]$Dir = 'X:\Virtual Machines\preos-test',
    [ValidateSet('all', 'payload', 'sched')] [string[]]$Stage = 'all',
    [int]$TimeoutMin = 60,
    [int]$MemMB = 2560
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$vmw = 'C:\Program Files (x86)\VMware\VMware Workstation'
$vmrun = Join-Path $vmw 'vmrun.exe'
$vhd = Join-Path $Dir 'source.vhd'
$vmx = Join-Path $Dir 'preos-test.vmx'
$tag = Join-Path $Dir '.preos-test'
$exe = "$repo\target\guest\release\partmove.exe"

function Invoke-DP([string]$script) {
    $f = Join-Path $env:TEMP 'schedtest-dp.txt'
    Set-Content -Encoding ascii $f $script
    foreach ($try in 1..3) {
        $out = diskpart /s $f
        if ($LASTEXITCODE -eq 0) { return }
        if ("$out".Trim() -and "$out" -notmatch 'semaphore|セマフォ') { break }
        Write-Host "diskpart failed without a reason (try $try); retrying in 15 s"
        Start-Sleep 15
    }
    $out; throw "diskpart failed"
}
function Exec([string]$exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $args failed (exit $LASTEXITCODE)" }
}
function Test-Running { [bool]((& $vmrun -T ws list) -match [regex]::Escape($vmx)) }
function Get-AvailMB { [int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB) }
function Assert-HostMemory([int]$needMB) {
    $heavy = Get-CimInstance Win32_Process | Where-Object {
        $_.Name -eq 'cargo-mutants.exe' -or
        ($_.Name -eq 'vmware-vmx.exe' -and $_.CommandLine -notlike "*$vmx*")
    }
    if ($heavy) { throw "refusing to start next to $(($heavy.Name | Sort-Object -Unique) -join ', '): the host runs out of memory" }
    $avail = Get-AvailMB
    if ($avail -lt $needMB) { throw "only $avail MB of host RAM free, $needMB MB needed; close something first" }
    Write-Host "host RAM free: $avail MB (need $needMB MB)"
}
function Get-VhdDisk {
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) { throw "disk $($d.Number) is not $vhd" }
    $d.Number
}
function Build-Guest {
    Assert-HostMemory 2048
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try { Exec cargo build --release --bin partmove --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\guest" }
    finally { Remove-Item Env:RUSTFLAGS }
}

# refresh partmove.exe + the guest scripts on the installed disk, set sched-1
function Payload {
    if (-not (Test-Path $tag)) { throw "no test VM in $Dir (preos-test.ps1 builds it)" }
    if (Test-Running) { throw "the test VM is running" }
    Build-Guest
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk"
    try {
        $n = Get-VhdDisk
        $win = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' |
            Sort-Object Size -Descending | Select-Object -First 1
        if (-not $win.DriveLetter) {
            if (Test-Path 'W:\') { throw 'drive W: is in use' }
            $win | Set-Partition -NewDriveLetter 'W'; $win = Get-Partition -DiskNumber $n -PartitionNumber $win.PartitionNumber
        }
        # the guest runs Windows PowerShell 5.1, which reads a BOM-less .ps1 as
        # ANSI: a UTF-8 em dash decodes to a smart quote and the whole script
        # fails to parse. Guest .ps1 files must be pure ASCII.
        foreach ($f in "$PSScriptRoot\preos-guest.ps1", "$PSScriptRoot\schedule-guest.ps1") {
            if (@([IO.File]::ReadAllBytes($f) | Where-Object { $_ -gt 0x7F }).Count) {
                throw "$f has non-ASCII bytes — the guest's PS 5.1 would misparse it"
            }
        }
        Copy-Item -Force $exe, "$PSScriptRoot\preos-guest.ps1", "$PSScriptRoot\schedule-guest.ps1", "$PSScriptRoot\preos-data.cs" "$($win.DriveLetter):\ssdtest\"
        Set-Content -Encoding ascii "$($win.DriveLetter):\ssdtest\mode" 'sched-1'
        Write-Host "refreshed $($win.DriveLetter):\ssdtest (mode sched-1)"
    } finally { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk" }
}

function Write-Vmx([string]$serial) {
    $lines = @(
        '.encoding = "UTF-8"', 'config.version = "8"', 'virtualHW.version = "16"',
        'displayName = "preos-test"', 'guestOS = "windows9-64"', 'firmware = "efi"',
        "memsize = `"$MemMB`"", 'numvcpus = "2"', 'msg.autoAnswer = "TRUE"', 'uuid.action = "keep"',
        'ethernet0.present = "FALSE"', 'usb.present = "FALSE"', 'sound.present = "FALSE"', 'floppy0.present = "FALSE"',
        'serial0.present = "TRUE"', 'serial0.fileType = "file"', "serial0.fileName = `"$serial`"",
        'nvme0.present = "TRUE"', 'pciBridge0.present = "TRUE"'
    )
    foreach ($b in 4..7) { $lines += "pciBridge$b.present = `"TRUE`"", "pciBridge$b.virtualDev = `"pcieRootPort`"", "pciBridge$b.functions = `"8`"" }
    $lines += 'nvme0:0.present = "TRUE"', 'nvme0:0.fileName = "source.vmdk"'
    Set-Content -Encoding utf8 $vmx $lines
}

function Start-Vm([string]$serial, [string]$expect) {
    $log = Join-Path $Dir $serial
    Remove-Item -ErrorAction SilentlyContinue $log
    Assert-HostMemory ($MemMB + 2048)
    $t0 = Get-Date
    Exec $vmrun -T ws start $vmx nogui
    $seen = 0; $lowMB = [int]::MaxValue; $memAt = $t0
    do {
        Start-Sleep 5
        if ((Get-Date) - $memAt -gt [timespan]::FromSeconds(30)) {
            $memAt = Get-Date; $avail = Get-AvailMB
            if ($avail -lt $lowMB) { $lowMB = $avail }
            if ($avail -lt 1024) { Write-Host "  host  | WARNING: only $avail MB of host RAM free" }
        }
        if (Test-Path $log) {
            $lines = @(Get-Content $log)
            $lines | Select-Object -Skip $seen | ForEach-Object { Write-Host "  guest | $_" }
            $seen = $lines.Count
        }
        if ((Get-Date) - $t0 -gt [timespan]::FromMinutes($TimeoutMin)) {
            & $vmrun -T ws stop $vmx hard
            throw "VM still running after $TimeoutMin minutes"
        }
    } while (Test-Running)
    if (Test-Path $log) { Get-Content $log | Select-Object -Skip $seen | ForEach-Object { Write-Host "  guest | $_" } }
    Write-Host ("VM powered off after {0:N0} min (host RAM free, lowest: {1} MB)" -f ((Get-Date) - $t0).TotalMinutes, $lowMB)
    if (-not ((Test-Path $log) -and (Select-String -Quiet -SimpleMatch $expect $log))) { throw "the guest did not report '$expect' (see $log)" }
}

function Has([string[]]$names) { [bool]($names | Where-Object { $Stage -contains $_ }) }
if (-not (Test-Path $vhd)) { throw "no source.vhd in $Dir — build the VM with tests\vmware\preos-test.ps1 first" }
if (Has 'all', 'payload') { Payload }
if (Has 'all', 'sched') {
    Write-Vmx 'serial-sched.log'
    Start-Vm 'serial-sched.log' 'PHASE sched OK'
}
Write-Host "PASS: $($Stage -join ', ') verified"
