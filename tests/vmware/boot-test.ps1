# ssdclone on a real, running Windows: build a Windows 11 system disk on the host (DISM apply, no
# installer UI), boot it in VMware with a second blank disk, let the guest clone its own running
# system disk with ssdclone, then boot the VM from the clone alone and check it is the same,
# intact, healthy system (tests\vmware\guest.ps1 does the in-guest part).
#
# Elevated, from the repo root:  pwsh -File tests\vmware\boot-test.ps1 [-Stage <stage>[,<stage>...]]
#   all (default): build, provision, clone, boot
#   build: fixed VHD (MSR, ESP, Windows, Recovery, Data) + DISM apply, then provision
#   provision (VHD still attached with the build letters): boot files, WinRE, test data and
#          payload, unattend; detach -> VMDK descriptor + blank target disk
#   payload: new ssdclone.exe + guest.ps1 into the existing source disk, blank target disk
#          (re-test after a change: -Stage payload,clone,boot)
#   clone: boot with both disks; guest (finishes setup,) clones disk -> target, powers off
#   boot:  boot from the target alone; guest verifies, powers off
# Other Windows versions: -Iso <ISO> [-ImageIndex <n>] -Dir <own VM dir>, e.g. the Windows 10
# 22H2 Enterprise evaluation ISO (index 1 = Windows 10 Enterprise Evaluation).
# -GrowC (with build/provision/payload): the guest clones with --grow-c and checks that the
#   partitions after C moved to the end of the target, WinRE, and C: extended into the free space
param(
    [string]$Iso = 'X:\Download\win11eval\win11-26h2-enterprise-eval-en-us.iso',
    [int]$ImageIndex = 1,
    [string]$Dir = 'X:\Virtual Machines\ssdclone-test',
    [int]$SourceGB = 40,
    [int]$TargetGB = 48,
    [ValidateSet('all', 'build', 'provision', 'payload', 'clone', 'boot')] [string[]]$Stage = 'all',
    [int]$TimeoutMin = 120,
    [switch]$GrowC,
    # '' off; 'data' encrypts the Data volume before the clone; 'os' also tries C: (bounded wait);
    # both clone with --decrypt. 'keep' encrypts Data and clones without it: Data must arrive
    # encrypted and unlock with the source's recovery password.
    # Marker file on C:\ssdtest steers guest.ps1; the clone is checked in the boot stage.
    [ValidateSet('', 'data', 'os', 'keep')] [string]$BitLocker = ''
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$vmw = 'C:\Program Files (x86)\VMware\VMware Workstation'
$vmrun = Join-Path $vmw 'vmrun.exe'
$vhd = Join-Path $Dir 'source.vhd'
$vmx = Join-Path $Dir 'ssdclone-test.vmx'
$tag = Join-Path $Dir '.ssdclone-test'
$exe = "$repo\target\guest\release\ssdclone.exe"
# host drive letters used while the source disk is being built
$L = @{ Esp = 'V'; Win = 'W'; Rec = 'Y'; Data = 'Q' }

function Invoke-DP([string]$script) {
    $f = Join-Path $env:TEMP 'ssdtest-dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
function Exec([string]$exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $args failed (exit $LASTEXITCODE)" }
}
function Test-Running { [bool]((& $vmrun -T ws list) -match [regex]::Escape($vmx)) }
# guest.ps1 takes its mode from marker files next to it in C:\ssdtest
function Set-GuestMode([string]$ssdtest) {
    $m = Join-Path $ssdtest 'grow-c'
    if ($GrowC) { New-Item -ItemType File -Force $m | Out-Null } else { Remove-Item -ErrorAction SilentlyContinue $m }
    $b = Join-Path $ssdtest 'bitlocker.flag'
    if ($BitLocker) { Set-Content -Encoding ascii $b $BitLocker } else { Remove-Item -ErrorAction SilentlyContinue $b }
}

$unattend = @'
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>SSDCLONE-TEST</ComputerName>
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
            <Password><Value>ssdclone-test</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <Username>tester</Username>
        <Password><Value>ssdclone-test</Value><PlainText>true</PlainText></Password>
        <LogonCount>5</LogonCount>
      </AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <CommandLine>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\guest.ps1 -Event register</CommandLine>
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
    # static CRT: a fresh Windows has no VC++ runtime
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try { Exec cargo build --release --bin ssdclone --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\guest" }
    finally { Remove-Item Env:RUSTFLAGS }
}

function New-Target {
    $t = Join-Path $Dir 'target.vmdk'
    if (Test-Path $t) { Remove-Item $t } # vdiskmanager does not overwrite
    Exec "$vmw\vmware-vdiskmanager.exe" -c -s "${TargetGB}GB" -a lsilogic -t 0 $t
}

function Build {
    if ((Test-Path $Dir) -and -not (Test-Path $tag) -and (Get-ChildItem -Force $Dir)) {
        throw "$Dir exists and is not a test VM directory; refusing to touch it"
    }
    if (Test-Running) { throw "the test VM is running" }
    # (not $l: PowerShell names are case-insensitive, that would overwrite $L)
    foreach ($letter in $L.Values) { if (Test-Path "${letter}:\") { throw "drive ${letter}: is in use (change `$L in this script)" } }
    if (-not (Test-Path $Iso)) { throw "no ISO at $Iso" }
    Build-Guest

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" }
    if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
    New-Item -ItemType Directory $Dir | Out-Null
    New-Item -ItemType File $tag | Out-Null

    Write-Host "creating a $SourceGB GB fixed VHD (zero-filled: takes a few minutes)"
    Invoke-DP "create vdisk file=`"$vhd`" maximum=$($SourceGB * 1024) type=fixed`nattach vdisk`nconvert gpt"
    $n = (Get-DiskImage $vhd | Get-Disk).Number
    # diskpart may already have created an MSR when converting a large disk to GPT
    $msr = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'
    $cMB = $SourceGB * 1024 - 260 - 16 - 1024 - 2048 - 8
    Invoke-DP @"
select disk $n
create partition efi size=260
format fs=fat32 quick label=System
assign letter=$($L.Esp)
$(if (-not $msr) { 'create partition msr size=16' })
create partition primary size=$cMB
format fs=ntfs quick label=Windows
assign letter=$($L.Win)
create partition primary size=1024
format fs=ntfs quick label=Recovery
assign letter=$($L.Rec)
create partition primary
format fs=ntfs quick label=Data
assign letter=$($L.Data)
"@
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

function Provision {
    $n = (Get-DiskImage $vhd | Get-Disk).Number
    $w = "$($L.Win):"
    # the host's bcdboot/reagentc: the image's own fail on this host (bcdboot: 0xC0E90002).
    # With /s and /target they write only the VHD, not the host's firmware entries or WinRE.
    Exec bcdboot.exe "$w\Windows" /s "$($L.Esp):" /f UEFI
    # WinRE on its own partition, as on a factory install (and on the source machine)
    $re = "$w\Windows\System32\Recovery\Winre.wim"
    if (Test-Path $re) {
        New-Item -ItemType Directory -Force "$($L.Rec):\Recovery\WindowsRE" | Out-Null
        Copy-Item -Force $re "$($L.Rec):\Recovery\WindowsRE\Winre.wim"
        Exec reagentc.exe /setreimage /path "$($L.Rec):\Recovery\WindowsRE" /target "$w\Windows"
    } else { Write-Warning "no Winre.wim in the image; the recovery partition stays empty" }

    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    New-Item -ItemType Directory "$($L.Data):\data" | Out-Null
    foreach ($i in 1..6) {
        $b = New-Object byte[] ((1 -shl $i) * 1MB); $rng.GetBytes($b)
        [IO.File]::WriteAllBytes("$($L.Data):\data\f$i.bin", $b)
    }
    Set-Content "$($L.Data):\data\readme.txt" 'ssdclone VMware test data'

    New-Item -ItemType Directory "$w\ssdtest" | Out-Null
    Copy-Item $exe, "$PSScriptRoot\guest.ps1" "$w\ssdtest\"
    Set-GuestMode "$w\ssdtest"
    # runs as SYSTEM at the end of setup: registers the startup and logon tasks
    New-Item -ItemType Directory -Force "$w\Windows\Setup\Scripts" | Out-Null
    Set-Content -Encoding ascii "$w\Windows\Setup\Scripts\SetupComplete.cmd" `
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\guest.ps1 -Event register'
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
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize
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
    New-Target
    Write-Host "built $Dir"
}

# after a change to ssdclone or guest.ps1: put the new ones into the installed source disk and
# start over with a blank target, without rebuilding Windows
function Payload {
    if (-not (Test-Path $tag)) { throw "no test VM in $Dir (run -Stage build first)" }
    if (Test-Running) { throw "the test VM is running" }
    Build-Guest
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk"
    try {
        $n = (Get-DiskImage $vhd | Get-Disk).Number
        $win = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' |
            Sort-Object Size -Descending | Select-Object -First 1
        if (-not $win.DriveLetter) {
            if (Test-Path "$($L.Win):\") { throw "drive $($L.Win): is in use" }
            $win | Set-Partition -NewDriveLetter $L.Win
            $win = Get-Partition -DiskNumber $n -PartitionNumber $win.PartitionNumber
        }
        Copy-Item -Force $exe, "$PSScriptRoot\guest.ps1" "$($win.DriveLetter):\ssdtest\"
        Set-GuestMode "$($win.DriveLetter):\ssdtest"
        Write-Host "refreshed $($win.DriveLetter):\ssdtest$(if ($GrowC) { ' (-GrowC)' })$(if ($BitLocker) { " (-BitLocker $BitLocker)" })"
    } finally { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk" }
    New-Target
}

function Write-Vmx([string[]]$disks, [string]$serial) {
    $lines = @(
        '.encoding = "UTF-8"', 'config.version = "8"', 'virtualHW.version = "16"',
        'displayName = "ssdclone-test"', 'guestOS = "windows9-64"', 'firmware = "efi"',
        'memsize = "4096"', 'numvcpus = "2"', 'msg.autoAnswer = "TRUE"', 'uuid.action = "keep"',
        'ethernet0.present = "FALSE"', 'usb.present = "FALSE"', 'sound.present = "FALSE"', 'floppy0.present = "FALSE"',
        'serial0.present = "TRUE"', 'serial0.fileType = "file"', "serial0.fileName = `"$serial`"",
        'nvme0.present = "TRUE"', 'pciBridge0.present = "TRUE"'
    )
    # NVMe sits behind a PCIe root port
    foreach ($b in 4..7) { $lines += "pciBridge$b.present = `"TRUE`"", "pciBridge$b.virtualDev = `"pcieRootPort`"", "pciBridge$b.functions = `"8`"" }
    for ($i = 0; $i -lt $disks.Count; $i++) { $lines += "nvme0:$i.present = `"TRUE`"", "nvme0:$i.fileName = `"$($disks[$i])`"" }
    Set-Content -Encoding utf8 $vmx $lines
}

function Start-Vm([string]$serial, [string]$expect) {
    $log = Join-Path $Dir $serial
    Remove-Item -ErrorAction SilentlyContinue $log
    $t0 = Get-Date
    Exec $vmrun -T ws start $vmx nogui
    $seen = 0
    do {
        Start-Sleep 15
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
    Write-Host ("VM powered off after {0:N0} min" -f ((Get-Date) - $t0).TotalMinutes)
    if (-not ((Test-Path $log) -and (Select-String -Quiet -SimpleMatch $expect $log))) { throw "the guest did not report '$expect' (see $log)" }
}

function Has([string[]]$names) { [bool]($names | Where-Object { $Stage -contains $_ }) }
if (Has 'all', 'build') { Build }
if (Has 'all', 'build', 'provision') { Provision }
if (Has 'payload') { Payload }
if (Has 'all', 'clone') {
    Write-Vmx 'source.vmdk', 'target.vmdk' 'serial-clone.log'
    Start-Vm 'serial-clone.log' 'PHASE clone OK'
}
if (Has 'all', 'boot') {
    # the new SSD goes into the old one's slot; the source is gone
    Write-Vmx 'target.vmdk' 'serial-boot.log'
    Start-Vm 'serial-boot.log' 'VERIFY OK'
    Write-Host "PASS: the VM booted from the clone and verified it$(if ($GrowC) { ' (--grow-c, C: extended)' })"
}
