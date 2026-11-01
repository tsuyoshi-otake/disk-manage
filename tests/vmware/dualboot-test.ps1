# Dual-boot VMware test VM mirroring the user's disk 0 (issue #22 / ALLOC-SPEC):
#   SATA (sata0:0), UEFI, GPT, one ~110 GB fixed VHD on X:, same partition order as the user:
#     MSR 128 MiB | EFI 100 MiB | C: Win11 eval 40 GiB | Recovery 1.2 GiB (Win11 WinRE)
#     | D: Win10 22H2 eval ~58 GiB (stands in for the user's Win7) | Recovery 0.85 GiB
# Win11's pagefile is placed on D:\pagefile.sys, like the user's machine. Both Windows are in
# the ESP's BCD (Win11 default, Win10 second).
#
# Stages (elevated pwsh 7, from the repo root):
#   all: build, provision, oobe11, oobe10, bcdexp
#   build: fixed VHD + partitions + DISM apply of both images (holds the heavy lock ~1 h)
#   provision: bcdboot both OSes into the ESP, BCD defaults, WinRE into both recovery
#          partitions, test data, guest payloads, unattends, Win11 pagefile -> D:
#   payload: refresh partmove.exe + guest*.ps1 inside the built VHD (after code changes)
#   oobe11: first Win11 boot (OOBE + autologon); guest records layout/BCD/WinRE/hashes
#   oobe10: first Win10 boot (BCD default flipped while the VHD is attached); guest records
#   bcdexp: the BCD experiment. In one VM run the Win11 guest moves the pagefile to C:,
#          reboots, shrinks D: by -ExpGB, slides it right with partmove, then boots Win10
#          once via bcdedit /bootsequence; the Win10 guest verifies it runs from the moved
#          partition (GUID + new offset, hashes) and powers off
#   bcdfin: one more Win11 boot; guest dumps the post-move state (needs nothing prepared)
#   alloccli: the full allocate flow inside Win11 — dry-run pagefile refusal, then the
#          real partmove allocate --from 5 --to 3 --size <AllocGB>G run, verify, boot Win10
#   mkcopy: clone the (pre-alloc) VHD+VMDK into $GuiDir for the GUI run
#   allocgui: boot the copy; the guest launches the real GUI in tester's session and the
#          CDP driver clicks through the wizard, screenshots each step, then verify+Win10
#   pfgui: on the GUI copy (after allocgui): pagefile -> D:, the GUI must show the refusal
#          with its remedy; cdp-pf.ps1 clicks 「ページファイルを移す」 and 「今すぐ再起動」 (issue #24)
#   diaggui: on the GUI copy: cdp-diag.ps1 clicks 「診断ファイルを作る」 on the logs screen; the
#          zip the GUI names must hold the listings + run log, nothing uncollected, and no
#          serial / computer / user name (issue #62). -GuiLang en runs it in English and
#          fails on any Japanese left in the window (#64)
#   winre: on the GUI copy: WinRE staged by reagentc itself (as on a Setup install), v0.3.2
#          allocate 128M (D: shrinks on every run; Windows could release only ~0.14 GiB of it by now) must fail at /setreimage (the user's host), the current build resumes
#          it (-OldPartmove: the v0.3.2 partmove.exe)
#
# Every stage that attaches the VHD or runs the VM takes the heavy lock
# (X:\disk-manage-locks\heavy) and waits for it like AGENTS-BRIEF.md says.
param(
    [string]$Iso11 = 'X:\Download\win11eval\win11-26h2-enterprise-eval-en-us.iso',
    [string]$Iso10 = 'X:\Download\win10eval\19045.2006.220908-0225.22h2_release_svc_refresh_CLIENTENTERPRISEEVAL_OEMRET_x64FRE_en-us.iso',
    [int]$Index11 = 1,
    [int]$Index10 = 1,
    [string]$Dir = 'X:\Virtual Machines\dualboot-test',
    [string]$GuiDir = 'X:\Virtual Machines\dualboot-gui',
    [int]$DiskGB = 110,
    [int]$ExpGB = 8,
    [int]$AllocGB = 30,
    [ValidateSet('all', 'build', 'provision', 'payload', 'oobe11', 'oobe10', 'bcdexp', 'bcdfin', 'alloccli', 'mkcopy', 'allocgui', 'pfgui', 'diaggui', 'winre')] [string[]]$Stage = 'all',
    [string]$OldPartmove = 'X:\rel032\partmove-0.3.2.exe',
    # the GUI stages' language (#64); the drivers match Japanese text, and only
    # diaggui knows the English strings (it also fails on any Japanese left)
    [ValidateSet('ja', 'en')] [string]$GuiLang = 'ja',
    [int]$WinreMemMB = 3072,
    [int]$TimeoutMin = 150,
    [int]$LockWaitMin = 300
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$vmw = 'C:\Program Files (x86)\VMware\VMware Workstation'
$vmrun = Join-Path $vmw 'vmrun.exe'
$vhd = Join-Path $Dir 'source.vhd'
$vmx = Join-Path $Dir 'dualboot-test.vmx'
$tag = Join-Path $Dir '.dualboot-test'
$exe = "$repo\target\guest\release\partmove.exe"
$lock = 'X:\disk-manage-locks\heavy'
# host drive letters used while the VHD is attached
$L = @{ Esp = 'V'; Win = 'W'; Rec11 = 'Y'; Win10 = 'U'; Rec10 = 'T' }
$idsFile = Join-Path $Dir 'ids.json'
$recGpt = '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'

# layout in MiB, same order as the user's disk 0
$Sz = @{ Msr = 128; Efi = 100; Win = 40 * 1024; Rec11 = 1228; Win10 = 58 * 1024; Rec10 = 870 }

function Invoke-DP([string]$script) {
    $f = Join-Path $env:TEMP 'dbt-dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
function Exec([string]$exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $args failed (exit $LASTEXITCODE)" }
}
function Test-Running([string]$Vmx = $vmx) { [bool]((& $vmrun -T ws list) -match [regex]::Escape($Vmx)) }

# --- the heavy lock: one host-side disk/VM user at a time, see AGENTS-BRIEF.md ---
function Enter-Lock {
    $t0 = Get-Date
    while ($true) {
        if (mkdir $lock -ErrorAction SilentlyContinue) {
            Set-Content "$lock\owner.txt" "dualboot - dualboot-test.ps1 -Stage $($Stage -join ',') - started $(Get-Date -Format o)"
            return
        }
        if (((Get-Date) - $t0).TotalMinutes -gt $LockWaitMin) { throw "the heavy lock is still held after $LockWaitMin min: $(Get-Content "$lock\owner.txt" -ErrorAction SilentlyContinue)" }
        Write-Host "heavy lock held by: $(Get-Content "$lock\owner.txt" -ErrorAction SilentlyContinue) - waiting"
        Start-Sleep 120
    }
}
function Exit-Lock { Remove-Item -Recurse -Force $lock -ErrorAction SilentlyContinue }

# give the partition any free letter (its current one if it has one); returns the letter
function Give-Letter($p, [int]$n, [string]$preferred) {
    if ($p.DriveLetter) { return $p.DriveLetter }
    foreach ($x in @($preferred) + ('S', 'R', 'Q', 'P', 'O', 'N', 'M', 'K', 'J', 'I', 'H')) {
        if (Test-Path "${x}:\") { continue }
        $p | Set-Partition -NewDriveLetter $x -ErrorAction SilentlyContinue
        $q = Get-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber
        if ($q.DriveLetter) { return $q.DriveLetter }
    }
    throw "no free drive letter for partition $($p.PartitionNumber) on disk $n"
}
function Mount-Vhd([string]$Path = $vhd) {
    Invoke-DP "select vdisk file=`"$Path`"`nattach vdisk"
    Start-Sleep 3 # let mountmgr finish auto-mounting the volumes
    $n = (Get-DiskImage $Path | Get-Disk).Number
    # the ESP needs some letter for bcdboot/bcdedit (mountmgr remembers letters, so V:
    # may be taken by an unrelated volume)
    $esp = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
    $script:EspLetter = Give-Letter $esp $n $L.Esp
    $n
}
function Dismount-Vhd([string]$Path = $vhd) {
    for ($i = 0; $i -lt 5; $i++) {
        Invoke-DP "select vdisk file=`"$Path`"`ndetach vdisk"
        if (-not (Get-DiskImage $Path).Attached) { return }
        Start-Sleep 5
    }
    throw "cannot detach $Path"
}
function Ids { Get-Content $idsFile -Raw | ConvertFrom-Json }
# letter of the Win11 (resp. Win10) volume while attached; mounts them if Windows did not
function Vol-Letter([int]$n, [string]$guid, [string]$letter) {
    $p = Get-Partition -DiskNumber $n | Where-Object { "$($_.Guid)" -eq $guid }
    if (-not $p) { throw "partition $guid not on disk $n" }
    Give-Letter $p $n $letter
}
function Set-BcdDefault([string]$which) {
    $ids = Ids
    $bcd = "$($script:EspLetter):\EFI\Microsoft\Boot\BCD"
    $id = $ids.$which
    Exec bcdedit.exe /store $bcd /set '{bootmgr}' default $id | Out-Null
    Write-Host "BCD default -> $which ($id)"
}

$unattend11 = @'
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>DBT-WIN11</ComputerName>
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
            <Password><Value>dualboot-test</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <Username>tester</Username>
        <Password><Value>dualboot-test</Value><PlainText>true</PlainText></Password>
        <LogonCount>99</LogonCount>
      </AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <CommandLine>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\guest11.ps1 -Event register</CommandLine>
        </SynchronousCommand>
        <SynchronousCommand wcm:action="add">
          <Order>2</Order>
          <CommandLine>schtasks.exe /run /tn dbtest-onlogon</CommandLine>
        </SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
'@
$unattend10 = $unattend11 -replace 'DBT-WIN11', 'DBT-WIN10' -replace 'guest11\.ps1', 'guest10.ps1'

function Build-Guest {
    # static CRT: a fresh Windows has no VC++ runtime
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try { Exec cargo build --release --bin partmove --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\guest" }
    finally { Remove-Item Env:RUSTFLAGS }
}

function Build {
    if ((Test-Path $Dir) -and -not (Test-Path $tag) -and (Get-ChildItem -Force $Dir)) {
        throw "$Dir exists and is not a dualboot-test directory; refusing to touch it"
    }
    if (Test-Running) { throw "the test VM is running" }
    foreach ($letter in $L.Values) { if (Test-Path "${letter}:\") { throw "drive ${letter}: is in use (change `$L in this script)" } }
    if (-not (Test-Path $Iso11)) { throw "no ISO at $Iso11" }
    if (-not (Test-Path $Iso10)) { throw "no ISO at $Iso10" }
    Build-Guest

    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" }
    if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
    New-Item -ItemType Directory $Dir | Out-Null
    New-Item -ItemType File $tag | Out-Null

    Write-Host "creating a $DiskGB GB fixed VHD (zero-filled: takes a while on a HDD)"
    Invoke-DP "create vdisk file=`"$vhd`" maximum=$($DiskGB * 1024) type=fixed`nattach vdisk`nconvert gpt"
    $n = (Get-DiskImage $vhd | Get-Disk).Number
    # diskpart creates an MSR on `convert gpt`; delete it so the layout matches the user's
    # order exactly (MSR first, then EFI)
    $msr = Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Where-Object GptType -eq '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'
    Invoke-DP @"
select disk $n
$(if ($msr) { "select partition $($msr.PartitionNumber)`ndelete partition override" })
create partition msr size=$($Sz.Msr)
create partition efi size=$($Sz.Efi)
format fs=fat32 quick label=System
assign letter=$($L.Esp)
create partition primary size=$($Sz.Win)
format fs=ntfs quick label=Windows
assign letter=$($L.Win)
create partition primary size=$($Sz.Rec11)
format fs=ntfs quick label=Recovery11
assign letter=$($L.Rec11)
create partition primary size=$($Sz.Win10)
format fs=ntfs quick label=Win10
assign letter=$($L.Win10)
create partition primary size=$($Sz.Rec10)
format fs=ntfs quick label=Recovery10
assign letter=$($L.Rec10)
"@
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType, Guid -AutoSize

    $img = Mount-DiskImage $Iso11 -PassThru
    try {
        $src = ($img | Get-Volume).DriveLetter
        $wim = "${src}:\sources\install.wim", "${src}:\sources\install.esd" | Where-Object { Test-Path $_ } | Select-Object -First 1
        dism /English /Get-WimInfo "/WimFile:$wim" "/Index:$Index11" | Select-String 'Name|Version|Size'
        Write-Host "applying the Windows 11 image to $($L.Win): (10-20 minutes on a HDD)"
        Exec dism /English /Apply-Image "/ImageFile:$wim" "/Index:$Index11" "/ApplyDir:$($L.Win):\"
    } finally { Dismount-DiskImage $Iso11 | Out-Null }
    $img = Mount-DiskImage $Iso10 -PassThru
    try {
        $src = ($img | Get-Volume).DriveLetter
        $wim = "${src}:\sources\install.wim", "${src}:\sources\install.esd" | Where-Object { Test-Path $_ } | Select-Object -First 1
        dism /English /Get-WimInfo "/WimFile:$wim" "/Index:$Index10" | Select-String 'Name|Version|Size'
        Write-Host "applying the Windows 10 image to $($L.Win10): (10-20 minutes on a HDD)"
        Exec dism /English /Apply-Image "/ImageFile:$wim" "/Index:$Index10" "/ApplyDir:$($L.Win10):\"
    } finally { Dismount-DiskImage $Iso10 | Out-Null }
}

function Provision {
    if (-not (Get-DiskImage $vhd).Attached) { $n = Mount-Vhd } else { $n = (Get-DiskImage $vhd | Get-Disk).Number }
    # resolve the four data partitions by disk order: Win11, rec11, Win10, rec10
    $np = @(Get-Partition -DiskNumber $n | Where-Object { $_.GptType -in '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}', '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}' } | Sort-Object Offset)
    $esp = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
    $w = "$(Give-Letter $np[0] $n $L.Win):"
    $y = Give-Letter $np[1] $n $L.Rec11
    $u = "$(Give-Letter $np[2] $n $L.Win10):"
    $t = Give-Letter $np[3] $n $L.Rec10
    $v = "$(Give-Letter $esp $n $L.Esp):"
    # the host's bcdboot/reagentc: the image's own fail on this host (boot-test.ps1).
    # They write only the VHD's ESP / target registry.
    Exec bcdboot.exe "$w\Windows" /s "$v" /f UEFI
    Exec bcdboot.exe "$u\Windows" /s "$v" /f UEFI /addlast
    # find the two loader GUIDs in the store on the VHD's ESP (bcdedit /store edits only
    # that file; the host's own boot data is never touched)
    $bcd = "$v\EFI\Microsoft\Boot\BCD"
    $enum = bcdedit.exe /store $bcd /enum osloader /v | Out-String
    # per entry: its {guid}, its device letter (partition=X:), its description. Either signal
    # identifies the install; the field names stay English on a ja-JP host.
    $id11 = $null; $id10 = $null
    foreach ($block in ($enum -split "`r?`n\s*`r?`n")) {
        $g = [regex]::Match($block, '\{[0-9a-fA-F-]{36}\}').Value
        if (-not $g) { continue }
        $dl = [regex]::Match($block, 'partition=([A-Z]):').Groups[1].Value
        if ($dl -eq $L.Win -or $block -match 'description\s+[^\r\n]*Windows 11') { $id11 = $g }
        if ($dl -eq $L.Win10 -or $block -match 'description\s+[^\r\n]*Windows 10') { $id10 = $g }
    }
    if (-not $id11 -or -not $id10 -or $id11 -eq $id10) { $enum; throw 'did not find both Windows loader entries in the ESP BCD' }
    Exec bcdedit.exe /store $bcd /set '{bootmgr}' default $id11 | Out-Null
    Exec bcdedit.exe /store $bcd /set '{bootmgr}' timeout 3 | Out-Null
    Exec bcdedit.exe /store $bcd /set '{bootmgr}' displayorder $id11 $id10 | Out-Null
    # Win10 22H2 bugchecks 0x7E/c0000094 in early kernel bring-up under this
    # hypervisor (a starved synthetic timer makes the clock calibration divide
    # by zero). Keep it on the platform clock so boot never takes that path.
    foreach ($opt in 'useplatformclock', 'useplatformtick', 'disabledynamictick') {
        Exec bcdedit.exe /store $bcd /set $id10 $opt true | Out-Null
    }
    $p11 = $np[0]; $p10 = $np[2]
    @{ win11 = $id11; win10 = $id10; win10part = "$($p10.Guid)"; win11part = "$($p11.Guid)"; expGB = $ExpGB } |
        ConvertTo-Json | Set-Content $idsFile
    Write-Host "BCD: win11=$id11 win10=$id10 (default win11, timeout 3)"

    # WinRE into each recovery partition, registered against its own install
    foreach ($r in @(@($w, $y), @($u, $t))) {
        $re = "$($r[0])\Windows\System32\Recovery\Winre.wim"
        if (Test-Path $re) {
            New-Item -ItemType Directory -Force "$($r[1]):\Recovery\WindowsRE" | Out-Null
            Copy-Item -Force $re "$($r[1]):\Recovery\WindowsRE\Winre.wim"
            Exec reagentc.exe /setreimage /path "$($r[1]):\Recovery\WindowsRE" /target "$($r[0])\Windows"
        } else { Write-Warning "no Winre.wim under $($r[0])\Windows; that recovery partition stays empty" }
    }

    # test data on the Win10 volume: random files + a readme, hashed later inside the VM
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    New-Item -ItemType Directory "$u\data" | Out-Null
    foreach ($i in 1..6) {
        $b = New-Object byte[] ((1 -shl $i) * 1MB); $rng.GetBytes($b)
        [IO.File]::WriteAllBytes("$u\data\f$i.bin", $b)
    }
    Set-Content "$u\data\readme.txt" 'dualboot VMware test data'

    # payloads
    New-Item -ItemType Directory "$w\ssdtest" | Out-Null
    Copy-Item $exe, "$PSScriptRoot\guest11.ps1", $idsFile "$w\ssdtest\"
    New-Item -ItemType Directory "$u\ssdtest" | Out-Null
    Copy-Item "$PSScriptRoot\guest10.ps1", $idsFile "$u\ssdtest\"
    # runs as SYSTEM at the end of setup: registers the startup and logon tasks
    New-Item -ItemType Directory -Force "$w\Windows\Setup\Scripts" | Out-Null
    Set-Content -Encoding ascii "$w\Windows\Setup\Scripts\SetupComplete.cmd" `
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\guest11.ps1 -Event register'
    New-Item -ItemType Directory -Force "$w\Windows\Panther" | Out-Null
    Set-Content -Encoding utf8 "$w\Windows\Panther\unattend.xml" $unattend11
    New-Item -ItemType Directory -Force "$u\Windows\Setup\Scripts" | Out-Null
    Set-Content -Encoding ascii "$u\Windows\Setup\Scripts\SetupComplete.cmd" `
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\guest10.ps1 -Event register'
    New-Item -ItemType Directory -Force "$u\Windows\Panther" | Out-Null
    Set-Content -Encoding utf8 "$u\Windows\Panther\unattend.xml" $unattend10

    # Win11's pagefile on D: like the user's machine (D: = the Win10 volume in Win11's view)
    reg.exe load HKLM\dbtoff "$w\Windows\System32\config\SYSTEM" | Out-Null
    try {
        reg.exe add 'HKLM\dbtoff\ControlSet001\Control\Session Manager\Memory Management' /v PagingFiles /t REG_MULTI_SZ /d 'D:\pagefile.sys 4096 4096' /f | Out-Null
    } finally { reg.exe unload HKLM\dbtoff | Out-Null }

    # first boot mode
    Set-Content "$w\ssdtest\mode.txt" 'oobe'
    Set-Content "$u\ssdtest\mode.txt" 'oobe'

    # recovery partitions: proper type GUID + hidden/no-letter attributes, letters removed
    foreach ($letter in $y, $t) {
        $rec = (Get-Partition -DiskNumber $n | Where-Object DriveLetter -eq $letter).PartitionNumber
        Invoke-DP @"
select disk $n
select partition $rec
remove letter=$letter
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
"@
    }
    Get-Partition -DiskNumber $n | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize
    Dismount-Vhd

    # a fixed VHD is the raw disk followed by a 512-byte footer: VMware reads it as a flat extent
    $bytes = [int64]$DiskGB * 1GB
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

# refresh partmove.exe and the guest scripts inside the built VHD after code changes
function Payload {
    if (-not (Test-Path $tag)) { throw "no test VM in $Dir (run -Stage build first)" }
    if (Test-Running) { throw "the test VM is running" }
    Build-Guest
    $n = Mount-Vhd
    try {
        $ids = Ids
        $w = Vol-Letter $n $ids.win11part $L.Win
        $u = Vol-Letter $n $ids.win10part $L.Win10
        Copy-Item -Force $exe, "$PSScriptRoot\guest11.ps1", "$PSScriptRoot\cdp-gui.ps1", "$PSScriptRoot\gui-launch.ps1", $idsFile "${w}:\ssdtest\"
        Set-Content "${w}:\ssdtest\gui-lang.txt" $GuiLang
        if (Test-Path "$repo\gui\target\debug\disk-manage-gui.exe") { Copy-Item -Force "$repo\gui\target\debug\disk-manage-gui.exe" "${w}:\ssdtest\" }
        Copy-Item -Force "$PSScriptRoot\guest10.ps1", $idsFile "${u}:\ssdtest\"
        Write-Host "refreshed ${w}:\ssdtest and ${u}:\ssdtest"
    } finally { Dismount-Vhd }
}

function Write-Vmx([string]$serial, [string]$Vmx = $vmx, [string]$Disk = 'source.vmdk', [string]$Name = 'dualboot-test', [int]$MemMB = 4096) {
    $lines = @(
        '.encoding = "UTF-8"', 'config.version = "8"', 'virtualHW.version = "16"',
        "displayName = `"$Name`"", 'guestOS = "windows9-64"', 'firmware = "efi"',
        "memsize = `"$MemMB`"", 'numvcpus = "2"', 'msg.autoAnswer = "TRUE"', 'uuid.action = "keep"',
        'ethernet0.present = "FALSE"', 'usb.present = "FALSE"', 'sound.present = "FALSE"', 'floppy0.present = "FALSE"',
        'serial0.present = "TRUE"', 'serial0.fileType = "file"', "serial0.fileName = `"$serial`"",
        'sata0.present = "TRUE"', 'sata0:0.present = "TRUE"', "sata0:0.fileName = `"$Disk`"",
        # record virtual-timer delivery rates in vmware.log (the Win10 bring-up
        # crash is a starved synthetic timer; this shows whether it recurs)
        'timeTracker.periodicStats = "TRUE"', 'timeTracker.statInterval = "1"'
    )
    if ($Vmx -ne $vmx) {
        # the copy must not collide with the original's identities
        $b = [guid]::NewGuid().ToByteArray() | ForEach-Object { $_.ToString('x2') }
        $lines += "uuid.bios = `"$($b[0..7] -join ' ')-$($b[8..15] -join ' ')`""
    }
    Set-Content -Encoding utf8 $Vmx $lines
}

function Start-Vm([string]$serial, [string]$expect, [int]$BsodRetries = 0, [string]$Vmx = $vmx, [string]$Vdir = $Dir) {
    $log = Join-Path $Vdir $serial
    $vmlog = Join-Path $Vdir 'vmware.log'
    Remove-Item -ErrorAction SilentlyContinue $log
    for ($attempt = 1; $attempt -le 1 + $BsodRetries; $attempt++) {
        # vmware.log rotates on every power-on, so a WinBSOD line always
        # belongs to the attempt that just started
        Exec $vmrun -T ws start $Vmx nogui
        $t0 = Get-Date; $seen = 0; $bsod = $false
        do {
            Start-Sleep 15
            if (Test-Path $log) {
                $lines = @(Get-Content $log)
                $lines | Select-Object -Skip $seen | ForEach-Object { Write-Host "  guest | $_" }
                $seen = $lines.Count
            }
            if ((Test-Path $vmlog) -and (Select-String -Quiet -Path $vmlog -SimpleMatch 'WinBSOD')) {
                $bsod = $true; break
            }
            if ((Get-Date) - $t0 -gt [timespan]::FromMinutes($TimeoutMin)) {
                & $vmrun -T ws stop $Vmx hard
                throw "VM still running after $TimeoutMin minutes"
            }
        } while (Test-Running $Vmx)
        if (Test-Path $log) { Get-Content $log | Select-Object -Skip $seen | ForEach-Object { Write-Host "  guest | $_" } }
        if (-not $bsod) { break }          # powered off on its own: the guest finished
        # a fresh OOBE image freezes on the BSOD instead of rebooting; setup
        # tolerates the power cut, so just roll the dice again
        & $vmrun -T ws stop $Vmx hard | Out-Null
        Write-Host "guest bugchecked (attempt $attempt); hard-restarting"
        Start-Sleep 5
    }
    Write-Host ("VM powered off after {0:N0} min" -f ((Get-Date) - $t0).TotalMinutes)
    if (-not ((Test-Path $log) -and (Select-String -Quiet -SimpleMatch $expect $log))) { throw "the guest did not report '$expect' (see $log)" }
}

function Has([string[]]$names) { [bool]($names | Where-Object { $Stage -contains $_ }) }
# every stage attaches the VHD or runs the VM: hold the heavy lock for the whole script run
Enter-Lock
try {
    if (Has 'all', 'build') { Build }
    if (Has 'all', 'build', 'provision') { Provision }
    if (Has 'payload') { Payload }
    if (Has 'all', 'oobe11') {
        $n = Mount-Vhd; try {
            $ids = Ids
            Set-Content "$(Vol-Letter $n $ids.win11part $L.Win):\ssdtest\mode.txt" 'oobe'
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd }
        Write-Vmx 'serial-oobe11.log'
        Start-Vm 'serial-oobe11.log' 'OOBE11 OK'
    }
    if (Has 'all', 'oobe10') {
        $n = Mount-Vhd; try {
            $ids = Ids
            Set-Content "$(Vol-Letter $n $ids.win10part $L.Win10):\ssdtest\mode.txt" 'oobe'
            Set-BcdDefault 'win10'
        } finally { Dismount-Vhd }
        Write-Vmx 'serial-oobe10.log'
        # Win10 bring-up under this hypervisor dice-rolls on the timer
        # calibration bugcheck; keep restarting until a boot survives
        Start-Vm 'serial-oobe10.log' 'OOBE10 OK' 8
    }
    if (Has 'all', 'bcdexp') {
        $n = Mount-Vhd; try {
            $ids = Ids
            $w = Vol-Letter $n $ids.win11part $L.Win
            Set-Content "${w}:\ssdtest\mode.txt" 'bcdexp'
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\step.txt", "${w}:\ssdtest\pm-d.journal"
            Set-Content "$(Vol-Letter $n $ids.win10part $L.Win10):\ssdtest\mode.txt" 'expverify'
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd }
        Write-Vmx 'serial-bcdexp.log'
        Start-Vm 'serial-bcdexp.log' 'WIN10 VERIFY OK' 8
    }
    if (Has 'bcdfin') {
        # nothing to prepare: default is win11, mode=bcdexp, step=after10 from the last run
        Write-Vmx 'serial-bcdfin.log'
        Start-Vm 'serial-bcdfin.log' 'BCDEXP DONE'
    }
    if (Has 'alloccli') {
        $n = Mount-Vhd; try {
            $ids = Ids
            $w = Vol-Letter $n $ids.win11part $L.Win
            $u = Vol-Letter $n $ids.win10part $L.Win10
            Set-Content "${w}:\ssdtest\mode.txt" 'alloc'
            Remove-Item -ErrorAction SilentlyContinue "${u}:\ssdtest\win10-ran.txt"
            $step = (Get-Content "${w}:\ssdtest\step.txt" -Raw -ErrorAction SilentlyContinue)
            if ($step) {
                # a mid-composite state is on disk: keep step.txt + alloc.json so
                # the guest resumes the journal instead of re-planning a move
                Write-Host "alloc already in flight (step '$($step.Trim())'); resuming"
            } else {
                Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\alloc.json"
                # win10 will sit another --size GiB to the right: fold that into the
                # shift its expverify expects (OldOffset + Shift = post-alloc offset)
                $exp10 = Get-Content "${u}:\ssdtest\expect.json" -Raw | ConvertFrom-Json
                $exp10.Shift = [int64]$exp10.Shift + [int64]$AllocGB * 1GB
                $exp10 | ConvertTo-Json -Depth 5 | Set-Content "${u}:\ssdtest\expect.json"
                # geometry after allocate 0 --from <win10> --to <C:> --size 30G:
                # the donor slides right by exactly the size, C: grows by it
                $c = Get-Partition -DiskNumber $n | Where-Object DriveLetter -eq $w
                $p10 = Get-Partition -DiskNumber $n | Where-Object { "$($_.Guid)" -eq $ids.win10part }
                $size = [int64]$AllocGB * 1GB
                @{ CSize = [int64]$c.Size + $size; DOffset = [int64]$p10.Offset + $size; DSize = [int64]$p10.Size - $size } |
                    ConvertTo-Json | Set-Content "${w}:\ssdtest\alloc-expect.json"
            }
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd }
        Write-Vmx 'serial-alloc.log'
        # the flow needs several VM sessions: win10's verify powers the VM off,
        # then win11 boots once more so 'after10' can see its marker and finish.
        # Each power-on truncates serial-alloc.log, so stash each session's.
        $done = $false
        for ($i = 0; $i -lt 6 -and -not $done; $i++) {
            try { Start-Vm 'serial-alloc.log' 'ALLOC DONE' 8; $done = $true }
            catch {
                Write-Host "session $i ended without ALLOC DONE ($_); the guest state machine continues on the next boot"
                Copy-Item -Force -ErrorAction SilentlyContinue "$Dir\serial-alloc.log" "$Dir\serial-alloc.$i.log"
            }
        }
        if (-not $done) { throw "the guest never reported ALLOC DONE" }
    }
    if (Has 'mkcopy') {
        if (Test-Running) { throw "the test VM is running" }
        New-Item -ItemType Directory -Force $GuiDir | Out-Null
        $gvhd = Join-Path $GuiDir 'gui.vhd'
        if (Test-Path $gvhd) { throw "$gvhd exists; delete $GuiDir first for a fresh copy" }
        Write-Host "copying the VHD to $gvhd (110 GB, a while on a HDD)"
        Copy-Item $vhd $gvhd
        $gvmdk = Join-Path $GuiDir 'gui.vmdk'
        (Get-Content (Join-Path $Dir 'source.vmdk') -Raw) -replace 'source\.vhd', 'gui.vhd' | Set-Content -Encoding ascii $gvmdk
        Copy-Item $idsFile (Join-Path $GuiDir 'ids.json')
        Write-Host "GUI copy staged in $GuiDir"
    }
    if (Has 'allocgui') {
        $gvhd = Join-Path $GuiDir 'gui.vhd'
        $gvmx = Join-Path $GuiDir 'gui.vmx'
        if (-not (Test-Path $gvhd)) { throw "no GUI copy at $gvhd (run -Stage mkcopy first)" }
        if (Test-Running $gvmx) { throw "the GUI VM is running" }
        $n = Mount-Vhd $gvhd; try {
            $ids = Ids
            $w = Vol-Letter $n $ids.win11part $L.Win
            $u = Vol-Letter $n $ids.win10part $L.Win10
            Set-Content "${w}:\ssdtest\mode.txt" 'guirun'
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\step.txt", "${w}:\ssdtest\gui-done.txt",
                "${w}:\ssdtest\alloc.json", "${w}:\ssdtest\cdp-gui.log", "${w}:\ssdtest\gui-launch.log"
            if (Test-Path "${w}:\ssdtest\shots") { Remove-Item -Recurse -Force "${w}:\ssdtest\shots" }
            Remove-Item -ErrorAction SilentlyContinue "${u}:\ssdtest\win10-ran.txt"
            $exp10 = Get-Content "${u}:\ssdtest\expect.json" -Raw | ConvertFrom-Json
            $exp10.Shift = [int64]$exp10.Shift + [int64]$AllocGB * 1GB
            $exp10 | ConvertTo-Json -Depth 5 | Set-Content "${u}:\ssdtest\expect.json"
            $c = Get-Partition -DiskNumber $n | Where-Object DriveLetter -eq $w
            $p10 = Get-Partition -DiskNumber $n | Where-Object { "$($_.Guid)" -eq $ids.win10part }
            $size = [int64]$AllocGB * 1GB
            @{ CSize = [int64]$c.Size + $size; DOffset = [int64]$p10.Offset + $size; DSize = [int64]$p10.Size - $size } |
                ConvertTo-Json | Set-Content "${w}:\ssdtest\alloc-expect.json"
            # the e2e GUI build + driver scripts + a current partmove.exe ride
            # along in the payload (find_cli looks next to disk-manage-gui.exe)
            Copy-Item -Force $exe, "$PSScriptRoot\cdp-gui.ps1", "$PSScriptRoot\gui-launch.ps1", "$PSScriptRoot\guest10.ps1",
                "$PSScriptRoot\guest11.ps1", $idsFile "${w}:\ssdtest\"
            Set-Content "${w}:\ssdtest\gui-lang.txt" $GuiLang
            Copy-Item -Force "$repo\gui\target\debug\disk-manage-gui.exe" "${w}:\ssdtest\"
            Copy-Item -Force "$PSScriptRoot\guest10.ps1", $idsFile "${u}:\ssdtest\"
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd $gvhd }
        Write-Vmx 'serial-gui.log' $gvmx 'gui.vmdk' 'dualboot-gui'
        $done = $false
        for ($i = 0; $i -lt 6 -and -not $done; $i++) {
            try { Start-Vm 'serial-gui.log' 'GUIRUN DONE' 8 $gvmx $GuiDir; $done = $true }
            catch {
                Write-Host "gui session $i ended without GUIRUN DONE ($_); the guest state machine continues on the next boot"
                Copy-Item -Force -ErrorAction SilentlyContinue "$GuiDir\serial-gui.log" "$GuiDir\serial-gui.$i.log"
            }
        }
        if (-not $done) { throw "the guest never reported GUIRUN DONE" }
        # pull the screenshots off the copy for the report
        $shotsOut = "$repo\..\reports\gui-shots"
        $n = Mount-Vhd $gvhd; try {
            $w = Vol-Letter $n $ids.win11part $L.Win
            New-Item -ItemType Directory -Force $shotsOut | Out-Null
            Copy-Item "${w}:\ssdtest\shots\vm-*.png" $shotsOut -Force -ErrorAction SilentlyContinue
            Get-ChildItem $shotsOut | Select-Object Name, Length | Format-Table -AutoSize
        } finally { Dismount-Vhd $gvhd }
    }
    if (Has 'pfgui') {
        $gvhd = Join-Path $GuiDir 'gui.vhd'
        $gvmx = Join-Path $GuiDir 'gui.vmx'
        if (-not (Test-Path $gvhd)) { throw "no GUI copy at $gvhd (run -Stage mkcopy,allocgui first)" }
        if (Test-Running $gvmx) { throw "the GUI VM is running" }
        Build-Guest
        $n = Mount-Vhd $gvhd; try {
            $ids = Ids
            $w = Vol-Letter $n $ids.win11part $L.Win
            Set-Content "${w}:\ssdtest\mode.txt" 'pfgui'
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\step.txt", "${w}:\ssdtest\pf-phase.txt",
                "${w}:\ssdtest\pf-fix.txt", "${w}:\ssdtest\pf-verify.txt", "${w}:\ssdtest\cdp-pf.log"
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\shots\vm-pf-*.png"
            Copy-Item -Force $exe, "$PSScriptRoot\cdp-pf.ps1", "$PSScriptRoot\gui-launch.ps1", "$PSScriptRoot\guest11.ps1", $idsFile "${w}:\ssdtest\"
            Set-Content "${w}:\ssdtest\gui-lang.txt" $GuiLang
            Copy-Item -Force "$repo\gui\target\debug\disk-manage-gui.exe" "${w}:\ssdtest\"
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd $gvhd }
        Write-Vmx 'serial-pf.log' $gvmx 'gui.vmdk' 'dualboot-gui'
        # the GUI restart is a guest reboot, not a power-off: one VM session covers it
        $done = $false
        for ($i = 0; $i -lt 3 -and -not $done; $i++) {
            try { Start-Vm 'serial-pf.log' 'PFGUI DONE' 0 $gvmx $GuiDir; $done = $true }
            catch {
                Write-Host "pf session $i ended without PFGUI DONE ($_)"
                Copy-Item -Force -ErrorAction SilentlyContinue "$GuiDir\serial-pf.log" "$GuiDir\serial-pf.$i.log"
            }
        }
        $shotsOut = "$repo\..\reports\gui-shots\pf-vm"
        $n = Mount-Vhd $gvhd; try {
            $w = Vol-Letter $n $ids.win11part $L.Win
            New-Item -ItemType Directory -Force $shotsOut | Out-Null
            Copy-Item "${w}:\ssdtest\shots\vm-pf-*.png", "${w}:\ssdtest\cdp-pf.log", "${w}:\ssdtest\guest.log" $shotsOut -Force -ErrorAction SilentlyContinue
            Get-ChildItem $shotsOut | Select-Object Name, Length | Format-Table -AutoSize
        } finally { Dismount-Vhd $gvhd }
        if (-not $done) { throw "the guest never reported PFGUI DONE" }
    }
    if (Has 'diaggui') {
        $gvhd = Join-Path $GuiDir 'gui.vhd'
        $gvmx = Join-Path $GuiDir 'gui.vmx'
        if (-not (Test-Path $gvhd)) { throw "no GUI copy at $gvhd (run -Stage mkcopy,allocgui first)" }
        if (Test-Running $gvmx) { throw "the GUI VM is running" }
        Build-Guest
        $n = Mount-Vhd $gvhd; try {
            $ids = Ids
            $w = Vol-Letter $n $ids.win11part $L.Win
            Set-Content "${w}:\ssdtest\mode.txt" 'diaggui'
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\step.txt", "${w}:\ssdtest\diag-gui.txt", "${w}:\ssdtest\cdp-diag.log"
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\shots\vm-diag-*.png"
            Copy-Item -Force $exe, "$PSScriptRoot\cdp-diag.ps1", "$PSScriptRoot\gui-launch.ps1", "$PSScriptRoot\guest11.ps1", $idsFile "${w}:\ssdtest\"
            Set-Content "${w}:\ssdtest\gui-lang.txt" $GuiLang
            Copy-Item -Force "$repo\gui\target\debug\disk-manage-gui.exe" "${w}:\ssdtest\"
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd $gvhd }
        Write-Vmx 'serial-diag.log' $gvmx 'gui.vmdk' 'dualboot-gui'
        $done = $false
        try { Start-Vm 'serial-diag.log' 'DIAGGUI DONE' 0 $gvmx $GuiDir; $done = $true }
        catch { Write-Host "diag session ended without DIAGGUI DONE ($_)" }
        $shotsOut = "$repo\..\reports\gui-shots\diag-vm"
        $n = Mount-Vhd $gvhd; try {
            $w = Vol-Letter $n $ids.win11part $L.Win
            New-Item -ItemType Directory -Force $shotsOut | Out-Null
            Copy-Item "${w}:\ssdtest\shots\vm-diag-*.png", "${w}:\ssdtest\cdp-diag.log", "${w}:\ssdtest\guest.log" $shotsOut -Force -ErrorAction SilentlyContinue
            Get-ChildItem $shotsOut | Select-Object Name, Length | Format-Table -AutoSize
        } finally { Dismount-Vhd $gvhd }
        if (-not $done) { throw "the guest never reported DIAGGUI DONE" }
    }
    if (Has 'winre') {
        $gvhd = Join-Path $GuiDir 'gui.vhd'
        $gvmx = Join-Path $GuiDir 'gui.vmx'
        if (-not (Test-Path $gvhd)) { throw "no GUI copy at $gvhd" }
        if (-not (Test-Path $OldPartmove)) { throw "no v0.3.2 partmove at $OldPartmove" }
        if (Test-Running $gvmx) { throw "the GUI VM is running" }
        Build-Guest
        $n = Mount-Vhd $gvhd; try {
            $ids = Ids
            $w = Vol-Letter $n $ids.win11part $L.Win
            Set-Content "${w}:\ssdtest\mode.txt" 'winre'
            Remove-Item -ErrorAction SilentlyContinue "${w}:\ssdtest\step.txt", "${w}:\ssdtest\winre.json"
            Copy-Item -Force $exe, "$PSScriptRoot\guest11.ps1", $idsFile "${w}:\ssdtest\"
            Copy-Item -Force $OldPartmove "${w}:\ssdtest\pm032.exe"
            Set-BcdDefault 'win11'
        } finally { Dismount-Vhd $gvhd }
        Write-Vmx 'serial-winre.log' $gvmx 'gui.vmdk' 'dualboot-gui' $WinreMemMB
        Start-Vm 'serial-winre.log' 'WINRE DONE' 0 $gvmx $GuiDir
    }
} finally { Exit-Lock }
