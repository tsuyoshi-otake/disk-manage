# Runs inside the mbr2gpt-test VM (Windows PowerShell 5.1) as SYSTEM at every
# startup: what it does this boot comes from C:\ssdtest\mode (the host script
# sets it before a stage; the script itself advances it before powering off).
# Everything goes to C:\ssdtest\guest.log and COM1 (the host's serial-*.log).
#
# convert-1 -> [guest runs the whole convert flow, then powers off]
#             the host rewrites the VMX firmware to "efi" ->
# uefi-1    -> [guest verifies the UEFI boot and the converted disk] -> off
param([string]$Event = 'startup')
$ErrorActionPreference = 'Continue'
$dir = 'C:\ssdtest'
$pm = "$dir\partmove.exe"
$com = $null
try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }

function Say([string]$s) {
    foreach ($l in ($s -split "`r?`n")) {
        $l = ($l -split "`r")[-1].TrimEnd()
        if ($l -eq '') { continue }
        $line = "$(Get-Date -Format HH:mm:ss) $l"
        Add-Content -Path "$dir\guest.log" -Value $line
        if ($com) { try { $com.WriteLine($line) } catch {} }
    }
}
function Show($o) { Say ($o | Out-String -Width 160) }
function Fail([string]$m) { Say "FAIL: $m"; Off }
function Off {
    Say 'powering off'
    if ($com) { $com.Close() }
    Start-Sleep 15
    shutdown.exe /s /f /t 0
    exit
}
function Pm {
    # partmove writes progress on stderr; capture both
    $o = & $pm @args 2>&1
    $rc = $LASTEXITCODE
    Say ($o | Out-String -Width 160)
    if ($rc -ne 0) { Fail "partmove $args -> exit $rc" }
    return $o
}
# partmove output as one line: Out-String wraps long errors at the console width, splitting a wanted phrase
function Flat($o) { (($o | ForEach-Object { "$_" }) -join ' ') -replace '\s+', ' ' }

# a command that must be refused, with $want in its message; the disk's style
# must not change
function Refused {
    # (no declared parameters: partmove's --options must reach $args untouched, as in Pm)
    $why, $want, $rest = $args
    $o = & $pm @rest 2>&1
    $rc = $LASTEXITCODE
    Say ($o | Out-String -Width 160)
    if ($rc -eq 0) { Fail "$why was not refused" }
    if ((Flat $o) -notmatch [regex]::Escape($want)) { Fail "$why refused for another reason (exit $rc)" }
}

