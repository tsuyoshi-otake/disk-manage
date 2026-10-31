# PreOS execution (issue #14) on a real, running Windows in VMware, following
# tests\vmware\boot-test.ps1: build a Windows 11 system disk (DISM apply, no
# installer UI), boot it, let the guest queue a partition move for PreOS, and
# verify the WinRE-derived image runs it and comes back — including a hard power
# loss mid-run and a cancellation. tests\vmware\preos-guest.ps1 does the in-guest
# part; its serial output lands in <Dir>\serial-preos-*.log as `guest | ...`.
#
# Elevated, from the repo root:  pwsh -File tests\vmware\preos-test.ps1 [-Stage <stage>[,<stage>...]]
#   all (default): build, provision, payload, queue-run, crash, bootlimit, cancel, cmove, cfall, bde, bdemove, bdec
#   build:     fixed VHD (ESP, MSR, Windows, Recovery, Data + free tail) + DISM apply, then provision
#   provision: boot files, WinRE, payload, unattend; detach -> VMDK descriptor
#   payload:   new partmove.exe + preos-guest.ps1 into the installed disk (re-test after a change)
#   queue-run: guest queues `move --preos` on the Data partition, restarts; the staged image
#              runs it, reboots to Windows; the guest verifies the move and `preos --status`
#   crash:     guest queues another move and restarts; the HOST powers the VM off mid-run
#              (power loss); PreOS re-armed its own next boot, so the VM boots straight back
#              into it and the run finishes (or, when the loss came before PreOS started, the
#              guest checks `interrupted`, --rearm, resumes)
#   bootlimit: guest queues another move; the HOST powers the VM off on every PreOS boot
#              (3 times): after the third PreOS stops re-arming, Windows comes up with the
#              run interrupted, --cancel is refused, --rearm restarts the count and finishes it
#   cancel:    guest queues a move then `preos --cancel` before any restart; the next boot
#              must be a plain Windows boot (nothing queued), then powers off
#   cmove:     the running Windows' own C: — the guest writes tagged files on C:, shrinks C:
#              by 512 MiB (online `resize`), queues `move --preos` of C: by +256 MiB and
#              restarts; Windows must then boot from the moved C: and the guest verifies its
#              offset, the files, `Repair-Volume -Scan`, WinRE and the BCD, then extends C:
#              back into the free space behind it
#   cfall:     the C: move again, but the host powers off 3 PreOS boots mid-copy: the third
#              does not re-arm (boot limit), and only the boot default PreOS pinned to its
#              entry (#63) brings a 4th boot back into PreOS instead of a Windows on a
#              half-moved C:; afterwards the default is the one from before the move
#   bde:       BitLocker on Data: the online move (and its dry run) must refuse with the
#              decrypt steps and write nothing; resize -128M/+128M works encrypted while it is
#              unlocked and refuses while it is locked; decrypting leaves the files intact
#   bdemove:   BitLocker on Data, moved by PreOS (+256 MiB): refused online, queued with --preos;
#              the image runs without fvevol; afterwards it unlocks with its key, files intact
#   bdec:      BitLocker on C: (password protector, no TPM): shrink encrypted, the move refused while
#              protected, suspended, moved by PreOS; Windows boots from it, extend, decrypt
# payload restarts the guest's phases at the first stage listed (so `-Stage payload,cmove`
# runs only that one)
param(
    [string]$Iso = 'X:\Download\win11eval\win11-26h2-enterprise-eval-en-us.iso',
    [int]$ImageIndex = 1,
    [string]$Dir = 'X:\Virtual Machines\preos-test',
    # host drive letters the build and payload stages give the test disk's ESP, Windows,
    # Recovery and Data volumes (Esp,Win,Rec,Data)
    [string[]]$Letters = @('V', 'W', 'Y', 'Q'),
    [int]$SourceGB = 40,
    [ValidateSet('all', 'build', 'provision', 'payload', 'queue-run', 'crash', 'bootlimit', 'cancel', 'cmove', 'cfall', 'bde', 'bdemove', 'bdec')] [string[]]$Stage = 'all',
    [int]$TimeoutMin = 120,
    # seconds to wait after the guest's restart-for-PreOS line before the hard
    # power-off in the crash stage (the copy of ~1.5 GB takes well past this)
    [int]$KillAfterSec = 45,
    # bootlimit: power off once the VM process has written this much since the
    # restart for PreOS / since power-on: PreOS is then copying (the copy writes
    # ~1.6 GB; booting WinPE writes next to nothing)
    [int]$KillWriteMB = 200,

    # guest RAM; the VMware process takes well over this on the host, and the
    # PreOS boot also holds the whole staged image in a ramdisk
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
$L = @{ Esp = $Letters[0]; Win = $Letters[1]; Rec = $Letters[2]; Data = $Letters[3] }

function Invoke-DP([string]$script) {
    $f = Join-Path $env:TEMP 'preostest-dp.txt'
    Set-Content -Encoding ascii $f $script
    # VDS on the host is sometimes not ready (no output at all, or a semaphore
    # timeout): those are retried; a real refusal is not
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

# a host short of memory kills the run halfway (cargo mutants or another VM next to
# it did): refuse to start next to them, and with less free RAM than the VM needs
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
# ~1.5 GB of test data on Data: the moved partition's contents to verify, and
# enough copy work that a hard power-off lands mid-run. Content per sector is
# recomputable (preos-data.cs), so the guest pinpoints damage and its source
function Write-TestData([string]$root) {
    if (-not ('PreosData' -as [type])) { Add-Type -Path "$PSScriptRoot\preos-data.cs" }
    foreach ($i in 1..24) { [IO.File]::WriteAllBytes("$root\data$i.bin", [PreosData]::Make($i, 64MB)) }
}
# the attached test VHD's disk number — never anything else: every diskpart
# `select disk` below goes through it
function Get-VhdDisk {
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) { throw "disk $($d.Number) is not $vhd" }
    $d.Number
}

$unattend = @'
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>PREOS-TEST</ComputerName>
      <TimeZone>Tokyo Standard Time</TimeZone>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <InputLocale>en-US</InputLocale>
      <SystemLocale>en-US</SystemLocale>
      <UILanguage>en-US</UILanguage>
      <UserLocale>en-US</UserLocale>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>tester</Name>
            <Group>Administrators</Group>
            <Password><Value>preos-test</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <Username>tester</Username>
        <Password><Value>preos-test</Value><PlainText>true</PlainText></Password>
        <LogonCount>8</LogonCount>
      </AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <CommandLine>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\preos-guest.ps1 -Event register</CommandLine>
        </SynchronousCommand>
        <SynchronousCommand wcm:action="add">
          <Order>2</Order>
          <CommandLine>schtasks.exe /run /tn ssdtest-onlogon</CommandLine>
        </SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
'@

function Build-Guest {
    Assert-HostMemory 2048
    # static CRT: WinPE (and a fresh Windows) has no VC++ runtime
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try { Exec cargo build --release --bin partmove --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\guest" }
    finally { Remove-Item Env:RUSTFLAGS }
}

function Build {
    if ((Test-Path $Dir) -and -not (Test-Path $tag) -and (Get-ChildItem -Force $Dir)) {
        throw "$Dir exists and is not a test VM directory; refusing to touch it"
    }
    if (Test-Running) { throw "the test VM is running" }
    # a build cut short leaves the VHD attached, its volumes holding our letters
    if ((Test-Path $tag) -and (Test-Path $vhd)) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" }
    foreach ($letter in $L.Values) { if (Test-Path "${letter}:\") { throw "drive ${letter}: is in use (change `$L in this script)" } }
    if (-not (Test-Path $Iso)) { throw "no ISO at $Iso" }
    Build-Guest

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" }
    if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
    New-Item -ItemType Directory $Dir | Out-Null
    New-Item -ItemType File $tag | Out-Null

    Write-Host "creating a $SourceGB GB fixed VHD (zero-filled: takes a few minutes)"
    Invoke-DP "create vdisk file=`"$vhd`" maximum=$($SourceGB * 1024) type=fixed`nattach vdisk`nconvert gpt"
    $n = Get-VhdDisk
    $msr = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'
    # free tail of ~4 GiB after Data: the moves slide into it
    $cMB = $SourceGB * 1024 - 260 - 16 - 1024 - 2048 - 4096 - 8
    Invoke-DP @"
select disk $n
create partition efi size=260
format fs=fat32 quick label=System
$(if (-not $msr) { 'create partition msr size=16' })
create partition primary size=$cMB
format fs=ntfs quick label=Windows
assign letter=$($L.Win)
create partition primary size=1024
format fs=ntfs quick label=Recovery
assign letter=$($L.Rec)
create partition primary size=2048
format fs=ntfs quick label=Data
assign letter=$($L.Data)
"@
    Set-EspLetter $n
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize

    $w = "$($L.Win):"
    $img = Mount-DiskImage $Iso -PassThru
    try {
        $src = ($img | Get-Volume).DriveLetter
        $wim = "${src}:\sources\install.wim", "${src}:\sources\install.esd" | Where-Object { Test-Path $_ } | Select-Object -First 1
        dism /English /Get-WimInfo "/WimFile:$wim" "/Index:$ImageIndex" | Select-String 'Name|Version|Size'
        Write-Host "applying the image to $w (10-20 minutes on a HDD)"
        Exec dism /English /Apply-Image "/ImageFile:$wim" "/Index:$ImageIndex" "/ApplyDir:$w\"
    } finally { Dismount-DiskImage $Iso | Out-Null }
}

# the ESP's letter: mountmgr can keep an ESP letter of a deleted VHD reserved until the
# host restarts (no registry entry, yet `assign` refuses it), so the first one that
# assigns wins, starting at $L.Esp
function Set-EspLetter([int]$n) {
    $esp = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
    if ($esp.DriveLetter) { $L.Esp = "$($esp.DriveLetter)"; return }
    $taken = @($L.Win, $L.Rec, $L.Data)
    $cands = @($L.Esp) + ([char[]](68..90) | ForEach-Object { "$_" } | Where-Object { $_ -ne $L.Esp })
    foreach ($c in $cands | Where-Object { $taken -notcontains $_ -and -not (Get-PSDrive $_ -ErrorAction SilentlyContinue) }) {
        $f = Join-Path $env:TEMP 'preostest-esp.txt'
        Set-Content -Encoding ascii $f "select disk $n`nselect partition $($esp.PartitionNumber)`nassign letter=$c"
        $null = diskpart /s $f
        if ($LASTEXITCODE -eq 0) { $L.Esp = $c; Write-Host "ESP at ${c}:"; return }
    }
    throw 'no drive letter could be assigned to the ESP'
}

function Provision {
    $n = Get-VhdDisk
    Set-EspLetter $n
    $w = "$($L.Win):"
    Exec bcdboot.exe "$w\Windows" /s "$($L.Esp):" /f UEFI
    # WinRE on its own partition — partmove's PreOS staging derives its image from it
    $re = "$w\Windows\System32\Recovery\Winre.wim"
    if (Test-Path $re) {
        New-Item -ItemType Directory -Force "$($L.Rec):\Recovery\WindowsRE" | Out-Null
        Copy-Item -Force $re "$($L.Rec):\Recovery\WindowsRE\Winre.wim"
        Exec reagentc.exe /setreimage /path "$($L.Rec):\Recovery\WindowsRE" /target "$w\Windows"
    } else { throw "no Winre.wim in the image; PreOS needs it" }

    Write-TestData "$($L.Data):"

    New-Item -ItemType Directory "$w\ssdtest" | Out-Null
    Copy-Item $exe, "$PSScriptRoot\preos-guest.ps1", "$PSScriptRoot\preos-data.cs" "$w\ssdtest\"
    Set-Content -Encoding ascii "$w\ssdtest\mode" 'queue-run-1'
    New-Item -ItemType Directory -Force "$w\Windows\Setup\Scripts" | Out-Null
    Set-Content -Encoding ascii "$w\Windows\Setup\Scripts\SetupComplete.cmd" `
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\preos-guest.ps1 -Event register'
    New-Item -ItemType Directory -Force "$w\Windows\Panther" | Out-Null
    Set-Content -Encoding utf8 "$w\Windows\Panther\unattend.xml" $unattend

    $rec = (Get-Partition -DiskNumber $n | Where-Object DriveLetter -eq $L.Rec).PartitionNumber
    Invoke-DP @"
select disk $n
select partition $rec
remove letter=$($L.Rec)
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
"@
    # letters left on a detached disk stay reserved on the host: give them back
    foreach ($p in Get-Partition -DiskNumber $n | Where-Object DriveLetter) {
        Invoke-DP "select disk $n`nselect partition $($p.PartitionNumber)`nremove letter=$($p.DriveLetter)"
    }
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk"

    $bytes = [int64]$SourceGB * 1GB
    if ((Get-Item $vhd).Length -ne $bytes + 512) { throw "unexpected VHD size $((Get-Item $vhd).Length)" }
    $sectors = $bytes / 512
    Set-Content -Encoding ascii (Join-Path $Dir 'source.vmdk') @"
# Disk DescriptorFile
version=1
CID=fffffffe
parentCID=ffffffff
createType="monolithicFlat"

RW $sectors FLAT "source.vhd" 0

ddb.virtualHWVersion = "16"
ddb.adapterType = "lsilogic"
ddb.geometry.cylinders = "$([math]::Min(16383, [math]::Floor($sectors / (255 * 63))))"
ddb.geometry.heads = "255"
ddb.geometry.sectors = "63"
"@
    Write-Host "built $Dir"
}

# after a change to partmove or preos-guest.ps1: refresh the payload in the installed disk
function Payload {
    if (-not (Test-Path $tag)) { throw "no test VM in $Dir (run -Stage build first)" }
    if (Test-Running) { throw "the test VM is running" }
    Build-Guest
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk"
    try {
        $n = Get-VhdDisk
        $win = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' |
            Sort-Object Size -Descending | Select-Object -First 1
        if (-not $win.DriveLetter) {
            if (Test-Path "$($L.Win):\") { throw "drive $($L.Win): is in use" }
            $win | Set-Partition -NewDriveLetter $L.Win
            $win = Get-Partition -DiskNumber $n -PartitionNumber $win.PartitionNumber
        }
        Copy-Item -Force $exe, "$PSScriptRoot\preos-guest.ps1", "$PSScriptRoot\preos-data.cs" "$($win.DriveLetter):\ssdtest\"
        # fresh tagged data on Data (the guest re-hashes it in queue-run-1)
        $data = Get-Partition -DiskNumber $n | Where-Object { $_.GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' -and $_.Size -lt 4GB }
        if (-not $data) { throw "no Data partition on the test disk (a failed run may have left it MOVING)" }
        if (-not $data.DriveLetter) {
            if (Test-Path "$($L.Data):\") { throw "drive $($L.Data): is in use" }
            $data | Set-Partition -NewDriveLetter $L.Data
            $data = Get-Partition -DiskNumber $n -PartitionNumber $data.PartitionNumber
        }
        Write-TestData "$($data.DriveLetter):"
        # a re-test starts the guest's phases over, at the first stage asked for
        $first = @('queue-run', 'crash', 'bootlimit', 'cancel', 'cmove', 'cfall', 'bde', 'bdemove', 'bdec') | Where-Object { Has $_ } | Select-Object -First 1
        if (-not $first) { $first = 'queue-run' }
        Set-Content -Encoding ascii "$($win.DriveLetter):\ssdtest\mode" "$first-1"
        Write-Host "refreshed $($win.DriveLetter):\ssdtest"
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

# boot the VM, stream the serial log as `guest | ...`, stop when it powers off;
# throw unless the log holds $expect
# the vmware-vmx process running this VM's .vmx: its write counter. Read straight from
# GetProcessIoCounters — a WMI query per poll lagged PreOS's copy by hundreds of MB, and
# the last power loss of bootlimit came after the copy had already finished
Add-Type -Namespace PreosTest -Name Io -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct IO_COUNTERS {
    public ulong ReadOps, WriteOps, OtherOps, ReadBytes, WriteBytes, OtherBytes; }
[DllImport("kernel32.dll", SetLastError = true)]
public static extern bool GetProcessIoCounters(IntPtr h, out IO_COUNTERS c);
'@
$script:vmProc = $null
function Vm-Written {
    if (-not $script:vmProc -or $script:vmProc.HasExited) {
        $p = Get-CimInstance Win32_Process -Filter "Name='vmware-vmx.exe'" |
            Where-Object { $_.CommandLine -like "*$vmx*" } | Select-Object -First 1
        $script:vmProc = if ($p) { Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue } else { $null }
        if (-not $script:vmProc) { return $null }
    }
    $c = New-Object PreosTest.Io+IO_COUNTERS
    if (-not [PreosTest.Io]::GetProcessIoCounters($script:vmProc.Handle, [ref]$c)) { return $null }
    [int64]$c.WriteBytes
}

# $copyKills: instead, after $killAfterLine power off as soon as the VM has written
# -KillWriteMB (PreOS is copying), on that many PreOS boots in a row
function Start-Vm([string]$serial, [string]$expect, [string]$killAfterLine, [int]$copyKills = 0) {
    $log = Join-Path $Dir $serial
    Remove-Item -ErrorAction SilentlyContinue $log
    # guest RAM + the VMware process's own overhead + the PreOS ramdisk's slack
    Assert-HostMemory ($MemMB + 2048)
    $t0 = Get-Date
    Exec $vmrun -T ws start $vmx nogui
    $seen = 0; $armed = $false; $killed = 0; $lowMB = [int]::MaxValue; $memAt = $t0
    do {
        # PreOS copies ~300 MB/s: a coarse poll overshoots a whole boot's share
        if ($copyKills) { Start-Sleep -Milliseconds 200 } else { Start-Sleep 5 }
        # a run the host killed for memory should say so in its log
        if ((Get-Date) - $memAt -gt [timespan]::FromSeconds(30)) {
            $memAt = Get-Date; $avail = Get-AvailMB
            if ($avail -lt $lowMB) { $lowMB = $avail }
            if ($avail -lt 1024) { Write-Host "  host  | WARNING: only $avail MB of host RAM free" }
        }
        if (Test-Path $log) {
            $lines = @(Get-Content $log)
            $new = @($lines | Select-Object -Skip $seen)
            $new | ForEach-Object { Write-Host "  guest | $_" }
            $seen = $lines.Count
            if ($copyKills -and -not $armed -and ($lines | Select-String -Quiet -SimpleMatch $killAfterLine)) {
                $armed = $true
                $base = Vm-Written
                Write-Host "  host  | marker seen; powering off once PreOS has written $KillWriteMB MB"
            } elseif ($killAfterLine -and -not $armed -and ($lines | Select-String -Quiet -SimpleMatch $killAfterLine)) {
                $armed = $true
                Write-Host "  host  | marker seen; hard power-off in $KillAfterSec s (the power-loss test)"
                Start-Sleep $KillAfterSec
                if (Test-Running) {
                    & $vmrun -T ws stop $vmx hard | Out-Null
                    Write-Host "  host  | vmrun stop hard; powering on again (back into PreOS if it re-armed itself)"
                    Start-Sleep 5
                    Exec $vmrun -T ws start $vmx nogui
                }
            }
            $w = Vm-Written
            if ($armed -and $killed -lt $copyKills -and $null -ne $w -and $w - $base -gt $KillWriteMB * 1MB) {
                $killed++
                & $vmrun -T ws stop $vmx hard | Out-Null
                Write-Host ("  host  | {0:N0} MB written: vmrun stop hard ({1}/{2}); powering on again" -f (($w - $base) / 1MB), $killed, $copyKills)
                Start-Sleep 5
                Exec $vmrun -T ws start $vmx nogui
                $base = 0
            }
        }
        if ((Get-Date) - $t0 -gt [timespan]::FromMinutes($TimeoutMin)) {
            & $vmrun -T ws stop $vmx hard
            throw "VM still running after $TimeoutMin minutes"
        }
    } while (($script:vmProc -and -not $script:vmProc.HasExited) -or (Test-Running))
    if (Test-Path $log) { Get-Content $log | Select-Object -Skip $seen | ForEach-Object { Write-Host "  guest | $_" } }
    Write-Host ("VM powered off after {0:N0} min (host RAM free, lowest: {1} MB)" -f ((Get-Date) - $t0).TotalMinutes, $lowMB)
    if (-not ((Test-Path $log) -and (Select-String -Quiet -SimpleMatch $expect $log))) { throw "the guest did not report '$expect' (see $log)" }
}

function Has([string[]]$names) { [bool]($names | Where-Object { $Stage -contains $_ }) }
if (Has 'all', 'build') { Build }
if (Has 'all', 'build', 'provision') { Provision }
if (Has 'payload') { Payload }
if (Has 'all', 'queue-run') {
    Write-Vmx 'serial-preos-run.log'
    Start-Vm 'serial-preos-run.log' 'PHASE queue-run OK'
}
if (Has 'all', 'crash') {
    Write-Vmx 'serial-preos-crash.log'
    Start-Vm 'serial-preos-crash.log' 'PHASE crash-resume OK' 'restart for PreOS'
}
if (Has 'all', 'bootlimit') {
    Write-Vmx 'serial-preos-bootlimit.log'
    Start-Vm 'serial-preos-bootlimit.log' 'PHASE boot-limit-resume OK' 'restart for PreOS' 3
}
if (Has 'all', 'cancel') {
    Write-Vmx 'serial-preos-cancel.log'
    Start-Vm 'serial-preos-cancel.log' 'PHASE cancel OK'
}
if (Has 'all', 'cmove') {
    Write-Vmx 'serial-preos-cmove.log'
    Start-Vm 'serial-preos-cmove.log' 'PHASE cmove OK'
}
if (Has 'all', 'cfall') {
    Write-Vmx 'serial-preos-cfall.log'
    Start-Vm 'serial-preos-cfall.log' 'PHASE cfall OK' 'restart for PreOS' 3
}
if (Has 'all', 'bde') {
    Write-Vmx 'serial-preos-bde.log'
    Start-Vm 'serial-preos-bde.log' 'PHASE bde OK'
}
if (Has 'all', 'bdemove') {
    Write-Vmx 'serial-preos-bdemove.log'
    Start-Vm 'serial-preos-bdemove.log' 'PHASE bdemove OK'
}
if (Has 'all', 'bdec') {
    Write-Vmx 'serial-preos-bdec.log'
    Start-Vm 'serial-preos-bdec.log' 'PHASE bdec OK'
}
Write-Host "PASS: $($Stage -join ', ') verified"
