# The WinPE boot media (issue #14) under VMware, after tests\media-vhdx-test.ps1
# verified the tree on a VHDX. This script builds its own media VHD — a .vhd is
# raw sectors + a footer so VMware flat-maps it (a VHDX is not) — with the same
# `partmove media --to` the VHDX test ran, plus a media-test.cmd the banner's
# test hook picks up (the media must be built with PARTMOVE_MEDIA_TEST_HOOK=1).
# The VM is UEFI and the VHD is its only boot disk: the cmd shell must come up
# and partmove/ssdclone must run from PATH inside the image. WinRE has no serial
# port driver, so the hook reports into media-test.log on the media itself.
#
# Elevated, from the repo root:
#   pwsh -File tests\vmware\media-test.ps1 [-Stage <stage>[,<stage>...]]
#   all (default): media, boot
#   media: static-CRT build of both exes -> fixed VHD -> FAT32 ->
#          `partmove media --to` -> media-test.cmd -> detach -> VMDK descriptor
#   boot:  write the vmx, start the VM, wait for the guest's poweroff, then read
#          media-test.log off the (read-only attached) VHD: banner, `partmove list 0`
param(
    [string]$Dir = 'X:\Virtual Machines\media-test',
    [ValidateSet('all', 'media', 'boot')] [string[]]$Stage = 'all',
    [int]$TimeoutMin = 20,
    # the media VHD: the staged image (~winre.wim + the two exes) plus slack
    [int]$MediaMB = 2048,
    # WinPE keeps the whole staged image in a ramdisk on top of its working set
    [int]$MemMB = 4096
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot)
$vmw = 'C:\Program Files (x86)\VMware\VMware Workstation'
$vmrun = Join-Path $vmw 'vmrun.exe'
$vhd = Join-Path $Dir 'media.vhd'
$vmx = Join-Path $Dir 'media-test.vmx'
$tag = Join-Path $Dir '.media-test'
$exe = "$repo\target\guest\release\partmove.exe"
$serial = 'serial-media.log'