function SysDisk() { return (Get-Disk | Sort-Object Number | Select-Object -First 1) }
function Style() { return "$( (SysDisk).PartitionStyle )" }
function DataHashes {
    $sha = [Security.Cryptography.SHA256]::Create()
    foreach ($f in Get-ChildItem "$dir\data\f*.bin" | Sort-Object Name) {
        $fs = [IO.File]::OpenRead($f.FullName)
        try { $h = [BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-' } finally { $fs.Close() }
        "$($f.Name)=$h"
    }
}
# wait until BitLocker reports $want on $mp (FullyEncrypted / FullyDecrypted)
function Wait-Bde([string]$mp, [string]$want, [int]$min) {
    $t0 = Get-Date
    while ("$((Get-BitLockerVolume -MountPoint $mp).VolumeStatus)" -ne $want) {
        if ((Get-Date) - $t0 -gt [timespan]::FromMinutes($min)) { Fail "$mp not $want after $min min ($((Get-BitLockerVolume -MountPoint $mp).VolumeStatus))" }
        Start-Sleep 10
    }
}

if ($Event -eq 'register') {
    schtasks.exe /create /tn ssdtest-onlogon /sc onstart /ru SYSTEM /rl HIGHEST `
        /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\mbr2gpt-guest.ps1" /f | Out-Null
    Say 'registered the startup task'
    exit
}

$mode = (Get-Content "$dir\mode" -ErrorAction SilentlyContinue | Select-Object -First 1)
if (-not $mode) { $mode = 'convert-1' }
Say "mbr2gpt-guest: mode=$mode"
Set-Location $dir
Show (Get-Partition | Sort-Object DiskNumber, Offset | Format-Table DiskNumber, PartitionNumber, DriveLetter, Offset, Size, Type, GptType -AutoSize | Out-String)

switch ($mode) {
    'convert-1' {
        $d = SysDisk
        $n = $d.Number
        if ((Style) -ne 'MBR') { Fail "disk $n is $(Style), expected MBR" }
        if ($env:firmware_type -eq 'UEFI') { Fail 'firmware is UEFI already; the VMX still says bios' }
        Say "disk $n is MBR, firmware: $env:firmware_type (BIOS boot)"
        # before-picture: every partition's offset, to compare after mbr2gpt
        Get-Partition -DiskNumber $n | Sort-Object Offset |
            Select-Object PartitionNumber, Offset, Size, Type |
            Export-Csv -NoTypeInformation "$dir\before.csv"
        DataHashes | Set-Content "$dir\data-hashes.txt"

        # refusal 1: the system disk without --allow-system-disk stays refused
        Refused 'convert without --allow-system-disk' '--allow-system-disk' convert $n --to gpt
        # refusal 2: --json --apply without --yes never writes
        Refused 'convert --json --apply without --yes' '--yes' convert $n --to gpt --allow-system-disk --json --apply
        if ((Style) -ne 'MBR') { Fail 'the refused runs changed the disk' }
        Say 'refusals leave the disk MBR'

        # BitLocker on C: (password protector: the eval VM has no TPM) — same as preos's bdec
        $pol = 'HKLM:\SOFTWARE\Policies\Microsoft\FVE'
        New-Item $pol -Force | Out-Null
        Set-ItemProperty $pol UseAdvancedStartup -Value 1
        Set-ItemProperty $pol EnableBDEWithNoTPM -Value 1
        if ("$((Get-BitLockerVolume -MountPoint C:).VolumeStatus)" -eq 'FullyDecrypted') {
            Enable-BitLocker -MountPoint C: -EncryptionMethod XtsAes128 -UsedSpaceOnly -SkipHardwareTest `
                -PasswordProtector -Password (ConvertTo-SecureString 'mbr2gpt-test' -AsPlainText -Force) -WarningAction SilentlyContinue | Out-Null
            $kp = Add-BitLockerKeyProtector -MountPoint C: -RecoveryPasswordProtector -WarningAction SilentlyContinue
            Set-Content "$dir\c-key.txt" (($kp.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' | Select-Object -First 1).RecoveryPassword)
        }
        Wait-Bde 'C:' 'FullyEncrypted' 60
        Say "C: FullyEncrypted, protection $((Get-BitLockerVolume -MountPoint C:).ProtectionStatus)"

        # refusal 3+4: protected BitLocker stops both a dry run and --apply
        Refused 'dry run with BitLocker protected' 'protection' convert $n --to gpt --allow-system-disk
        Refused 'apply with BitLocker protected' 'protection' convert $n --to gpt --allow-system-disk --apply --yes
        if ((Style) -ne 'MBR') { Fail 'the refused runs changed the disk' }
        Say 'protected BitLocker refusals leave the disk MBR'

        Suspend-BitLocker -MountPoint C: -RebootCount 0 | Out-Null
        Say "C: protection $((Get-BitLockerVolume -MountPoint C:).ProtectionStatus) (suspended)"
        # dry run now passes its checks (BitLocker is a Warn), /validate included
        $o = Pm convert $n --to gpt --allow-system-disk
        if ((Flat $o) -notmatch 'suspended') { Fail 'dry run did not warn about the suspended protector' }; if ((Flat $o) -notmatch 'validate: passed') { Fail 'the dry run did not pass mbr2gpt /validate' }
        if ((Style) -ne 'MBR') { Fail 'the dry run changed the disk' }
        Say 'dry run: checks pass with the suspended-protector warning; disk still MBR'

        # the conversion itself — mbr2gpt.exe does the bytes; expect exit 0
        Pm convert $n --to gpt --allow-system-disk --apply --yes
        if ((Style) -ne 'GPT') { Fail "disk $n is still $(Style) after convert" }
        $esps = @(Get-Partition -DiskNumber $n | Where-Object GptType -eq '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}')
        if ($esps.Count -ne 1) { Fail "$($esps.Count) ESPs after conversion, expected exactly 1" }
        Say "GPT now; ESP at offset $($esps[0].Offset), $($esps[0].Size) bytes"
        $before = Import-Csv "$dir\before.csv"
        $after = Get-Partition -DiskNumber $n | Sort-Object Offset
        foreach ($b in $before) {
            $a = $after | Where-Object { [int64]$_.Offset -eq [int64]$b.Offset }
            if (-not $a) { Fail "no partition starts at $($b.Offset) (MBR #$($b.PartitionNumber)) after the conversion" }
            Say "  MBR #$($b.PartitionNumber) @ $($b.Offset): $($b.Size) -> $($a.Size) bytes (now #$($a.PartitionNumber) $($a.GptType))"
        }
        Say 'every surviving partition kept its start offset'
        $rec = Get-Partition -DiskNumber $n | Where-Object GptType -eq '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'
        if (-not $rec) { Fail 'the 0x27 recovery partition did not become the recovery GPT type' }
        $oldsys = $after | Where-Object { [int64]$_.Offset -eq [int64]($before | Select-Object -First 1).Offset }
        if ($oldsys.GptType -ne '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}') { Fail "the old system partition is $($oldsys.GptType), expected basic data" }
        if ((DataHashes | Compare-Object (Get-Content "$dir\data-hashes.txt"))) { Fail 'test data on C: changed' }
        Say 'recovery type and hashes verified'

        Set-Content -Encoding ascii "$dir\mode" 'uefi-1'
        Say 'PHASE convert OK'
        # full shutdown, so the host can flip the VMX to firmware = "efi"; the
        # hibernation image would only get in the way of the firmware switch
        powercfg.exe /h off
        Off
    }
    'uefi-1' {
        $d = SysDisk
        $n = $d.Number
        # PEFirmwareType: 1 = BIOS, 2 = UEFI (absent on very old Win32_ComputerSystem)
        $pefw = try { [int](Get-CimInstance Win32_ComputerSystem).PEFirmwareType } catch { 0 }
        if ($env:firmware_type -ne 'UEFI' -and $pefw -ne 2) { Fail "not UEFI: firmware_type=$env:firmware_type PEFirmwareType=$pefw" }
        Say "firmware: $env:firmware_type (PEFirmwareType $pefw), disk $n is $(Style)"
        if ((Style) -ne 'GPT') { Fail "disk $n is $(Style), expected GPT" }
        $cur = & bcdedit.exe /enum '{current}' /v | Out-String
        if ($cur -notmatch 'winload\.efi') { Say $cur; Fail 'the boot entry does not load winload.efi' }
        Say '{current} loads winload.efi'
        if ((DataHashes | Compare-Object (Get-Content "$dir\data-hashes.txt"))) { Fail 'test data on C: changed' }
        Say 'test data intact'

        $v = Get-BitLockerVolume -MountPoint C:
        Say "C: $($v.VolumeStatus), protection $($v.ProtectionStatus)"
        if ($v.VolumeStatus -ne 'FullyEncrypted' -or $v.ProtectionStatus -ne 'Off') { Fail "C: is $($v.VolumeStatus)/$($v.ProtectionStatus), expected FullyEncrypted/Off (suspended)" }
        $scan = Repair-Volume -DriveLetter C -Scan
        Say "Repair-Volume -Scan C: $scan"
        if ("$scan" -ne 'NoErrorsFound') { Fail "C: scan: $scan" }
        $re = (& reagentc.exe /info | Out-String)
        Say $re
        $reOk = $re -match 'Enabled'; if (-not $reOk) { Say 'WinRE is not enabled after the conversion: trying reagentc /enable'; Say (& reagentc.exe /enable 2>&1 | Out-String); Say (& reagentc.exe /info | Out-String) }
        # the retired system partition: report what it is now (it may carry a letter)
        Show (Get-Partition -DiskNumber $n | Sort-Object Offset | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize | Out-String)

        Refused 'convert back --to mbr' 'UEFI' convert $n --to mbr --allow-system-disk

        # post-UEFI BitLocker work: delete the protectors and recreate them
        # (mbr2gpt's docs: a protector tied to the BIOS boot cannot be re-armed);
        # the volume stays suspended — no Resume-BitLocker here
        $v = Get-BitLockerVolume -MountPoint C:
        $old = @($v.KeyProtector | Where-Object { $_.KeyProtectorType -eq 'Password' -or $_.KeyProtectorType -eq 'RecoveryPassword' })
        foreach ($k in @($old | Where-Object KeyProtectorType -eq 'Password')) { Remove-BitLockerKeyProtector -MountPoint C: -KeyProtectorId $k.KeyProtectorId -WarningAction SilentlyContinue | Out-Null }; Add-BitLockerKeyProtector -MountPoint C: `
            -PasswordProtector -Password (ConvertTo-SecureString 'mbr2gpt-test-uefi' -AsPlainText -Force) -WarningAction SilentlyContinue | Out-Null
        $kp = Add-BitLockerKeyProtector -MountPoint C: -RecoveryPasswordProtector -WarningAction SilentlyContinue
        Set-Content "$dir\c-key-uefi.txt" (($kp.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' | Select-Object -First 1).RecoveryPassword)
        foreach ($k in @($old | Where-Object KeyProtectorType -eq 'RecoveryPassword')) {
            if ($k.KeyProtectorType -ne 'ExternalKey' -and $k.KeyProtectorType -ne 'Tpm') {
                Remove-BitLockerKeyProtector -MountPoint C: -KeyProtectorId $k.KeyProtectorId -WarningAction SilentlyContinue | Out-Null
            }
        }
        $v = Get-BitLockerVolume -MountPoint C:
        Say "protectors now: $(($v.KeyProtector | ForEach-Object { $_.KeyProtectorType }) -join ', ') (still $($v.ProtectionStatus))"; $left = @($v.KeyProtector | Where-Object { $old.KeyProtectorId -contains $_.KeyProtectorId }); if ($left.Count -or -not ($v.KeyProtector | Where-Object KeyProtectorType -eq 'Password') -or -not ($v.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword')) { Fail 'the BitLocker protectors were not recreated' }
        if (-not $reOk) { Fail 'WinRE was not enabled after the conversion (see the reagentc output above)' }; Say 'VERIFY OK'
        Off
    }
    default { Fail "unknown mode $mode" }
}
