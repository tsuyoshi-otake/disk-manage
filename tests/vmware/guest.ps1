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

if ($blank.Count -eq 1) {
    Say 'PHASE clone'
    Show (Get-Partition -DiskNumber $sys.Number | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize)
    $re = reagentc.exe /info | Out-String
    Show $re
    # fresh data on C: just before the clone: it must come through the VSS snapshot
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    $buf = New-Object byte[] (64MB); $rng.GetBytes($buf); [IO.File]::WriteAllBytes("$dir\live.bin", $buf)
    $hashes = @(Hashes "$dir\live.bin")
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

    & "$dir\ssdclone.exe" clone $sys.Number $blank[0].Number @opt 2>&1 | ForEach-Object { Say "$_" }
    & "$dir\ssdclone.exe" clone $sys.Number $blank[0].Number --apply @opt 2>&1 | ForEach-Object { Say "$_" }
    $rc = $LASTEXITCODE
    Update-HostStorageCache
    Show (Get-Disk -Number $blank[0].Number | Format-Table Number, PartitionStyle, IsOffline, OfflineReason, Guid -AutoSize)
    Show (Get-Partition -DiskNumber $blank[0].Number -ErrorAction SilentlyContinue | Format-Table PartitionNumber, Offset, Size, GptType -AutoSize)
    if ($rc -eq 0) { Say 'PHASE clone OK' } else { Say "PHASE clone FAILED (ssdclone exit $rc)" }
    Off
}

if (-not (Test-Path "$dir\before.json")) { Say 'nothing to do (no blank disk, no clone record)'; exit }
Say 'PHASE verify'
Start-Sleep 20 # let the first boot of the clone settle
$fail = @()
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
$got = @(Hashes "$dir\live.bin")
if ($data) { $got += Hashes "$($data.DriveLetter):\" }
$diff = Compare-Object $want $got -Property Path, Hash
if ($diff) { Show $diff; $fail += "file hashes differ" } else { Say "$($got.Count) file hashes identical (incl. 64 MiB written just before the clone)" }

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

if ($fail) { $fail | ForEach-Object { Say "  - $_" }; Say 'VERIFY FAILED' } else { Say 'VERIFY OK' }
Off
