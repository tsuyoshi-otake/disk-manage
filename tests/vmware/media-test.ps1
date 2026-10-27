# The WinPE boot media (issue #14) under VMware, after tests\media-vhdx-test.ps1
# verified the tree on a VHDX. This script builds its own media VHD — a .vhd is
# raw sectors + a footer so VMware flat-maps it (a VHDX is not) — with the same
# `partmove media --to` the VHDX test ran, plus a media-test.cmd the banner's
# test hook picks up. The VM is UEFI and the VHD is its only boot disk: the cmd
# shell must come up, the banner must reach COM1, and partmove/ssdclone must
# run from PATH inside the image.
#
# Elevated, from the repo root:
#   pwsh -File tests\vmware\media-test.ps1 [-Stage <stage>[,<stage>...]]
#   all (default): media, boot
#   media: static-CRT build of both exes -> fixed VHD -> FAT32 ->
#          `partmove media --to` -> media-test.cmd -> detach -> VMDK descriptor
#   boot:  write the vmx, start the VM, stream the serial log, expect the
#          banner and `partmove list 0` output, wait for the guest's poweroff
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
    Exec $exe media --to "${letter}:" --apply --yes --log (Join-Path $Dir 'media-run.log')
    foreach ($f in 'EFI\Boot\bootx64.efi', 'boot\boot.sdi', 'sources\boot.wim', 'EFI\Microsoft\Boot\BCD') {
        if (-not (Test-Path "${letter}:\$f")) { throw "media file missing: ${letter}:\$f" }
    }
    # the banner's hook drives the shell without a keyboard: report on COM1,
    # run partmove/ssdclone from PATH, then power off so the host can check
    Set-Content -Encoding ascii "${letter}:\media-test.cmd" @'
@echo off
echo media-test: shell reached > COM1
partmove disks > COM1 2>&1
partmove list 0 >> COM1 2>&1
ssdclone >> COM1 2>&1
echo MEDIA-TEST-DONE > COM1
wpeutil shutdown
'@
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
    foreach ($want in 'disk-manage WinPE media', 'media-test: shell reached', 'disk 0', 'ssdclone', 'MEDIA-TEST-DONE') {
        if (-not ((Test-Path $log) -and (Select-String -Quiet -SimpleMatch $want $log))) {
            throw "the serial log lacks '$want' (see $log)"
        }
    }
    Write-Host 'PASS: the media booted UEFI, the banner reached COM1, partmove/ssdclone ran inside'
}

function Has([string[]]$names) { [bool]($names | Where-Object { $Stage -contains $_ }) }
if (Has 'all', 'media') { Media }
if (Has 'all', 'boot') { Boot }
