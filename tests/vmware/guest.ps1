# Runs inside the test VM (Windows PowerShell 5.1) as SYSTEM: a startup task, also started once
# by FirstLogonCommands. Two disks (system + blank): record the layout and file hashes, clone the
# running system disk with ssdclone, power off. One disk (booted from the clone): check it is the
# same disk, intact and healthy, power off. Everything goes to C:\ssdtest\guest.log and COM1,
# which VMware writes to a file on the host.
param([string]$Event = 'startup')
$ErrorActionPreference = 'Continue'
$dir = 'C:\ssdtest'
$com = $null
try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }

function Say([string]$s) {
    foreach ($l in ($s -split "`r?`n")) {
        $l = ($l -split "`r")[-1].TrimEnd() # progress lines: keep the last update
        if ($l -eq '') { continue }
        $line = "$(Get-Date -Format HH:mm:ss) $l"
        Add-Content -Path "$dir\guest.log" -Value $line
        if ($com) { try { $com.WriteLine($line) } catch {} }
    }
}
function Show($o) { Say ($o | Out-String -Width 160) }
function Off {
    Say 'powering off'
    if ($com) { $com.Close() }
    # fvevol commits conversion metadata lazily: a shutdown right after 'FullyDecrypted'
    # leaves the volume mid-decrypt on disk (it resumes at the next unlock). Also lets
    # VMware flush the last serial lines to the log file.
    Start-Sleep 30
    shutdown.exe /s /f /t 0
    exit
}
function Hashes([string]$root) {
    $sha = [Security.Cryptography.SHA256]::Create()
    Get-ChildItem $root -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch 'System Volume Information' } |
        Sort-Object FullName |
        ForEach-Object {
            $f = [IO.File]::OpenRead($_.FullName)
            try { $h = [BitConverter]::ToString($sha.ComputeHash($f)) -replace '-' } finally { $f.Close() }
            [pscustomobject]@{ Path = $_.FullName.Substring(3); Hash = $h }
        }
}
function Layout($disk) {
    Get-Partition -DiskNumber $disk | Sort-Object Offset | ForEach-Object {
        [pscustomobject]@{ Offset = $_.Offset; Size = $_.Size; Type = $_.GptType; Guid = $_.Guid }
    }
}
# --grow-c mode (boot-test.ps1 -GrowC): the clone moves the partitions after C to its end
$grow = Test-Path "$dir\grow-c"
$recType = '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'
function ReAgentXml { Get-Content -Raw -ErrorAction SilentlyContinue C:\Windows\System32\Recovery\ReAgent.xml }
# raw reads of a disk: .NET Framework's FileStream refuses \\.\ paths, but takes a handle
if (-not ('RawDisk' -as [type])) {
    Add-Type @'
using System; using System.IO; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class RawDisk {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr sec, uint disp, uint flags, IntPtr tmpl);
    public static byte[] Read(string path, long offset, int len) {
        using (SafeFileHandle h = CreateFile(path, 0x80000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero)) {
            if (h.IsInvalid) throw new System.ComponentModel.Win32Exception();
            using (FileStream fs = new FileStream(h, FileAccess.Read, 1)) {
                fs.Seek(offset, SeekOrigin.Begin);
                byte[] b = new byte[len];
                int n = 0;
                while (n < len) { int r = fs.Read(b, n, len - n); if (r <= 0) break; n += r; }
                return b;
            }
        }
    }
}
'@
}
# NTFS "hidden sectors" (u32 at 0x1C) of the boot sector and of the backup at the partition's end,
# against the partition's start LBA
function HiddenSectors($disk) {
    $ss = (Get-Disk -Number $disk).LogicalSectorSize
    Get-Partition -DiskNumber $disk | Sort-Object Offset | ForEach-Object {
        $p = $_
        $boot = [RawDisk]::Read("\\.\PhysicalDrive$disk", $p.Offset, $ss)
        if ([Text.Encoding]::ASCII.GetString($boot, 3, 8) -eq 'NTFS    ') {
            $bak = [RawDisk]::Read("\\.\PhysicalDrive$disk", $p.Offset + $p.Size - $ss, $ss)
            [pscustomobject]@{
                Partition = $p.PartitionNumber; StartLba = $p.Offset / $ss
                Hidden = [BitConverter]::ToUInt32($boot, 0x1C)
                BackupHidden = $(if ([Text.Encoding]::ASCII.GetString($bak, 3, 8) -eq 'NTFS    ') { [BitConverter]::ToUInt32($bak, 0x1C) } else { 'none' })
            }
        }
    }
}

