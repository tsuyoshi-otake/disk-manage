# System-disk MBR -> GPT conversion (issue #87) on a real, running Windows in
# VMware, following tests\vmware\preos-test.ps1: build a BIOS-bootable MBR
# Windows 11 system disk (System Reserved active + Windows + Recovery, DISM
# apply, no installer UI), boot it, let the guest run `partmove convert --to gpt
# --allow-system-disk` (which delegates the byte writes to Windows'
# mbr2gpt.exe), switch the VM's firmware to UEFI and verify it still boots.
# tests\vmware\mbr2gpt-guest.ps1 does the in-guest part; its serial output lands
# in <Dir>\serial-*.log as `guest | ...`.
#
# NEVER run this on the dev host's disks: every `select disk` goes through
# Get-VhdDisk (the attached VHD only), and bootsect/bcdboot/reagentc are given
# only the VHD's letters.
#
# Elevated, from the repo root:  pwsh -File tests\vmware\mbr2gpt-test.ps1 [-Stage <stage>[,<stage>...]]
#   all (default): build, provision, payload, convert, uefi
#   build:     fixed VHD, MBR (System Reserved 500MB NTFS active, Windows NTFS,
#              Recovery 1GB NTFS id=27, ~8MB free tail) + DISM apply
#   provision: BIOS boot files (bcdboot /f BIOS, bootsect /nt60 /mbr), WinRE,
#              test data + payload, unattend; detach -> VMDK descriptor
#   payload:   new partmove.exe + mbr2gpt-guest.ps1 into the installed disk
#              (re-test after a change)
#   convert:   boot with firmware = "bios"; the guest checks MBR+BIOS, exercises
#              the refusals (no --allow-system-disk, --apply without --yes,
#              BitLocker protected), suspends BitLocker, converts, verifies the
#              GPT + ESP + hashes, reports PHASE convert OK, powers off
#   uefi:      the host rewrites the VMX firmware to "efi"; the guest checks
#              UEFI boot (winload.efi), the GPT, hashes, suspended BitLocker,
#              WinRE, refuses --to mbr, recreates the protectors, reports
#              VERIFY OK, powers off
param(
    [string]$Iso = 'X:\Download\win11eval\win11-26h2-enterprise-eval-en-us.iso',
    [int]$ImageIndex = 1,
    [string]$Dir = 'X:\Virtual Machines\mbr2gpt-test',
    # host drive letters the build/provision stages give the test disk's System
    # Reserved, Windows and Recovery volumes (Sys,Win,Rec)
    [string[]]$Letters = @('S', 'W', 'Y'),
    [int]$SourceGB = 32,
    [ValidateSet('all', 'build', 'provision', 'payload', 'convert', 'uefi')] [string[]]$Stage = 'all',
    [int]$TimeoutMin = 120,
    [int]$MemMB = 2560
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$vmw = 'C:\Program Files (x86)\VMware\VMware Workstation'
$vmrun = Join-Path $vmw 'vmrun.exe'
$vhd = Join-Path $Dir 'source.vhd'
$vmx = Join-Path $Dir 'mbr2gpt-test.vmx'
$tag = Join-Path $Dir '.mbr2gpt-test'
$exe = "$repo\target\guest\release\partmove.exe"
$L = @{ Sys = $Letters[0]; Win = $Letters[1]; Rec = $Letters[2] }

function Invoke-DP([string]$script) {
    $f = Join-Path $env:TEMP 'mbr2gpttest-dp.txt'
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

# a host short of memory kills the run halfway: refuse to start next to another
# heavy job, and with less free RAM than the VM needs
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

# the attached test VHD's disk number — never anything else: every diskpart
# `select disk` and the bootsect/bcdboot letters below go through it
function Get-VhdDisk {
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) { throw "disk $($d.Number) is not $vhd" }
    $d.Number
}
# S: and W: must be volumes of the attached VHD before bcdboot/bootsect write to
# them — a typo'd letter could otherwise hit a real host disk
function Assert-VhdLetter([string]$letter, [int]$n) {
    $p = Get-Partition -DriveLetter $letter -ErrorAction SilentlyContinue
    if (-not $p -or $p.DiskNumber -ne $n) { throw "${letter}: is not a partition of $vhd (disk $n)" }
}

$unattend = @'
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>MBR2GPT-TEST</ComputerName>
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
            <Password><Value>mbr2gpt-test</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <Username>tester</Username>
        <Password><Value>mbr2gpt-test</Value><PlainText>true</PlainText></Password>
        <LogonCount>5</LogonCount>
      </AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <CommandLine>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\mbr2gpt-guest.ps1 -Event register</CommandLine>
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
    # static CRT: a fresh Windows (and this eval VM) has no VC++ runtime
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
    # MBR, the whole point of the test: System Reserved (active, BIOS boot files),
    # Windows, Recovery; ~8 MB left unpartitioned at the tail for the backup GPT
    Invoke-DP "create vdisk file=`"$vhd`" maximum=$($SourceGB * 1024) type=fixed`nattach vdisk`nconvert mbr"
    $n = Get-VhdDisk
    $cMB = $SourceGB * 1024 - 500 - 1024 - 8
    Invoke-DP @"
select disk $n
create partition primary size=500
format fs=ntfs quick label="System Reserved"
active
assign letter=$($L.Sys)
create partition primary size=$cMB
format fs=ntfs quick label=Windows
assign letter=$($L.Win)
create partition primary size=1024
format fs=ntfs quick label=Recovery
assign letter=$($L.Rec)
"@
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, Type -AutoSize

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

function Provision {
    $n = Get-VhdDisk
    Assert-VhdLetter $L.Sys $n
    Assert-VhdLetter $L.Win $n; Assert-VhdLetter $L.Rec $n
    $w = "$($L.Win):"
    # BIOS boot: bcdboot writes the BCD + boot files into System Reserved, then
    # the ISO's bootsect rewrites the MBR boot code + PBR (never run on the host
    # disk — the Assert-* above proves S:/W: are the VHD's)
    Exec bcdboot.exe "$w\Windows" /s "$($L.Sys):" /f BIOS
    $img = Mount-DiskImage $Iso -PassThru
    try {
        $src = ($img | Get-Volume).DriveLetter
        Exec "${src}:\boot\bootsect.exe" /nt60 "$($L.Sys):" /mbr /force
    } finally { Dismount-DiskImage $Iso | Out-Null }
    # WinRE on the recovery partition, as on a factory MBR install
    $re = "$w\Windows\System32\Recovery\Winre.wim"
    if (Test-Path $re) {
        New-Item -ItemType Directory -Force "$($L.Rec):\Recovery\WindowsRE" | Out-Null
        Copy-Item -Force $re "$($L.Rec):\Recovery\WindowsRE\Winre.wim"
        Exec reagentc.exe /setreimage /path "$($L.Rec):\Recovery\WindowsRE" /target "$w\Windows"
    } else { throw "no Winre.wim in the image" }

    # a few random files + their hashes on C:\ssdtest\data: the guest re-hashes
    # them after the conversion and after the UEFI boot
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    New-Item -ItemType Directory -Force "$w\ssdtest\data" | Out-Null
    $sha = [Security.Cryptography.SHA256]::Create()
    foreach ($i in 1..4) {
        $b = New-Object byte[] ((2 -shl $i) * 1MB); $rng.GetBytes($b)
        [IO.File]::WriteAllBytes("$w\ssdtest\data\f$i.bin", $b)
        Add-Content -Encoding ascii "$w\ssdtest\data\hashes.txt" "f$i.bin=$([BitConverter]::ToString($sha.ComputeHash($b)) -replace '-')"
    }

    New-Item -ItemType Directory -Force "$w\ssdtest" | Out-Null
    Copy-Item $exe, "$PSScriptRoot\mbr2gpt-guest.ps1" "$w\ssdtest\"
    Set-Content -Encoding ascii "$w\ssdtest\mode" 'convert-1'
    New-Item -ItemType Directory -Force "$w\Windows\Setup\Scripts" | Out-Null
    Set-Content -Encoding ascii "$w\Windows\Setup\Scripts\SetupComplete.cmd" `
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\mbr2gpt-guest.ps1 -Event register'
    New-Item -ItemType Directory -Force "$w\Windows\Panther" | Out-Null
    Set-Content -Encoding utf8 "$w\Windows\Panther\unattend.xml" $unattend

    $rec = (Get-Partition -DiskNumber $n | Where-Object DriveLetter -eq $L.Rec).PartitionNumber
    Invoke-DP @"
select disk $n
select partition $rec
remove letter=$($L.Rec)
set id=27 override
"@
    # letters left on a detached disk stay reserved on the host: give them back
    foreach ($p in Get-Partition -DiskNumber $n | Where-Object DriveLetter) {
        Invoke-DP "select disk $n`nselect partition $($p.PartitionNumber)`nremove letter=$($p.DriveLetter)"
    }
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, Type -AutoSize
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk"

    # a fixed VHD is the raw disk followed by a 512-byte footer: VMware reads it as a flat extent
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

# after a change to partmove or mbr2gpt-guest.ps1: refresh the payload in the
# installed disk (attach the VHD, copy into the Windows volume, detach)
function Payload {
    if (-not (Test-Path $tag)) { throw "no test VM in $Dir (run -Stage build first)" }
    if (Test-Running) { throw "the test VM is running" }
    Build-Guest
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk"
    try {
        $n = Get-VhdDisk
        $win = Get-Partition -DiskNumber $n | Sort-Object Size -Descending | Select-Object -First 1
        if (-not $win.DriveLetter) {
            if (Test-Path "$($L.Win):\") { throw "drive $($L.Win): is in use" }
            $win | Set-Partition -NewDriveLetter $L.Win
            $win = Get-Partition -DiskNumber $n -PartitionNumber $win.PartitionNumber
        }
        Copy-Item -Force $exe, "$PSScriptRoot\mbr2gpt-guest.ps1" "$($win.DriveLetter):\ssdtest\"
        Set-Content -Encoding ascii "$($win.DriveLetter):\ssdtest\mode" 'convert-1'
        Write-Host "refreshed $($win.DriveLetter):\ssdtest"
    } finally { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk" }
}

# BIOS on VMware cannot boot NVMe — the disk sits on sata0; firmware is "bios"
# for the convert stage and "efi" for the uefi stage
function Write-Vmx([string]$firmware, [string]$serial) {
    $lines = @(
        '.encoding = "UTF-8"', 'config.version = "8"', 'virtualHW.version = "16"',
        'displayName = "mbr2gpt-test"', 'guestOS = "windows9-64"', "firmware = `"$firmware`"",
        "memsize = `"$MemMB`"", 'numvcpus = "2"', 'msg.autoAnswer = "TRUE"', 'uuid.action = "keep"',
        'ethernet0.present = "FALSE"', 'usb.present = "FALSE"', 'sound.present = "FALSE"', 'floppy0.present = "FALSE"',
        'serial0.present = "TRUE"', 'serial0.fileType = "file"', "serial0.fileName = `"$serial`"",
        'sata0.present = "TRUE"', 'sata0:0.present = "TRUE"', 'sata0:0.fileName = "source.vmdk"', 'pciBridge0.present = "TRUE"'
    )
    foreach ($b in 4..7) { $lines += "pciBridge$b.present = `"TRUE`"", "pciBridge$b.virtualDev = `"pcieRootPort`"", "pciBridge$b.functions = `"8`"" }; Set-Content -Encoding utf8 $vmx $lines
}

# boot the VM, stream the serial log as `guest | ...`, stop when it powers off;
# throw unless the log holds $expect
function Start-Vm([string]$serial, [string]$expect) {
    $log = Join-Path $Dir $serial
    Remove-Item -ErrorAction SilentlyContinue $log
    Assert-HostMemory ($MemMB + 2048)
    $t0 = Get-Date
    Exec $vmrun -T ws start $vmx nogui
    $seen = 0; $lowMB = [int]::MaxValue; $memAt = $t0
    do {
        Start-Sleep 10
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
if (Has 'all', 'build') { Build }
if (Has 'all', 'build', 'provision') { Provision }
if (Has 'payload') { Payload }
if (Has 'all', 'convert') {
    Write-Vmx 'bios' 'serial-convert.log'
    Start-Vm 'serial-convert.log' 'PHASE convert OK'
}
if (Has 'all', 'uefi') {
    # the part the tool cannot do for the user: switch the firmware to UEFI
    Write-Vmx 'efi' 'serial-uefi.log'
    Start-Vm 'serial-uefi.log' 'VERIFY OK'
}
Write-Host "PASS: $($Stage -join ', ') verified"