function Invoke-DP([string]$script) {
    $f = Join-Path $env:TEMP 'mediatest-dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
function Exec([string]$exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $args failed (exit $LASTEXITCODE)" }
}
function Test-Running { [bool]((& $vmrun -T ws list) -match [regex]::Escape($vmx)) }
# the attached test VHD's disk number — never anything else: every diskpart
# `select disk` below goes through it
function Get-VhdDisk {
    $d = Get-DiskImage $vhd | Get-Disk
    if ($d.BusType -ne 'File Backed Virtual' -or $d.Location -ne $vhd) { throw "disk $($d.Number) is not $vhd" }
    $d.Number
}

function Build-Guest {
    # static CRT: WinPE has no VC++ runtime. `media` injects the running exe
    # and the ssdclone.exe next to it, so the build must land both in one dir.
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try { Exec cargo build --release --bins --manifest-path "$repo\Cargo.toml" --target-dir "$repo\target\guest" }
    finally { Remove-Item Env:RUSTFLAGS }
}

function Media {
    if ((Test-Path $Dir) -and -not (Test-Path $tag) -and (Get-ChildItem -Force $Dir)) {
        throw "$Dir exists and is not a media-test directory; refusing to touch it"
    }
    if (Test-Running) { throw "the test VM is running" }
    Build-Guest
    if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr" }
    if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
    New-Item -ItemType Directory $Dir | Out-Null
    New-Item -ItemType File $tag | Out-Null

    $letter = [char]([char[]]([int][char]'E'..[int][char]'Z') | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1)
    if (-not $letter) { throw "no free drive letter" }
    Invoke-DP "create vdisk file=`"$vhd`" maximum=$MediaMB type=fixed`nattach vdisk`nconvert gpt`ncreate partition primary`nformat fs=fat32 quick label=MEDIA`nassign letter=$letter"
    $n = Get-VhdDisk
    Write-Host "media VHD is disk $n, FAT32 at ${letter}:"
    # the banner's media-test.cmd hook is only built in on request
    $env:PARTMOVE_MEDIA_TEST_HOOK = '1'
    try { Exec $exe media --to "${letter}:" --apply --yes --log (Join-Path $Dir 'media-run.log') }
    finally { Remove-Item Env:PARTMOVE_MEDIA_TEST_HOOK }
    foreach ($f in 'EFI\Boot\bootx64.efi', 'boot\boot.sdi', 'sources\boot.wim', 'EFI\Microsoft\Boot\BCD') {
        if (-not (Test-Path "${letter}:\$f")) { throw "media file missing: ${letter}:\$f" }
    }
    # the banner's hook drives the shell without a keyboard: run partmove /
    # ssdclone from PATH, then power off so the host can check. The WinRE-based
    # image has no serial port driver (COM1 output is silently dropped), so the
    # report goes into media-test.log next to the hook, on the media itself.
    Set-Content -Encoding ascii "${letter}:\media-test.cmd" @'
@echo off
set R=%~dp0media-test.log
echo media-test: shell reached > %R%
type X:\media-banner.cmd >> %R%
partmove disks >> %R% 2>&1
partmove list 0 >> %R% 2>&1
ssdclone >> %R% 2>&1
echo MEDIA-TEST-DONE >> %R%
wpeutil shutdown
'@
    Remove-Item -ErrorAction SilentlyContinue "${letter}:\media-test.log"
    Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk"

    $bytes = [int64]$MediaMB * 1MB
    if ((Get-Item $vhd).Length -ne $bytes + 512) { throw "unexpected VHD size $((Get-Item $vhd).Length)" }
    $sectors = $bytes / 512
    Set-Content -Encoding ascii (Join-Path $Dir 'media.vmdk') @"
# Disk DescriptorFile
version=1
CID=fffffffe
parentCID=ffffffff
createType="monolithicFlat"

RW $sectors FLAT "media.vhd" 0

ddb.virtualHWVersion = "16"
ddb.adapterType = "lsilogic"
ddb.geometry.cylinders = "$([math]::Min(16383, [math]::Floor($sectors / (255 * 63))))"
ddb.geometry.heads = "255"
ddb.geometry.sectors = "63"
"@
    Write-Host "built $Dir"
}

function Write-Vmx {
    # UEFI + SATA: storahci is inbox in WinPE, so the only disk needs no
    # extra driver; the ramdisk boot itself does not touch a disk driver
    $lines = @(
        '.encoding = "UTF-8"', 'config.version = "8"', 'virtualHW.version = "16"',
        'displayName = "media-test"', 'guestOS = "windows9-64"', 'firmware = "efi"',
        "memsize = `"$MemMB`"", 'numvcpus = "2"', 'msg.autoAnswer = "TRUE"', 'uuid.action = "keep"',
        'ethernet0.present = "FALSE"', 'usb.present = "FALSE"', 'sound.present = "FALSE"', 'floppy0.present = "FALSE"',
        'serial0.present = "TRUE"', 'serial0.fileType = "file"', "serial0.fileName = `"$serial`"",
        'sata0.present = "TRUE"', 'sata0:0.present = "TRUE"', 'sata0:0.fileName = "media.vmdk"'
    )
    Set-Content -Encoding utf8 $vmx $lines
}

# boot the VM, stream the serial log as `guest | ...`, stop when media-test.cmd
# powers it off; the log must then hold the banner and the tools' output
function Boot {
    if (-not (Test-Path $vhd)) { throw "no media VHD at $vhd (run -Stage media first)" }
    Write-Vmx
    # an earlier boot's report must not pass for this one
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk"
    try {
        $v = Get-Partition -DiskNumber (Get-VhdDisk) | Where-Object { $_.Type -ne 'Reserved' } | Get-Volume
        if (-not $v.DriveLetter) { throw "the media volume got no drive letter" }
        Remove-Item -ErrorAction SilentlyContinue -LiteralPath "$($v.DriveLetter):\media-test.log"
    } finally { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk" }
    $log = Join-Path $Dir $serial
    Remove-Item -ErrorAction SilentlyContinue $log
    $t0 = Get-Date
    Exec $vmrun -T ws start $vmx nogui
    $seen = 0
    do {
        Start-Sleep 5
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
    # the guest's report is on the media: attach the VHD read-only to fetch it
    $report = Join-Path $Dir 'media-test.log'
    Remove-Item -ErrorAction SilentlyContinue $report
    Invoke-DP "select vdisk file=`"$vhd`"`nattach vdisk readonly"
    try {
        $n = Get-VhdDisk
        $p = Get-Partition -DiskNumber $n | Where-Object { $_.Type -ne 'Reserved' } | Select-Object -First 1
        # Test-Path / Copy-Item do not take the \\?\Volume{...}\ form: use the
        # letter Windows gives the attached volume
        $v = $p | Get-Volume
        if (-not $v.DriveLetter) { throw "the media volume got no drive letter" }
        $file = "$($v.DriveLetter):\media-test.log"
        if (Test-Path -LiteralPath $file) { Copy-Item -LiteralPath $file $report }
    } finally { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk" }
    if (Test-Path $report) { Get-Content $report | ForEach-Object { Write-Host "  guest | $_" } }
    foreach ($want in 'media-test: shell reached', 'disk-manage WinPE media', 'disk 0', 'ssdclone', 'MEDIA-TEST-DONE') {
        if (-not ((Test-Path $report) -and (Select-String -Quiet -SimpleMatch $want $report))) {
            throw "the guest report lacks '$want' (see $report)"
        }
    }
    Write-Host 'PASS: the media booted UEFI into the shell, the banner is in place, partmove/ssdclone ran inside'
}

function Has([string[]]$names) { [bool]($names | Where-Object { $Stage -contains $_ }) }
if (Has 'all', 'media') { Media }
if (Has 'all', 'boot') { Boot }