# --- BitLocker investigation helpers (-BitLocker in boot-test.ps1 drops bitlocker.flag here) ---
$rawsrc = @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class RawDev {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern SafeFileHandle CreateFile(string n, uint acc, uint share, IntPtr sec, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetFilePointerEx(SafeFileHandle h, long off, out long np, uint m);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool ReadFile(SafeFileHandle h, byte[] b, uint n, out uint r, IntPtr o);
    public static byte[] Read(string path, long off, int len) {
        SafeFileHandle h = CreateFile(path, 0x80000000u, 3u, IntPtr.Zero, 3u, 0u, IntPtr.Zero);
        if (h.IsInvalid) throw new IOException("open " + path + " (error " + Marshal.GetLastWin32Error() + ")");
        using (h) {
            long np;
            if (!SetFilePointerEx(h, off, out np, 0u)) throw new IOException("seek " + path + " (error " + Marshal.GetLastWin32Error() + ")");
            byte[] b = new byte[len]; uint r;
            if (!ReadFile(h, b, (uint)len, out r, IntPtr.Zero)) throw new IOException("read " + path + " (error " + Marshal.GetLastWin32Error() + ")");
            if (r < (uint)len) Array.Resize(ref b, (int)r);
            return b;
        }
    }
}
'@
Add-Type -TypeDefinition $rawsrc

function Say-Oem([string]$what, [string]$path, [int64]$off) {
    try {
        $b = [RawDev]::Read($path, $off, 512)
        Say ("{0}: OEM='{1}' jmp={2}" -f $what, [Text.Encoding]::ASCII.GetString($b[3..11]), [BitConverter]::ToString($b[0..2]))
    } catch { Say ("{0}: {1}" -f $what, $_.Exception.Message) }
}

function Bde-Status([string]$mp) {
    $v = Get-BitLockerVolume -MountPoint $mp
    Say ("bde {0}: status={1} encrypted={2}% lock={3} protection={4}" -f $mp, $v.VolumeStatus, $v.EncryptionPercentage, $v.LockStatus, $v.ProtectionStatus)
    $v.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' |
        ForEach-Object { Say ("bde {0}: recovery password {1}" -f $mp, $_.RecoveryPassword) }
}

function Wait-Bde([string]$mp, [string]$want, [int]$min) {
    $t0 = Get-Date
    while ($true) {
        $s = "$((Get-BitLockerVolume -MountPoint $mp).VolumeStatus)"
        if ($s -eq $want) { return $true }
        if (((Get-Date) - $t0).TotalMinutes -gt $min) { return $false }
        Start-Sleep 15
    }
}

# what ssdclone sees: raw partition (ciphertext) vs volume device vs VSS snapshot (plaintext?)
function Bde-Investigate([string]$letter) {
    $mp = "${letter}:"
    $p = Get-Partition -DriveLetter $letter
    Say-Oem "raw $mp partition sector 0 (disk $($p.DiskNumber))" "\\.\PhysicalDrive$($p.DiskNumber)" ([int64]$p.Offset)
    Say-Oem "unlocked volume $mp sector 0" "\\.\$mp" 0
    $r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{ Volume = "$mp\"; Context = 'ClientAccessible' }
    if ($r.ReturnValue -ne 0) { Say "bde: snapshot of $mp failed ($($r.ReturnValue))"; return }
    $sid = $r.ShadowID
    try {
        $dev = (Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $sid).DeviceObject
        Say "bde: snapshot device is $dev"
        Say-Oem "snapshot of $mp sector 0" $dev 0
        $probe = Get-ChildItem "$dev\data", "$dev\ssdtest" -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($probe) {
            $a = (Get-FileHash -Algorithm SHA256 $probe.FullName).Hash
            $b = (Get-FileHash -Algorithm SHA256 (Join-Path $mp ($probe.FullName -replace [regex]::Escape($dev), ''))).Hash
            Say "bde: file '$($probe.Name)' through snapshot: $(if ($a -eq $b) { 'same plaintext as the live volume' } else { "DIFFERS ($a vs $b)" })"
        } else { Say "bde: no files under $dev\data to compare" }
    } finally { Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $sid | Remove-CimInstance }
    # what ssdclone's --decrypt pre-flight check asks Win32_EncryptableVolume
    Get-CimInstance -Namespace root/cimv2/Security/MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume |
        ForEach-Object {
            $c = $_ | Invoke-CimMethod -MethodName GetConversionStatus
            $l = $_ | Invoke-CimMethod -MethodName GetLockStatus
            Say ("bde wmi: {0} -> {1}|{2}|{3}" -f $_.DeviceID, $c.ConversionStatus, $c.EncryptionPercentage, $l.LockStatus)
        }
}

# encrypt $letter (used-space-only) with a recovery password; $false if it cannot finish in $min
function Bde-Enable([string]$letter, [int]$min) {
    $mp = "${letter}:"
    if ("$((Get-BitLockerVolume -MountPoint $mp).VolumeStatus)" -eq 'FullyEncrypted') { Bde-Status $mp; return $true }
    Say "bde: enabling BitLocker on $mp (XtsAes256, used space only, recovery password)"
    try {
        Enable-BitLocker -MountPoint $mp -EncryptionMethod XtsAes256 -UsedSpaceOnly -RecoveryPasswordProtector -ErrorAction Stop | Out-Null
    } catch { Say "bde: Enable-BitLocker ${mp}: $_"; return $false }
    if (-not (Wait-Bde $mp 'FullyEncrypted' $min)) { Bde-Status $mp; return $false }
    Bde-Status $mp
    return $true
}

function Bde-Off([string]$letter, [int]$min) {
    $mp = "${letter}:"
    $s = "$((Get-BitLockerVolume -MountPoint $mp).VolumeStatus)"
    if ($s -eq 'FullyDecrypted') { return }
    Say "bde: decrypting $mp again so the source VM stays bootable"
    Disable-BitLocker -MountPoint $mp | Out-Null
    if (Wait-Bde $mp 'FullyDecrypted' $min) { Say "bde: $mp is FullyDecrypted again" } else { Bde-Status $mp }
}

function Writers {
    $t = vssadmin.exe list writers | Out-String
    [regex]::Matches($t, "Writer name: '([^']*)'[\s\S]*?State: \[\d+\] ([^\r\n]*)\s+Last error: ([^\r\n]*)") | ForEach-Object {
        [pscustomobject]@{ Writer = $_.Groups[1].Value; State = $_.Groups[2].Value.Trim(); LastError = $_.Groups[3].Value.Trim() }
    }
}
# a test entry in FilesNotToSnapshot: with auto-recovery, a writer-involved snapshot loses these
# files (as it would %windir%\SoftwareDistribution and Outlook .ost files); ssdclone's must not
$fns = 'HKLM:\SYSTEM\CurrentControlSet\Control\BackupRestore\FilesNotToSnapshot'

$os = Get-CimInstance Win32_OperatingSystem
Say "=== ssdtest event=$Event, $($os.Caption) $($os.Version), booted $($os.LastBootUpTime) ==="
if ($Event -eq 'register') {
    # SetupComplete.cmd (SYSTEM) and FirstLogonCommands both call this; /f makes it idempotent
    foreach ($t in 'onstart', 'onlogon') {
        $tr = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File $dir\guest.ps1 -Event $t"
        Say (schtasks.exe /create /tn "ssdtest-$t" /sc $t /ru SYSTEM /rl HIGHEST /f /tr $tr 2>&1 | Out-String)
    }
    exit
}
# one run per boot: the startup and logon tasks race, CreateNew lets exactly one through
$marker = "$dir\ran-$($os.LastBootUpTime.ToString('yyyyMMddHHmmss'))"
try { [IO.File]::Open($marker, 'CreateNew').Close() } catch { Say 'already running this boot'; exit }

$disks = @(Get-Disk | Sort-Object Number)
Show ($disks | Format-Table Number, FriendlyName, PartitionStyle, IsBoot, IsOffline, Size, Guid -AutoSize)
$sys = $disks | Where-Object IsBoot
$blank = @($disks | Where-Object { $_.PartitionStyle -eq 'RAW' })
$data = Get-Volume -FileSystemLabel Data -ErrorAction SilentlyContinue | Select-Object -First 1
$bde = Test-Path "$dir\bitlocker.flag"
$bdeOS = $bde -and (Get-Content "$dir\bitlocker.flag" -Raw) -match 'os'
# keep: Data stays encrypted, cloned without --decrypt (copied whole, locked meanwhile)
$bdeKeep = $bde -and (Get-Content "$dir\bitlocker.flag" -Raw) -match 'keep'

if ($blank.Count -eq 1) {
    Say 'PHASE clone'
    Show (Get-Partition -DiskNumber $sys.Number | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize)
    $re = reagentc.exe /info | Out-String
    Show $re
    # fresh data on C: just before the clone: it must come through the VSS snapshot
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    $buf = New-Object byte[] (64MB); $rng.GetBytes($buf); [IO.File]::WriteAllBytes("$dir\live.bin", $buf)
    New-Item -ItemType Directory -Force "$dir\nosnap" | Out-Null
    $buf = New-Object byte[] (1MB); $rng.GetBytes($buf); [IO.File]::WriteAllBytes("$dir\nosnap\nosnap.bin", $buf)
    New-ItemProperty -Path $fns -Name ssdtest -PropertyType MultiString -Value "$dir\nosnap\*.* /s" -Force | Out-Null
    $hashes = @(Hashes "$dir\live.bin") + @(Hashes "$dir\nosnap")
    if ($data) { $hashes += Hashes "$($data.DriveLetter):\" }
    $hashes | Export-Csv "$dir\hashes.csv" -NoTypeInformation
    $winre = $re -match 'Windows RE status:\s+Enabled'
    $c = Get-Partition -DriveLetter C
    [pscustomobject]@{ DiskGuid = $sys.Guid; Size = $sys.Size; WinRE = $winre; Layout = @(Layout $sys.Number); COffset = $c.Offset; CSize = $c.Size } |
        ConvertTo-Json -Depth 4 | Set-Content "$dir\before.json"
    Say "recorded $($hashes.Count) file hashes and the partition layout"
    $opt = @()
    if ($grow) {
        $opt = @('--grow-c')
        Say 'mode: --grow-c. ReAgent.xml on the source:'
        Show (ReAgentXml)
    }

    $w = @(Writers)
    Say "VSS writers before the clone: $($w.Count), not Stable / No error: $(@($w | Where-Object { $_.State -ne 'Stable' -or $_.LastError -ne 'No error' }).Count)"

    $bdeOSok = $false
    if ($bde) {
        if ($data) {
            if (Bde-Enable $data.DriveLetter 15) {
                Bde-Investigate $data.DriveLetter
                # the clone gets the same recovery password: the verify stage unlocks with it
                (Get-BitLockerVolume -MountPoint "$($data.DriveLetter):").KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' |
                    Select-Object -First 1 -ExpandProperty RecoveryPassword | Set-Content -Encoding ascii "$dir\bde-key.txt"
            }
            else { Bde-Off $data.DriveLetter 10 } # mid-encryption would make --decrypt refuse the whole disk
        } else { Say 'bde: no Data volume found' }
        # the OS volume too, if it works without a TPM: password protector + "no TPM" policy.
        # Bounded: whatever state it ends in, it is fully encrypted or fully decrypted before cloning.
        if ($bdeOS) { try {
            $pol = 'HKLM:\SOFTWARE\Policies\Microsoft\FVE'
            New-Item $pol -Force | Out-Null
            Set-ItemProperty $pol UseAdvancedStartup -Value 1
            Set-ItemProperty $pol EnableBDEWithNoTPM -Value 1
            Say 'bde: trying C: with a password protector (pre-boot auth only matters at the next boot)'
            Enable-BitLocker -MountPoint 'C:' -EncryptionMethod XtsAes256 -UsedSpaceOnly -SkipHardwareTest `
                -PasswordProtector -Password (ConvertTo-SecureString 'ssdclone-bde-test' -AsPlainText -Force) -ErrorAction Stop | Out-Null
            Enable-BitLocker -MountPoint 'C:' -RecoveryPasswordProtector -ErrorAction Stop | Out-Null
            if (Wait-Bde 'C:' 'FullyEncrypted' 45) { Bde-Status 'C:'; Bde-Investigate 'C'; $bdeOSok = $true }
            else {
                Bde-Status 'C:'
                Say 'bde: C: did not finish encrypting in 45 min; turning it off again'
                Bde-Off 'C' 20
            }
        } catch { Say "bde: OS volume attempt failed: $_" } }
    }
    if ($bde -and -not $bdeKeep) { $opt += '--decrypt' }
    & "$dir\ssdclone.exe" clone $sys.Number $blank[0].Number @opt 2>&1 | ForEach-Object { Say "$_" }
    $out = & "$dir\ssdclone.exe" clone $sys.Number $blank[0].Number --apply --yes @opt 2>&1 | ForEach-Object { Say "$_"; "$_" } | Out-String
    $rc = $LASTEXITCODE
    if ($bdeKeep -and $rc -eq 0 -and $out -notmatch 'copied whole and stay encrypted') { Say 'ssdclone did not say it kept the BitLocker volume encrypted'; $rc = 99 }
    Remove-ItemProperty -Path $fns -Name ssdtest
    Update-HostStorageCache
    Show (Get-Disk -Number $blank[0].Number | Format-Table Number, PartitionStyle, IsOffline, OfflineReason, Guid -AutoSize)
    Show (Get-Partition -DiskNumber $blank[0].Number -ErrorAction SilentlyContinue | Format-Table PartitionNumber, Offset, Size, GptType -AutoSize)
    if ($bde) {
        # undo the encryption so the source VM copy still boots for the next run
        if ($data) { Bde-Off $data.DriveLetter 15 }
        if ($bdeOSok) { Bde-Off 'C' 30 }
    }
    # the writers took part in ssdclone's snapshot set: all must be back to Stable with no error
    $w = @(Writers)
    Show ($w | Format-Table -AutoSize)
    $bad = @($w | Where-Object { $_.State -ne 'Stable' -or $_.LastError -ne 'No error' })
    if ($w.Count -eq 0) { Say 'vssadmin list writers listed no writers'; $bad = @('none') }
    if ($rc -ne 0) { Say "PHASE clone FAILED (ssdclone exit $rc)" } elseif ($bad) {
        Say "PHASE clone FAILED ($($bad.Count) VSS writers not Stable / No error)"
    } else { Say 'PHASE clone OK' }
    Off
}

if (-not (Test-Path "$dir\before.json")) { Say 'nothing to do (no blank disk, no clone record)'; exit }
Say 'PHASE verify'
Start-Sleep 20 # let the first boot of the clone settle
$fail = @()
if ($bdeKeep) {
    # the Data volume came over encrypted: recovery password only, so it is locked until unlocked
    Show (Get-BitLockerVolume | Format-Table MountPoint, VolumeType, VolumeStatus, EncryptionPercentage, LockStatus, ProtectionStatus -AutoSize)
    $bv = Get-BitLockerVolume | Where-Object VolumeType -eq 'Data' | Select-Object -First 1
    if (-not $bv) { $fail += 'keep: no BitLocker Data volume on the clone' }
    else {
        Say ("bde {0}: on the clone status={1} lock={2}" -f $bv.MountPoint, $bv.VolumeStatus, $bv.LockStatus)
        if ("$($bv.LockStatus)" -eq 'Locked') {
            try {
                Unlock-BitLocker -MountPoint $bv.MountPoint -RecoveryPassword (Get-Content "$dir\bde-key.txt" -Raw).Trim() -ErrorAction Stop | Out-Null
                Say "bde $($bv.MountPoint): unlocked with the source's recovery password"
            } catch { $fail += "keep: unlocking $($bv.MountPoint) with the source's recovery password failed: $_" }
        }
        $bv = Get-BitLockerVolume -MountPoint $bv.MountPoint
        Bde-Status $bv.MountPoint
        if ("$($bv.VolumeStatus)" -ne 'FullyEncrypted' -or "$($bv.LockStatus)" -ne 'Unlocked') {
            $fail += "keep: $($bv.MountPoint) is $($bv.VolumeStatus)/$($bv.LockStatus), expected FullyEncrypted/Unlocked"
        }
        $data = Get-Volume -FileSystemLabel Data -ErrorAction SilentlyContinue | Select-Object -First 1
    }
}
$before = Get-Content "$dir\before.json" -Raw | ConvertFrom-Json
if ($disks.Count -ne 1) { $fail += "expected only the clone attached, found $($disks.Count) disks" }
if ($sys.Guid -ne $before.DiskGuid) { $fail += "boot disk GUID $($sys.Guid), source was $($before.DiskGuid)" }
$now = @(Layout $sys.Number)
Show ($now | Format-Table -AutoSize)
if ($now.Count -ne $before.Layout.Count) { $fail += "partition count $($now.Count), source had $($before.Layout.Count)" }
# --grow-c: the partitions after C move by the added size in whole MiB, everything else stays
$shift = [int64]0
if ($grow) {
    $shift = [int64]([math]::Floor(($sys.Size - $before.Size) / 1MB) * 1MB)
    Say ("mode: --grow-c, the partitions after C should have moved by {0:N0} MiB" -f ($shift / 1MB))
    if ($shift -le 0) { $fail += "--grow-c: the clone is not larger than the source" }
}
for ($i = 0; $i -lt [math]::Min($now.Count, $before.Layout.Count); $i++) {
    foreach ($k in 'Offset', 'Size', 'Type', 'Guid') {
        $exp = $before.Layout[$i].$k
        if ($k -eq 'Offset' -and $grow -and $exp -gt $before.COffset) { $exp = [int64]$exp + $shift }
        if ("$($now[$i].$k)" -ne "$exp") { $fail += "partition $i ${k}: $($now[$i].$k), expected $exp (source $($before.Layout[$i].$k))" }
    }
}
$end = ($now | ForEach-Object { $_.Offset + $_.Size } | Measure-Object -Maximum).Maximum
Say ("disk {0:N1} GiB (source {1:N1} GiB), {2:N1} GiB unallocated after the last partition" -f ($sys.Size / 1GB), ($before.Size / 1GB), (($sys.Size - $end) / 1GB))

$want = @(Import-Csv "$dir\hashes.csv")
$got = @(Hashes "$dir\live.bin") + @(Hashes "$dir\nosnap")
if ($data) { $got += Hashes "$($data.DriveLetter):\" }
$diff = Compare-Object $want $got -Property Path, Hash
if ($diff) { Show $diff; $fail += "file hashes differ" } else { Say "$($got.Count) file hashes identical (incl. 64 MiB written just before the clone and a FilesNotToSnapshot file)" }

if ($grow) {
    # moved NTFS volumes must carry their new start in the boot sectors
    $hs = @(HiddenSectors $sys.Number)
    Show ($hs | Format-Table -AutoSize)
    foreach ($h in $hs) {
        if ("$($h.Hidden)" -ne "$($h.StartLba)" -or ("$($h.BackupHidden)" -ne 'none' -and "$($h.BackupHidden)" -ne "$($h.StartLba)")) {
            $fail += "partition $($h.Partition): NTFS hidden sectors $($h.Hidden) / backup $($h.BackupHidden), starts at LBA $($h.StartLba)"
        }
    }
    # WinRE as the first boot of the moved layout finds it: reagentc, ReAgent.xml (it records the
    # recovery partition's offset), and the BCD entries
    $rec = Get-Partition -DiskNumber $sys.Number | Where-Object GptType -eq $recType | Select-Object -First 1
    Say 'reagentc /info at the first boot:'
    Show (reagentc.exe /info | Out-String)
    Show (ReAgentXml)
    $loc = ([xml](ReAgentXml)).WindowsRE.WinreLocation
    Say "ReAgent.xml WinreLocation offset=$($loc.offset); recovery partition #$($rec.PartitionNumber) is now at $($rec.Offset)"
    Show (bcdedit.exe /enum all | Out-String)
    if ("$($loc.offset)" -ne "$($rec.Offset)") {
        Say 'ReAgent.xml points at the old offset: reagentc /disable, reagentc /enable'
        Show (reagentc.exe /disable 2>&1 | Out-String)
        Show (reagentc.exe /enable 2>&1 | Out-String)
        Show (reagentc.exe /info | Out-String)
        $loc = ([xml](ReAgentXml)).WindowsRE.WinreLocation
        Say "ReAgent.xml WinreLocation offset=$($loc.offset) after re-enabling"
        Show (bcdedit.exe /enum all | Out-String)
    }
    if ("$($loc.offset)" -ne "$($rec.Offset)") { $fail += "ReAgent.xml WinreLocation offset $($loc.offset), recovery partition at $($rec.Offset)" }
    $r = $rec | Get-Volume | Repair-Volume -Scan
    Say "Repair-Volume recovery partition -Scan -> $r"
    if ("$r" -ne 'NoErrorsFound') { $fail += "recovery volume: $r" }

    # extend C: into the free space right after it, as the README says to after the swap
    $max = (Get-PartitionSupportedSize -DriveLetter C).SizeMax
    try { Resize-Partition -DriveLetter C -Size $max -ErrorAction Stop } catch { $fail += "Resize-Partition C: $_" }
    $c = Get-Partition -DriveLetter C
    $cv = Get-Volume -DriveLetter C
    Say ("C: partition {0:N2} -> {1:N2} GiB, file system {2:N2} GiB" -f ($before.CSize / 1GB), ($c.Size / 1GB), ($cv.Size / 1GB))
    if ($c.Size -lt [int64]$before.CSize + $shift) { $fail += "C: is $($c.Size) bytes after extending, expected at least $([int64]$before.CSize + $shift)" }
    if ($c.Size - $cv.Size -gt 1MB) { $fail += "C: file system ($($cv.Size)) did not grow with the partition ($($c.Size))" }
}

foreach ($v in @('C') + @($data.DriveLetter | Where-Object { $_ })) {
    $r = Repair-Volume -DriveLetter $v -Scan
    Say "Repair-Volume ${v}: -Scan -> $r"
    if ("$r" -ne 'NoErrorsFound') { $fail += "volume ${v}: $r" }
}
$re = reagentc.exe /info | Out-String
Show $re
if ($before.WinRE -and $re -notmatch 'Windows RE status:\s+Enabled') { $fail += 'WinRE was enabled on the source but is not on the clone' }
Show (bcdedit.exe /enum '{current}')
# ssdclone zeroes the VSS store: volsnap drops the source's snapshot at first mount (event 29)
# and VSS must work normally afterwards
$stale = @(Get-CimInstance Win32_ShadowCopy)
if ($stale) { $fail += "$($stale.Count) shadow copies came along with the clone" }
$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{ Volume = 'C:\'; Context = 'ClientAccessible' }
Say "new snapshot of C: on the clone -> $($r.ReturnValue)"
if ($r.ReturnValue -ne 0) { $fail += "VSS snapshot of C: failed ($($r.ReturnValue))" }
Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $r.ShadowID | Remove-CimInstance
Show (Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'volsnap'; StartTime = $os.LastBootUpTime.AddMinutes(-1) } -ErrorAction SilentlyContinue |
    Format-Table TimeCreated, Id, LevelDisplayName, Message -Wrap)
$unexpected = @(Get-WinEvent -FilterHashtable @{ LogName = 'System'; Id = 41, 6008; StartTime = $os.LastBootUpTime.AddMinutes(-1) } -ErrorAction SilentlyContinue)
Say "unexpected-shutdown events at this boot: $($unexpected.Count) (expected: the clone is crash-consistent)"

if ($bde -and -not $bdeKeep) {
    # --decrypt wrote plain NTFS: the volumes mount on their own and BitLocker sees them decrypted
    Show (Get-BitLockerVolume | Format-Table MountPoint, VolumeStatus, EncryptionPercentage, LockStatus, ProtectionStatus -AutoSize)
    foreach ($v in @('C') + @($data.DriveLetter | Where-Object { $_ })) {
        $bv = Get-BitLockerVolume -MountPoint "${v}:"
        Bde-Status "${v}:"
        if ("$($bv.VolumeStatus)" -ne 'FullyDecrypted' -or "$($bv.ProtectionStatus)" -ne 'Off') {
            $fail += "volume ${v}: BitLocker status $($bv.VolumeStatus)/$($bv.ProtectionStatus), expected FullyDecrypted/Off"
        }
    }
    if (-not $data -or -not $data.DriveLetter) { $fail += 'the Data volume did not mount by itself on the clone' }
    elseif ($data) {
        # and the volume must be healthy enough to encrypt again
        try {
            Enable-BitLocker -MountPoint "$($data.DriveLetter):" -EncryptionMethod XtsAes256 -UsedSpaceOnly -RecoveryPasswordProtector -ErrorAction Stop | Out-Null
            if (Wait-Bde "$($data.DriveLetter):" 'FullyEncrypted' 15) { Say 'bde: re-enabling BitLocker on the clone works' }
            else { Bde-Status "$($data.DriveLetter):"; $fail += 're-enabled BitLocker did not finish in 15 min' }
            Bde-Off $data.DriveLetter 10
        } catch { $fail += "re-enabling BitLocker on the clone failed: $_" }
    }
}

if ($fail) { $fail | ForEach-Object { Say "  - $_" }; Say 'VERIFY FAILED' } else { Say 'VERIFY OK' }
Off
