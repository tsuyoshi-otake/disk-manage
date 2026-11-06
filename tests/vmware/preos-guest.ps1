# Runs inside the preos-test VM (Windows PowerShell 5.1) as SYSTEM at every
# startup: what it does this boot comes from C:\ssdtest\mode (the host script
# sets it between VM starts; the script itself advances it before a restart).
# Everything goes to C:\ssdtest\guest.log and COM1 (the host's serial-*.log).
#
# queue-run-1 -> restart -> [PreOS runs the queued move] -> queue-run-2 -> off
# crash-1     -> restart -> [host powers the VM off mid-PreOS]
# crash-2     -> [PreOS re-armed itself and finished] -> off, or --rearm -> restart -> crash-3 -> off
# bootlimit-1 -> off -> [host powers on, then off on 3 PreOS boots] -> bootlimit-2 -> --rearm
#             -> restart -> [PreOS finishes] -> bootlimit-3 -> off
# cancel-1    -> off
# calloc-1    -> refused composite that must move the live WinRE; create StagE/StagF in the
#                free tail, queue `allocate --from StagF --to Data --preos` -> restart
#             -> [PreOS runs Shrink+Move+Move+Extend] -> calloc-2 (geometry + files) -> off
# cmove-1     -> shrink C:, queue C: +256MiB -> restart -> [PreOS moves C:] -> cmove-2 -> off
# cfall-1     -> as cmove-1 -> off -> [host powers on, then off on 3 PreOS boots mid-copy; the
#                pinned boot default brings a 4th] -> cfall-2 (as cmove-2 + default given back) -> off
# cshrink-1   -> tagged files on C:, shadows deleted, queue `ntfs-shrink --preos` of C: below
#                Windows' own floor -> restart -> [PreOS shrinks C: offline] -> cshrink-2
#                (size, files, scan, WinRE, BCD; extend back) -> off
# spreos-1    -> (#86) folder on Data with a file held open: online split refuses, split
#                --preos shrinks Data + makes SplitQ on the host -> restart -> [PreOS moves
#                the folder] -> spreos-2 (hashes, geometry, scan; merged back) -> off
# bde-1       -> encrypt Data, refused moves, resize encrypted, locked refusal, decrypt -> off
# bdemove-1   -> encrypt Data, online move refused, queue +256MiB --preos -> restart -> [PreOS] -> bdemove-2 -> off
# bdec-1      -> encrypt C:, shrink it, move refused while protected, suspend, queue C: +256MiB -> restart
#             -> [PreOS moves the encrypted C:] -> bdec-2 (boots from it, extend, decrypt) -> off
# diag-1      -> queue a move, `partmove diag` (files present, secrets gone, --json, no overwrite), cancel -> off
# hiber-1     -> (#99) hibernation off, fake C:\hiberfil.sys (HIBR), queue Data +256MiB -> restart
#             -> [PreOS refuses, writes nothing] -> hiber-2 (nothing changed) -> fake D:\hiberfil.sys
#                instead: --rearm refused (preos_other_hiber); drop it, --rearm, fake it again
#                -> restart -> [refused again] -> hiber-3 (nothing changed), drop it,
#                --rearm, make a BitLocker partition at the disk's end -> restart -> [refused: not
#                checked] -> hiber-3b (nothing changed), --rearm refused while it is locked, unlock,
#                --rearm -> restart -> [PreOS moves Data] -> hiber-4 (moved, partition removed), hibernation + fast
#                startup on, queue Data +256MiB, `shutdown /s /hybrid` -> [host powers on: Windows
#                resumes, or PreOS refuses first] -> hiber-5 (via the resume tasks: nothing changed,
#                --rearm if the boot was spent) -> restart -> [PreOS moves Data] -> hiber-6 (moved),
#                queue Data +256MiB, make a partition where it would move to -> restart -> [PreOS
#                refuses the changed disk] -> hiber-7 (failed, nothing moved, the partition intact) -> off
param([string]$Event = 'startup')
$ErrorActionPreference = 'Continue'
$dir = 'C:\ssdtest'
$pm = "$dir\partmove.exe"
$mode = (Get-Content "$dir\mode" -ErrorAction SilentlyContinue | Select-Object -First 1)
# hiber (#99): a resume from fast startup is no boot, so no startup task runs -
# the logon and boot-type event tasks call in with -Event resume. Only hiber-5
# is theirs, and whichever caller comes first runs it: decided before COM1 is
# opened, so a loser never holds the port the winner writes to
if ($Event -eq 'resume' -and $mode -ne 'hiber-5') { exit }
if ($mode -eq 'hiber-5' -and $Event -ne 'register') {
    try { [IO.File]::Open("$dir\claim-hiber-5", 'CreateNew').Close() } catch { exit }
}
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
function Restart { Say 'restart for PreOS'; shutdown.exe /r /f /t 0; exit }
# bootlimit/cfall: off instead of a restart, and the host powers the VM on again, so
# its I/O counters start in PreOS (a restart's count began in Windows, whose shut
# down could pass both gates: the first power loss then hit Windows). /s without
# /hybrid is a full shut down, and the bootsequence holds as across a restart
function OffForPreos { Say 'power off for PreOS'; if ($com) { $com.Close() }; shutdown.exe /s /f /t 0; exit }
function Pm {
    # partmove writes progress on stderr; capture both
    $o = & $pm @args 2>&1
    $rc = $LASTEXITCODE
    Say ($o | Out-String -Width 160)
    if ($rc -ne 0) { Fail "partmove $args -> exit $rc" }
    return $o
}
# the data partition (label 'Data', never the Windows volume) on the system disk
function DataPart {
    $d = (Get-Disk | Select-Object -First 1).Number
    # the partition labelled Data (Stag partitions from calloc are small basic data
    # too); a locked BitLocker Data shows no label, so a single candidate also counts
    $c = @(Get-Partition -DiskNumber $d | Where-Object { $_.GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' -and $_.Size -lt 4GB })
    $p = @($c | Where-Object { ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystemLabel -eq 'Data' }) | Select-Object -First 1
    if (-not $p -and $c.Count -eq 1) { $p = $c[0] }
    if (-not $p) { Fail "no single Data partition found ($($c.Count) candidates)" }
    return @{ Disk = $d; Part = $p }
}
# DataPart with room behind it to move right: each pass moves Data right (+512M,
# +256M, ...), so once the tail runs out it slides back online over the gap in front
function RoomyDataPart {
    # a move an earlier run left unfinished (a Finish write refused, #103) blocks every
    # new one: finish it first
    if (Test-Path "$dir\partmove.journal") {
        Say 'resuming the move journal an earlier run left'
        Pm resume --journal "$dir\partmove.journal" --apply --yes --allow-system-disk | Out-Null
    }
    $dp = DataPart
    $tail = (Get-Disk -Number $dp.Disk).Size - $dp.Part.Offset - $dp.Part.Size
    if ($tail -ge 1GB) { return $dp }
    $prev = Get-Partition -DiskNumber $dp.Disk | Where-Object { $_.Offset -lt $dp.Part.Offset } |
        Sort-Object Offset | Select-Object -Last 1
    $gap = [math]::Floor(($dp.Part.Offset - $prev.Offset - $prev.Size) / 1MB)
    Say "only $([math]::Floor($tail / 1MB)) MiB behind Data: moving it back by $gap MiB first"
    Pm move $dp.Disk $dp.Part.PartitionNumber --by "-${gap}M" --apply --yes --allow-system-disk | Out-Null
    return DataPart
}
function Hashes([string]$root) {
    $sha = [Security.Cryptography.SHA256]::Create()
    # Windows rewrites System Volume Information on its own between boots, and the
    # shell drops $RECYCLE.BIN\<SID>\desktop.ini on a volume it first sees after one
    Get-ChildItem $root -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\(System Volume Information|\$RECYCLE\.BIN)\\' } |
        Sort-Object FullName | ForEach-Object {
            $f = [IO.File]::OpenRead($_.FullName)
            try { $h = [BitConverter]::ToString($sha.ComputeHash($f)) -replace '-' } finally { $f.Close() }
            [pscustomobject]@{ Path = $_.Name; Hash = $h }
        }
}
# the host writes dataNN.bin with recomputable content (preos-data.cs): list
# the damaged sector runs and the file offsets their bytes came from
function Damage([string]$path) {
    try {
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        $name = [IO.Path]::GetFileNameWithoutExtension($path)
        $runs = [PreosData]::Check($path, [int]($name -replace '\D'))
        if ($runs.Count -eq 0) { Say "  $name : every sector as written (damage elsewhere?)" }
        foreach ($r in $runs) { Say "  $name damaged $r" }
    } catch { Say "  damage check of $path failed: $_" }
}
function CheckMoved([int64]$offset, [int64]$by, [string]$why) {
    $dp = DataPart
    if ($dp.Part.Offset -ne $offset + $by) { Fail "$why : Data is at $($dp.Part.Offset), expected $($offset + $by)" }
    $letter = "$($dp.Part.DriveLetter):"
    $now = Hashes $letter
    $was = Import-Csv "$dir\hashes.csv"
    # -join and -ne share a precedence level: join each side on its own
    $a = ($now | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
    $b = ($was | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
    if ($a -ne $b) {
        $diff = Compare-Object @($was | ForEach-Object { "$($_.Path)=$($_.Hash)" }) @($now | ForEach-Object { "$($_.Path)=$($_.Hash)" })
        Show $diff
        $diff | Where-Object SideIndicator -eq '=>' | ForEach-Object { Damage "$letter\$(($_.InputObject -split '=')[0])" }
        Fail "$why : moved partition's contents changed"
    }
    Say "$why : Data at $($dp.Part.Offset) (+$by), $($now.Count) files intact"
}
function Status() { $o = & $pm preos --status 2>&1; Say ($o | Out-String -Width 160); return ($o | Out-String) }
# a run that ended ok deleted its staged image (#75): none on any volume, and run.log says so
function CheckUnstaged([string]$st) {
    $left = @(Get-Volume | Where-Object DriveLetter | ForEach-Object { "$($_.DriveLetter):\disk-manage\preos.wim" } | Where-Object { Test-Path $_ })
    if ($left) { Fail "the PreOS image outlived the ok run: $($left -join ', ')" }
    if ($st -notmatch 'image \S*preos\.wim deleted') { Fail 'run.log does not show the image deleted' }
    Say 'PreOS image deleted by the ok run'
}
# {bootmgr}'s default as a raw {guid}
function BootDefault {
    $l = & bcdedit.exe /enum '{bootmgr}' /v | Where-Object { $_ -match '^default\s' }
    return ("$l" -replace '^default\s+', '').Trim()
}
# wait until BitLocker reports $want on $mp (FullyEncrypted / FullyDecrypted)
function Wait-Bde([string]$mp, [string]$want, [int]$min) {
    $t0 = Get-Date
    while ("$((Get-BitLockerVolume -MountPoint $mp).VolumeStatus)" -ne $want) {
        if ((Get-Date) - $t0 -gt [timespan]::FromMinutes($min)) { Fail "$mp not $want after $min min ($((Get-BitLockerVolume -MountPoint $mp).VolumeStatus))" }
        Start-Sleep 10
    }
}

# partmove output as one line: Out-String wraps long errors at the console width, splitting a wanted phrase
function Flat($o) { (($o | ForEach-Object { "$_" }) -join ' ') -replace '\s+', ' ' }

# a command that must be refused, with $want in its message
function Refused {
    # (no declared parameters: partmove's --options must reach $args untouched, as in Pm)
    $why, $want, $rest = $args
    $o = & $pm @rest 2>&1
    $rc = $LASTEXITCODE
    Say ($o | Out-String -Width 160)
    if ($rc -eq 0) { Fail "$why was not refused" }
    if ((Flat $o) -notmatch [regex]::Escape($want)) { Fail "$why refused for another reason (exit $rc)" }
}

# --- hiber (#99) ---
$powerKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Power'
# The first 4 bytes of <letter>\hiberfil.sys read off the raw volume: while
# hibernation is on the kernel holds the file open exclusively, but a handle
# with no data access still gets its clusters, and \\.\<letter> reads them
$hiberSigSrc = @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class HiberSig {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr sa, uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool DeviceIoControl(SafeFileHandle h, uint code, ref long input, int inputLen, byte[] output, int outputLen, out int returned, IntPtr overlapped);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetFilePointerEx(SafeFileHandle h, long distance, out long newPos, uint method);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool ReadFile(SafeFileHandle h, byte[] buf, int len, out int read, IntPtr overlapped);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool GetDiskFreeSpaceW(string root, out uint sectorsPerCluster, out uint bytesPerSector, out uint freeClusters, out uint totalClusters);

    public static string Read(string letter) {
        // FILE_READ_ATTRIBUTES only: no share-mode conflict with the kernel's open
        SafeFileHandle f = CreateFileW(letter + "\\hiberfil.sys", 0x80, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero);
        if (f.IsInvalid) return "no hiberfil.sys (" + Marshal.GetLastWin32Error() + ")";
        long vcn = 0;
        byte[] rp = new byte[64];
        int got;
        // FSCTL_GET_RETRIEVAL_POINTERS; ERROR_MORE_DATA still fills the first extent
        bool ok = DeviceIoControl(f, 0x00090073, ref vcn, 8, rp, rp.Length, out got, IntPtr.Zero);
        int err = Marshal.GetLastWin32Error();
        f.Dispose();
        if (!ok && err != 234) return "no retrieval pointers (" + err + ")";
        if (BitConverter.ToInt32(rp, 0) < 1) return "no extents";
        long lcn = BitConverter.ToInt64(rp, 24);
        if (lcn < 0) return "first cluster not allocated";
        uint spc, bps, fc, tc;
        if (!GetDiskFreeSpaceW(letter + "\\", out spc, out bps, out fc, out tc)) return "no geometry (" + Marshal.GetLastWin32Error() + ")";
        SafeFileHandle v = CreateFileW("\\\\.\\" + letter, 0x80000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero);
        if (v.IsInvalid) return "volume not opened (" + Marshal.GetLastWin32Error() + ")";
        try {
            long pos;
            if (!SetFilePointerEx(v, lcn * spc * bps, out pos, 0)) return "seek failed (" + Marshal.GetLastWin32Error() + ")";
            byte[] b = new byte[Math.Max(4096, (int)bps)];
            int n;
            if (!ReadFile(v, b, b.Length, out n, IntPtr.Zero) || n < 4) return "read failed (" + Marshal.GetLastWin32Error() + ")";
            char[] c = new char[4];
            for (int i = 0; i < 4; i++) c[i] = (b[i] > 32 && b[i] < 127) ? (char)b[i] : '.';
            return new string(c);
        } finally { v.Dispose(); }
    }
}
'@
function HiberSig([string]$letter = 'C:') {
    try {
        if (-not ('HiberSig' -as [type])) { Add-Type -TypeDefinition $hiberSigSrc }
        [HiberSig]::Read($letter)
    } catch { "not read: $_" }
}
# a hiberfil.sys whose header says HIBR (a fast-startup image) and nothing more
function FakeHiber([string]$root) {
    $b = New-Object byte[] 4096
    [Text.Encoding]::ASCII.GetBytes('HIBR').CopyTo($b, 0)
    [IO.File]::WriteAllBytes("$root\hiberfil.sys", $b)
    Say "wrote a fake hibernation image: $root\hiberfil.sys (HIBR)"
}
# a small BitLocker partition at the end of the system disk (behind the room the
# queued Data +256MiB needs): its letter and recovery password go to bdex-*.txt
function NewBdePart {
    $d = Get-Disk | Select-Object -First 1
    $size = 320MB
    $off = [int64]([math]::Floor(($d.Size - $size - 2MB) / 1MB) * 1MB)
    $p = New-Partition -DiskNumber $d.Number -Offset $off -Size $size -AssignDriveLetter
    $x = "$($p.DriveLetter):"
    Format-Volume -Partition $p -FileSystem NTFS -NewFileSystemLabel BdeX -Confirm:$false | Out-Null
    $kp = Enable-BitLocker -MountPoint $x -EncryptionMethod XtsAes128 -UsedSpaceOnly -RecoveryPasswordProtector -WarningAction SilentlyContinue
    $key = ($kp.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' | Select-Object -First 1).RecoveryPassword
    if (-not $key) { Fail 'no recovery password for the BdeX partition' }
    Set-Content -Encoding ascii "$dir\bdex-key.txt" $key
    Set-Content -Encoding ascii "$dir\bdex-letter.txt" $x
    Set-Content -Encoding ascii "$dir\bdex-offset.txt" $off
    $t0 = Get-Date
    while ((Get-BitLockerVolume -MountPoint $x).VolumeStatus -ne 'FullyEncrypted') {
        if ((Get-Date) - $t0 -gt [timespan]::FromMinutes(15)) { Fail "$x not FullyEncrypted after 15 min" }
        Start-Sleep 5
    }
    Say "made $x (BdeX) at $off, disk $($d.Number) #$($p.PartitionNumber), BitLocker, fully encrypted"
}
function RemoveBdePart {
    $d = (Get-Disk | Select-Object -First 1).Number
    $off = [int64](Get-Content "$dir\bdex-offset.txt")
    $p = @(Get-Partition -DiskNumber $d | Where-Object Offset -eq $off)
    if ($p.Count -ne 1) { Fail "cannot find the BdeX partition at $off to remove ($($p.Count) matches)" }
    Remove-Partition -DiskNumber $d -PartitionNumber $p[0].PartitionNumber -Confirm:$false
    Remove-Item -Force -ErrorAction SilentlyContinue "$dir\bdex-key.txt", "$dir\bdex-letter.txt", "$dir\bdex-offset.txt"
    Say "removed the BdeX partition (#$($p[0].PartitionNumber))"
}
# the PreOS queue folder on the ESP as name/size/write-time lines: a boot that
# refuses must write nothing there (#99)
function QueueFiles {
    $l = 'S'
    if (Test-Path "${l}:\") { Fail "drive ${l}: is taken; QueueFiles mounts the ESP there" }
    $null = & mountvol.exe "${l}:" /s
    try {
        if (-not (Test-Path "${l}:\disk-manage\preos")) { return 'no queue folder on the ESP' }
        (Get-ChildItem -Force "${l}:\disk-manage\preos" | Sort-Object Name |
            ForEach-Object { "$($_.Name) $($_.Length) $($_.LastWriteTimeUtc.Ticks)" }) -join '; '
    } finally { $null = & mountvol.exe "${l}:" /d }
}
function SaveQueueFiles { $q = QueueFiles; Set-Content -Encoding ascii "$dir\queue-files.txt" $q; Say "queue folder: $q" }
# the latest Kernel-Boot 27 ("The boot type was 0x..."): 0x0 cold boot, 0x1 a
# resume from fast startup (hybrid boot), 0x2 a resume from hibernation
function BootType {
    $e = Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Microsoft-Windows-Kernel-Boot'; Id = 27 } -MaxEvents 1 -ErrorAction SilentlyContinue
    if (-not $e) { return 'none logged' }
    $m = [regex]::Match("$($e.Message)", '0x[0-9a-fA-F]+')
    $t = if ($m.Success) { $m.Value } else { "$($e.Properties | ForEach-Object Value)" }
    "$t at $($e.TimeCreated.ToString('s'))"
}
# the run log's hibernation-check line
function HiberLine([string]$st) {
    "$($st -split "`r?`n" | Where-Object { $_ -match 'hibernation check:' } | Select-Object -Last 1)".Trim()
}
# a PreOS boot that refused (#99) wrote nothing: queued with the boot spent, no
# run log, the queue folder as it was, nothing armed, Data where it was
function CheckNotRun([string]$why) {
    $st = Status
    if ($st -notmatch 'used without running it') { Fail "$why : not 'queued, boot spent'" }
    if ($st -match 'PreOS run log') { Fail "$why : PreOS wrote a run log" }
    $was = "$(Get-Content -Raw "$dir\queue-files.txt")".Trim()
    $now = "$(QueueFiles)".Trim()
    if ($now -ne $was) { Fail "$why : the queue folder changed (was: $was) (now: $now)" }
    if ((& bcdedit.exe /enum '{bootmgr}' | Out-String) -match 'bootsequence') { Fail "$why : a boot is still armed" }
    CheckMoved ([int64](Get-Content "$dir\moved-offset.txt")) 0 $why
}
# a reservation of Data +256MiB for PreOS; with $warn (hibernation or fast
# startup on) it must warn to restart, not shut down
function ReserveData([bool]$warn = $true) {
    $dp = RoomyDataPart
    Set-Content "$dir\moved-offset.txt" $dp.Part.Offset
    Hashes "$($dp.Part.DriveLetter):" | Export-Csv -NoTypeInformation "$dir\hashes.csv"
    Say "queueing: move disk $($dp.Disk) part #$($dp.Part.PartitionNumber) by +256MiB"
    $o = Pm move $dp.Disk $dp.Part.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
    if ($warn -and (Flat $o) -notmatch 'restart, not a shut down') { Fail 'the reservation did not warn to restart, not shut down' }
    if ((Status) -notmatch 'next restart is armed') { Fail 'not armed after move --preos' }
    SaveQueueFiles
}
# after a fast-startup resume: a logon (autologon) and the boot-type event
# start this script with -Event resume
function ResumeHooks {
    $wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
    Set-ItemProperty $wl AutoAdminLogon '1'
    Set-ItemProperty $wl DefaultUserName 'tester'
    Set-ItemProperty $wl DefaultPassword 'preos-test'
    Set-ItemProperty $wl DefaultDomainName $env:COMPUTERNAME
    Remove-ItemProperty $wl AutoLogonCount -ErrorAction SilentlyContinue
    $tr = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\preos-guest.ps1 -Event resume'
    $null = schtasks.exe /create /tn ssdtest-resume-logon /sc onlogon /ru SYSTEM /rl HIGHEST /tr $tr /f
    if ($LASTEXITCODE -ne 0) { Fail 'could not register the logon task' }
    $q = "*[System[Provider[@Name='Microsoft-Windows-Kernel-Boot'] and EventID=27]]"
    $null = schtasks.exe /create /tn ssdtest-resume-boot /sc onevent /ec System /mo $q /ru SYSTEM /rl HIGHEST /tr $tr /f
    if ($LASTEXITCODE -ne 0) { Fail 'could not register the boot-type event task' }
    Say 'registered the resume tasks (logon with autologon, Kernel-Boot 27)'
}
# the hibernation settings hiber-1 found, and no resume tasks
function RestoreHiber {
    $null = schtasks.exe /delete /tn ssdtest-resume-logon /f 2>&1
    $null = schtasks.exe /delete /tn ssdtest-resume-boot /f 2>&1
    $s = "$(Get-Content "$dir\hiber-state.txt")" -split ' '
    if ($s[0] -ne 'True') { $null = & powercfg.exe /h off }
    if ($s.Count -gt 1 -and $s[1] -ne '') { Set-ItemProperty $powerKey HiberbootEnabled -Value ([int]$s[1]) -Type DWord }
    Say "hibernation as found: C:\hiberfil.sys $(Test-Path C:\hiberfil.sys)"
}
# the same PreOS start refuses a disk that changed after the reservation: a
# partition made where the queued move writes -> restart -> hiber-7
function ReserveBlocked {
    ReserveData $false
    $dp = DataPart
    $end = $dp.Part.Offset + $dp.Part.Size
    $np = New-Partition -DiskNumber $dp.Disk -Offset $end -Size 64MB -GptType '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' -AssignDriveLetter
    $null = $np | Format-Volume -FileSystem NTFS -NewFileSystemLabel Block -Confirm:$false
    $np = Get-Partition -DiskNumber $dp.Disk -PartitionNumber $np.PartitionNumber
    Set-Content "$($np.DriveLetter):\block.txt" 'made after the reservation, inside the range the move writes'
    Set-Content "$dir\block.txt" "$($np.PartitionNumber) $($np.Offset) $($np.Size)"
    Say "made partition #$($np.PartitionNumber) ($($np.DriveLetter):) at $($np.Offset), behind Data: inside the move's target"
    if ((Status) -notmatch 'next restart is armed') { Fail 'the reservation is no longer armed' }
    Set-Content -Encoding ascii "$dir\mode" 'hiber-7'
    Restart
}
# shut down with fast startup: Windows hibernates its session and the VM powers
# off; the host powers it on again
function HybridOff {
    Start-Sleep 15
    $o = & shutdown.exe /s /hybrid /f /t 10 2>&1
    if ($LASTEXITCODE -ne 0) { Fail "shutdown /s /hybrid failed (exit $LASTEXITCODE): $o" }
    Say 'PHASE hiber-shutdown: shutting down with fast startup'
    if ($com) { $com.Close() }
    exit
}

if ($Event -eq 'register') {
    schtasks.exe /create /tn ssdtest-onlogon /sc onstart /ru SYSTEM /rl HIGHEST `
        /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\preos-guest.ps1" /f | Out-Null
    Say 'registered the startup task'
    exit
}

if (-not $mode) { $mode = 'queue-run-1' }
Say "preos-guest: mode=$mode"
Set-Location $dir
# schedule-test's guest lives in its own script; hand COM1 over first - while
# the parent holds it the child's SerialPort open is denied and its output
# would never reach serial-*.log
if ($mode -like 'sched-*') { if ($com) { $com.Close(); $com = $null }; & "$dir\schedule-guest.ps1" -Mode $mode; exit }
Show (Get-Partition | Sort-Object DiskNumber, Offset | Format-Table DiskNumber, PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize | Out-String)

switch ($mode) {
    'queue-run-1' {
        # a re-run after a failed one may find that run's queue: start clean
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        $dp = RoomyDataPart
        Set-Content "$dir\moved-offset.txt" $dp.Part.Offset
        Hashes "$($dp.Part.DriveLetter):" | Export-Csv -NoTypeInformation "$dir\hashes.csv"
        Say "queueing: move disk $($dp.Disk) part #$($dp.Part.PartitionNumber) by +512MiB"
        Pm move $dp.Disk $dp.Part.PartitionNumber --by +512M --preos --apply --yes --allow-system-disk
        $st = Status
        if ($st -notmatch 'queued') { Fail "not queued after move --preos" }
        Set-Content -Encoding ascii "$dir\mode" 'queue-run-2'
        Restart
    }
    'queue-run-2' {
        $off = [int64](Get-Content "$dir\moved-offset.txt")
        CheckMoved $off 536870912 'after PreOS'
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done: $st" }
        CheckUnstaged $st
        Set-Content -Encoding ascii "$dir\mode" 'crash-1'
        Say 'PHASE queue-run OK'
        Off
    }
    'crash-1' {
        $dp = RoomyDataPart
        Set-Content "$dir\moved-offset.txt" $dp.Part.Offset
        Say "queueing: move disk $($dp.Disk) part #$($dp.Part.PartitionNumber) by +256MiB"
        Pm move $dp.Disk $dp.Part.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
        Set-Content -Encoding ascii "$dir\mode" 'crash-2'
        Restart
    }
    'crash-2' {
        # first Windows boot after the host's hard power-off. PreOS re-arms its own
        # next boot (preos_self_arm), so a loss mid-run boots straight back into
        # PreOS, which resumes and finishes before Windows comes up
        $st = Status
        if ($st -match 'not re-armed:') { Fail 'PreOS could not re-arm its own next boot (see the run log above)' }
        if ($st -match 'finished') {
            if ($st -match 'boot 2/3: armed') {
                if (([regex]::Matches($st, 'start at step')).Count -lt 2) { Fail 'a second PreOS boot but only one run start in the log' }
                Say 'PHASE self-arm OK'
            } else {
                Say 'the power loss landed after the run finished'
            }
            Set-Content -Encoding ascii "$dir\mode" 'bootlimit-1'
            Say 'PHASE crash-resume OK'
            Off
        }
        # interrupted is only right when the loss hit before PreOS re-armed
        Say 'the power loss landed before PreOS re-armed (or during its first steps)'
        if ($st -notmatch 'interrupted|queued') { Fail "unexpected status after power loss: $st" }
        if ($st -match 'interrupted') {
            # the journal of the half-done move is all that knows where its copy
            # stands: --cancel must refuse to delete it (spec/PreOS.tla NoOrphanMove)
            $o = & $pm preos --cancel 2>&1
            $rc = $LASTEXITCODE
            Say ($o | Out-String -Width 160)
            if ($rc -eq 0) { Fail "--cancel deleted the queue of a half-done move" }
            if ((Flat $o) -notmatch 'half done') { Fail "--cancel failed for another reason (exit $rc)" }
            if ((Status) -notmatch 'interrupted') { Fail "the refused --cancel changed the status" }
            Say 'PHASE cancel-refused OK'
        }
        Pm preos --rearm
        Set-Content -Encoding ascii "$dir\mode" 'crash-3'
        Restart
    }
    # by hand (not part of a stage): a failed test left a move half done - --rearm,
    # let PreOS finish it, report, power off
    'fix-1' {
        $null = Status
        Pm preos --rearm
        Set-Content -Encoding ascii "$dir\mode" 'fix-2'
        Restart
    }
    'fix-2' {
        $st = Status
        if ($st -notmatch 'finished') { Fail "not finished after --rearm: $st" }
        CheckUnstaged $st
        Say 'PHASE fix OK'
        Off
    }
    'crash-3' {
        $off = [int64](Get-Content "$dir\moved-offset.txt")
        # status first: it prints PreOS's run.log, wanted even when the check fails
        $st = Status
        CheckMoved $off 268435456 'after resume'
        if ($st -notmatch 'finished') { Fail "status not done after resume: $st" }
        CheckUnstaged $st
        Set-Content -Encoding ascii "$dir\mode" 'bootlimit-1'
        Say 'PHASE crash-resume OK'
        Off
    }
    'bootlimit-1' {
        # the boot limit: the host kills PreOS on every boot; after MAX_BOOTS (3)
        # PreOS stops re-arming and Windows comes up with the run interrupted
        $dp = RoomyDataPart
        Set-Content "$dir\moved-offset.txt" $dp.Part.Offset
        Say "queueing: move disk $($dp.Disk) part #$($dp.Part.PartitionNumber) by +256MiB (boot-limit test)"
        Pm move $dp.Disk $dp.Part.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk

        Set-Content -Encoding ascii "$dir\mode" 'bootlimit-2'
        OffForPreos
    }
    'bootlimit-2' {
        $st = Status
        if ($st -match 'finished') { Fail 'the run finished between the power losses (retune -KillCopyMB)' }
        if ($st -notmatch 'interrupted') { Fail "unexpected status after the power losses: $st" }
        if ($st -notmatch 'boot 2/3: armed') { Fail 'PreOS did not re-arm after the first power loss' }
        if ($st -notmatch 'boot 3/3: not re-arming \(limit\)') { Fail 'Windows came up before the boot limit (a power loss missed PreOS?)' }
        if ($st -match 'boot 4/') { Fail 'PreOS booted past the limit' }
        if ((& bcdedit.exe /enum '{bootmgr}' | Out-String) -match 'bootsequence') { Fail 'still armed past the limit' }
        Say 'PHASE boot-limit OK'
        # a half-done move: --cancel refuses, --rearm (fresh count) finishes it
        $o = & $pm preos --cancel 2>&1
        $rc = $LASTEXITCODE
        Say ($o | Out-String -Width 160)
        if ($rc -eq 0) { Fail '--cancel deleted the queue of a half-done move' }
        if ((Flat $o) -notmatch 'half done') { Fail "--cancel failed for another reason (exit $rc)" }
        Say 'PHASE cancel-refused OK'
        Pm preos --rearm
        Set-Content -Encoding ascii "$dir\mode" 'bootlimit-3'
        Restart
    }
    'bootlimit-3' {
        $off = [int64](Get-Content "$dir\moved-offset.txt")
        $st = Status
        CheckMoved $off 268435456 'after the boot limit + rearm'
        if ($st -notmatch 'finished') { Fail "status not done after rearm: $st" }
        CheckUnstaged $st
        # run.log keeps appending: the boot after --rearm counts from 1 again
        if ($st -notmatch '(?s)boot 3/3: not re-arming.*boot 1/3: armed') { Fail '--rearm did not restart the boot count' }
        Set-Content -Encoding ascii "$dir\mode" 'cancel-1'
        Say 'PHASE boot-limit-resume OK'
        Off
    }
    'cancel-1' {
        $dp = DataPart
        Pm move $dp.Disk $dp.Part.PartitionNumber --by +128M --preos --apply --yes --allow-system-disk
        $st = Status
        if ($st -notmatch 'queued') { Fail "not queued" }
        Pm preos --cancel
        $st = Status
        if ($st -notmatch 'no PreOS queue') { Fail "still queued after --cancel: $st" }
        $bm = (& bcdedit.exe /enum '{bootmgr}' | Out-String)
        if ($bm -match 'bootsequence') { Fail "bootsequence still armed after --cancel" }
        Set-Content -Encoding ascii "$dir\mode" 'calloc-1'
        Say 'PHASE cancel OK'
        Off
    }
    'calloc-1' {
        # allocate --preos (#86): the donor shrinks online while the queue is
        # reserved (the staged image has no NTFS shrink), then the queue -
        # written with the shrink already done - slides the in-between
        # partition right and extends the target. Two new partitions in the
        # free tail make the donor so every write range sits behind Data and
        # the staged image can live on C:. A failed previous attempt can leave
        # a queue, a result, an image and the Stag partitions: clean all of it
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        if ((Status) -notmatch 'no PreOS queue') { Fail 'a leftover queue survived --cancel' }
        # leftover Stag partitions from a previous attempt go first, highest number
        # first so the numbers of the ones still to delete do not shift
        $d = (Get-Disk | Select-Object -First 1).Number
        $stale = @(Get-Partition -DiskNumber $d -ErrorAction SilentlyContinue | Where-Object {
            $lbl = ''
            if ($_.DriveLetter) { $lbl = (Get-Volume -DriveLetter $_.DriveLetter -ErrorAction SilentlyContinue).FileSystemLabel }
            ([string]$_.DriveLetter) -in 'E','F' -or $lbl -in 'StagE','StagF'
        } | Sort-Object PartitionNumber -Descending)
        foreach ($q in $stale) {
            Say "deleting leftover partition #$($q.PartitionNumber) (letter $($q.DriveLetter)) from a previous run"
            Pm delete $d $q.PartitionNumber --apply --yes --allow-system-disk | Out-Null
        }
        # the phases before (and an earlier calloc) move Data right and grow it:
        # take it back to 2 GiB and against the partition in front of it, so the
        # two 1200 MiB Stag partitions always fit behind it
        $dp = DataPart
        if ($dp.Disk -ne $d) { Fail "Data is on disk $($dp.Disk), expected $d" }
        if ($dp.Part.Size -gt 2GB) {
            Say "Data is $([math]::Floor($dp.Part.Size / 1MB)) MiB: shrinking it back to 2048 MiB online first"
            Pm resize $d $dp.Part.PartitionNumber --size 2G --apply --yes --allow-system-disk | Out-Null
            $dp = DataPart
        }
        $tail = (Get-Disk -Number $d).Size - $dp.Part.Offset - $dp.Part.Size
        $prev = Get-Partition -DiskNumber $d | Where-Object { $_.Offset -lt $dp.Part.Offset } | Sort-Object Offset | Select-Object -Last 1
        $gap = [math]::Floor(($dp.Part.Offset - $prev.Offset - $prev.Size) / 1MB)
        # always close a gap in front of Data: create is first-fit, and a Stag
        # partition that lands in that gap is not between the target and the donor
        if ($gap -gt 0) {
            Say "$gap MiB free in front of Data ($([math]::Floor($tail / 1MB)) MiB behind it): moving it back first"
            Pm move $d $dp.Part.PartitionNumber --by "-${gap}M" --apply --yes --allow-system-disk | Out-Null
            $dp = DataPart
        }
        # a C: ask slides the live WinRE's recovery partition: the queue cannot
        # carry the disable/enable bracket (no reagentc in PreOS) - refused
        # (an interrupted earlier phase can leave free space right after C:, which
        # allocate takes first: ask for more than that so the recovery must slide)
        $cp = Get-Partition -DriveLetter C
        $cnum = $cp.PartitionNumber
        $next = Get-Partition -DiskNumber $d | Where-Object { $_.Offset -gt $cp.Offset } | Sort-Object Offset | Select-Object -First 1
        $cgap = [math]::Floor(($next.Offset - $cp.Offset - $cp.Size) / 1MB)
        $ask = $cgap + 256
        Say "$cgap MiB free right after C:: asking for ${ask} MiB"
        Refused 'allocate --preos that must move the live WinRE' 'reagentc' allocate $d --from $dp.Part.PartitionNumber --to $cnum --size "${ask}M" --preos --apply --yes --allow-system-disk
        if ((Status) -notmatch 'no PreOS queue') { Fail 'the refused allocate left a queue' }
        # StagE between the target and the donor slides right; StagF (the donor)
        # shrinks online at reservation, then slides right into its own freed tail
        # placed explicitly right behind Data: first-fit would take any hole an
        # earlier phase left in front (cmove leaves one before C:)
        $dend = [math]::Ceiling(($dp.Part.Offset + $dp.Part.Size) / 1MB)
        Pm create $d --size 1200M --offset "${dend}M" --fs ntfs --label StagE --letter E --apply --yes --allow-system-disk | Out-Null
        Pm create $d --size 1200M --offset "$($dend + 1200)M" --fs ntfs --label StagF --letter F --apply --yes --allow-system-disk | Out-Null
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        foreach ($t in 'E', 'F') { foreach ($i in 1..2) { [IO.File]::WriteAllBytes("${t}:\stag$i.bin", [PreosData]::Make($i * 10 + [int][char]$t, 16MB)) } }
        $e = Get-Partition -DriveLetter E; $f = Get-Partition -DriveLetter F
        Set-Content "$dir\alloc-before.txt" "$($dp.Part.PartitionNumber) $($dp.Part.Offset) $($dp.Part.Size) $($e.PartitionNumber) $($e.Offset) $($e.Size) $($f.PartitionNumber) $($f.Offset) $($f.Size)"
        Hashes 'E:\' | Export-Csv -NoTypeInformation "$dir\ehashes.csv"
        Hashes 'F:\' | Export-Csv -NoTypeInformation "$dir\fhashes.csv"
        Say "queueing: allocate disk $d --from #$($f.PartitionNumber) --to #$($dp.Part.PartitionNumber) --size 512M"
        $o = Pm allocate $d --from $f.PartitionNumber --to $dp.Part.PartitionNumber --size 512M --preos --apply --yes --allow-system-disk
        $fl = Flat $o
        foreach ($step in 'shrink', 'move', 'extend') {
            if ($fl -notmatch $step) { Fail "the queued plan shows no $step step" }
        }
        if ((Status) -notmatch 'queued') { Fail 'allocate not queued' }
        Set-Content -Encoding ascii "$dir\mode" 'calloc-2'
        Restart
    }
    'calloc-2' {
        # this boot is the main check: Windows came up after the staged image ran
        # the composite and the queue reported every step done
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after allocate --preos: $st" }
        CheckUnstaged $st
        $w = (Get-Content "$dir\alloc-before.txt") -split ' '
        $dp = DataPart
        $e = Get-Partition -DriveLetter E; $f = Get-Partition -DriveLetter F
        if ($dp.Part.Offset -ne [int64]$w[1]) { Fail "Data moved: at $($dp.Part.Offset), was $($w[1])" }
        if ($dp.Part.Size -ne ([int64]$w[2] + 536870912)) { Fail "Data size $($dp.Part.Size), expected $([int64]$w[2] + 536870912)" }
        if ($e.Offset -ne ([int64]$w[4] + 536870912)) { Fail "StagE at $($e.Offset), expected $($w[4]) + 512MiB" }
        if ($e.Size -ne [int64]$w[5]) { Fail "StagE size $($e.Size), expected $($w[5])" }
        if ($f.Offset -ne ([int64]$w[7] + 536870912)) { Fail "StagF at $($f.Offset), expected $($w[7]) + 512MiB" }
        if ($f.Size -ne ([int64]$w[8] - 536870912)) { Fail "StagF size $($f.Size), expected $($w[8]) - 512MiB" }
        foreach ($t in 'E', 'F') {
            $a = (Hashes "${t}:\" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
            $b = (Import-Csv "$dir\$($t.ToLower())hashes.csv" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
            if ($a -ne $b) { Fail "files on ${t}: changed" }
            $scan = Repair-Volume -DriveLetter $t -Scan
            if ("$scan" -ne 'NoErrorsFound') { Fail "${t}: scan: $scan" }
        }
        $scan = Repair-Volume -DriveLetter $dp.Part.DriveLetter -Scan
        if ("$scan" -ne 'NoErrorsFound') { Fail "Data scan after the PreOS extend: $scan" }
        Say "composite verified: Data +512MiB at its offset, StagE/StagF moved +512MiB, StagF -512MiB"
        # the staging partitions served their turn: drop them so later phases see
        # the same disk the rest of the suite was written for
        Pm delete $dp.Disk $f.PartitionNumber --apply --yes --allow-system-disk | Out-Null
        Pm delete $dp.Disk $e.PartitionNumber --apply --yes --allow-system-disk | Out-Null
        Set-Content -Encoding ascii "$dir\mode" 'cmove-1'
        Say 'PHASE calloc OK'
        Off
    }
    { $_ -in 'cmove-1', 'cfall-1' } {
        # the running Windows' own partition: tagged files on it, then make room
        # behind it (online shrink) and queue the move into that room
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        # cfall: the boot default the pin (#63) must give back afterwards
        Set-Content -Encoding ascii "$dir\bootdefault.txt" (BootDefault)
        $c = Get-Partition -DriveLetter C
        New-Item -ItemType Directory -Force "$dir\cdata" | Out-Null
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        foreach ($i in 101..104) { [IO.File]::WriteAllBytes("$dir\cdata\data$i.bin", [PreosData]::Make($i, 64MB)) }
        Hashes "$dir\cdata" | Export-Csv -NoTypeInformation "$dir\chashes.csv"
        Say "shrinking C: (disk $($c.DiskNumber) part #$($c.PartitionNumber)) by 512MiB"
        Pm resize $c.DiskNumber $c.PartitionNumber --by -512M --apply --yes --allow-system-disk
        $c = Get-Partition -DriveLetter C
        Set-Content "$dir\c-offset.txt" $c.Offset
        if ($mode -eq 'cfall-1') {
            # the image must go outside C: to survive the power losses, and the recovery
            # partition is sized for WinRE alone: make room for it on Data
            $dp = DataPart
            Get-ChildItem "$($dp.Part.DriveLetter):\data*.bin" | Select-Object -First 16 | Remove-Item
        }
        Say "queueing: move C: (offset $($c.Offset)) by +256MiB"
        $o = Pm move $c.DiskNumber $c.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
        if ((Status) -notmatch 'queued') { Fail "C: move not queued" }
        if ($mode -eq 'cfall-1' -and (Flat $o) -match 'no room for the PreOS image outside') {
            # cut off with the image on C:, the VM could not boot again: do not start
            Pm preos --cancel
            Fail 'the PreOS image went onto C: (no room elsewhere)'
        }
        Set-Content -Encoding ascii "$dir\mode" ($mode -replace '-1$', '-2')
        if ($mode -eq 'cfall-1') { OffForPreos } else { Restart }
    }
    { $_ -in 'cmove-2', 'cfall-2' } {
        # this boot itself is the main check: Windows came up from the moved C:
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after the C: move: $st" }
        CheckUnstaged $st
        if ($mode -eq 'cfall-2') {
            # the host cut 3 PreOS boots off mid-copy: the third did not re-arm (limit),
            # and only the pinned boot default brought the 4th back into PreOS
            if ($st -notmatch 'boot 3/3: not re-arming \(limit\)') { Fail 'the boot limit was not reached (retune -KillCopyMB)' }
            if ($st -notmatch 'boot 4/3') { Fail 'no 4th PreOS boot: the pinned default did not boot' }
            if ($st -notmatch 'while C: moves') { Fail 'PreOS did not pin the boot default' }
            if ($st -notmatch 'boot default back to') { Fail 'PreOS did not give the boot default back' }
            $want = (Get-Content "$dir\bootdefault.txt").Trim()
            $now = BootDefault
            if ($now -ne $want) { Fail "boot default is $now, was $want before the move" }
            Say "boot default back to $now"
        }
        $off = [int64](Get-Content "$dir\c-offset.txt")
        $c = Get-Partition -DriveLetter C
        if ($c.Offset -ne $off + 268435456) { Fail "C: is at $($c.Offset), expected $($off + 268435456)" }
        $a = (Hashes "$dir\cdata" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        $b = (Import-Csv "$dir\chashes.csv" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        if ($a -ne $b) {
            Get-ChildItem "$dir\cdata" -File | ForEach-Object { Damage $_.FullName }
            Fail "files on C: changed"
        }
        Say "C: at $($c.Offset) (+268435456), $((Get-ChildItem "$dir\cdata" -File).Count) files intact"
        $scan = Repair-Volume -DriveLetter C -Scan
        Say "Repair-Volume -Scan C: $scan"
        if ("$scan" -ne 'NoErrorsFound') { Fail "C: scan: $scan" }
        $re = (& reagentc.exe /info | Out-String)
        Say $re
        if ($re -notmatch 'Enabled') { Fail 'WinRE not enabled after the C: move' }
        $bcd = (& bcdedit.exe /enum '{current}' | Out-String)
        Say $bcd
        if ($bcd -notmatch 'partition=C:') { Fail 'the boot entry does not point at C:' }
        # the room left behind C: (512 - 256 MiB): extend into it, as a user would
        Pm resize $c.DiskNumber $c.PartitionNumber --by +256M --apply --yes --allow-system-disk
        $scan = Repair-Volume -DriveLetter C -Scan
        if ("$scan" -ne 'NoErrorsFound') { Fail "C: scan after extend: $scan" }
        if ($mode -eq 'cmove-2') {
            Set-Content -Encoding ascii "$dir\mode" 'cfall-1'
            Say 'PHASE cmove OK'
        } else {
            Set-Content -Encoding ascii "$dir\mode" 'cshrink-1'
            Say 'PHASE cfall OK'
        }
        Off
    }
    'cshrink-1' {
        # (#13) the offline NTFS shrink of the running Windows' own C:, below
        # the floor Windows' shrink stops at (its unmovable files), run by PreOS
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        # moving clusters breaks shadow copies: the reservation refuses them, so
        # drop them and keep System Restore from making one before the restart
        Say ((& vssadmin.exe delete shadows /for=C: /all /quiet 2>&1) | Out-String)
        Disable-ComputerRestore -Drive 'C:\' -ErrorAction SilentlyContinue
        $c = Get-Partition -DriveLetter C
        New-Item -ItemType Directory -Force "$dir\sdata" | Out-Null
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        foreach ($i in 111..114) { [IO.File]::WriteAllBytes("$dir\sdata\data$i.bin", [PreosData]::Make($i, 64MB)) }
        Hashes "$dir\sdata" | Export-Csv -NoTypeInformation "$dir\shashes.csv"
        $min = (Get-PartitionSupportedSize -DriveLetter C).SizeMin
        Say "C: is $($c.Size) bytes; Windows' own shrink stops at $min"
        # Windows' reserved storage (~6 GB here) must stay free: a cut into it
        # is refused by the reserve check (the first run without it left C:
        # with 0 bytes usable, and Windows could no longer write a file).
        # Windows' own floor sits right at that reserve on this VM, so turn the
        # reserve off (cshrink-2 turns it back on) to cut below the floor
        $size = [int64]([math]::Floor(($min - 1GB) / 1MB) * 1MB)
        $o = & $pm ntfs-shrink $c.DiskNumber $c.PartitionNumber --size $size --preos --allow-system-disk 2>&1
        $txt = ($o | Out-String -Width 160)
        Say $txt
        if ($LASTEXITCODE -eq 0 -or $txt -notmatch 'reserved storage') { Fail "1 GB below Windows' minimum was not refused by the reserve check" }
        Say ((& dism.exe /Online /Set-ReservedStorageState /State:Disabled 2>&1) | Out-String)
        if ($LASTEXITCODE -ne 0) { Fail "DISM could not turn reserved storage off (exit $LASTEXITCODE)" }
        Set-Content "$dir\reserve-off.txt" 1
        Say ((& dism.exe /Online /Get-ReservedStorageState 2>&1) | Out-String)
        # the deepest cut below Windows' floor the live estimate accepts
        $picked = $null
        foreach ($below in @(4GB, 2GB, 1GB, 512MB, 256MB, 64MB)) {
            $size = [int64]([math]::Floor(($min - $below) / 1MB) * 1MB)
            if ($size -ge $c.Size -or $size -le 0) { continue }
            $o = & $pm ntfs-shrink $c.DiskNumber $c.PartitionNumber --size $size --preos --allow-system-disk 2>&1
            $rc = $LASTEXITCODE
            Say ($o | Out-String -Width 160)
            if ($rc -eq 0) { $picked = $size; break }
        }
        if (-not $picked) { Fail "no size below Windows' minimum ($min) was accepted" }
        # a rerun after a failed extend starts smaller: keep the first size
        if (-not (Test-Path "$dir\c-size.txt")) { Set-Content "$dir\c-size.txt" $c.Size }
        Set-Content "$dir\c-new.txt" $picked
        Set-Content "$dir\c-min.txt" $min
        Say "queueing: shrink C: from $($c.Size) to $picked ($([math]::Floor(($min - $picked) / 1MB)) MiB below Windows' minimum)"
        Pm ntfs-shrink $c.DiskNumber $c.PartitionNumber --size $picked --preos --apply --yes --allow-system-disk | Out-Null
        if ((Status) -notmatch 'queued') { Fail 'C: shrink not queued' }
        Set-Content -Encoding ascii "$dir\mode" 'cshrink-2'
        Restart
    }
    'cshrink-2' {
        # this boot is the first check: Windows came up from the shrunk C:
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after the C: shrink: $st" }
        CheckUnstaged $st
        if ($st -notmatch 'shrink planned') { Fail 'run.log does not show the offline shrink' }
        $want = [int64](Get-Content "$dir\c-new.txt")
        $c = Get-Partition -DriveLetter C
        if ($c.Size -ne $want) { Fail "C: is $($c.Size) bytes, expected $want" }
        $v = Get-Volume -DriveLetter C
        if ($v.Size -gt $c.Size) { Fail "the C: volume ($($v.Size)) is bigger than its partition ($($c.Size))" }
        # the reserve check's slack: Windows can still write (Get-Volume counts
        # the reserved storage as used)
        Say "C: has $($v.SizeRemaining) bytes usable"
        if ($v.SizeRemaining -lt 128MB) { Fail "C: was left with $($v.SizeRemaining) bytes usable" }
        try { [IO.File]::WriteAllBytes("$dir\sdata\write.bin", (New-Object byte[] (64MB))); Remove-Item "$dir\sdata\write.bin" }
        catch { Fail "C: takes no 64 MB file after the shrink: $($_.Exception.Message)" }
        $a = (Hashes "$dir\sdata" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        $b = (Import-Csv "$dir\shashes.csv" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        if ($a -ne $b) {
            Get-ChildItem "$dir\sdata" -File | ForEach-Object { Damage $_.FullName }
            Fail 'files on C: changed'
        }
        $min = [int64](Get-Content "$dir\c-min.txt")
        Say "C: is $($c.Size) bytes ($([math]::Floor(($min - $c.Size) / 1MB)) MiB below Windows' minimum), $((Get-ChildItem "$dir\sdata" -File).Count) files intact"
        $scan = Repair-Volume -DriveLetter C -Scan
        Say "Repair-Volume -Scan C: $scan"
        if ("$scan" -ne 'NoErrorsFound') { Fail "C: scan: $scan" }
        $re = (& reagentc.exe /info | Out-String)
        Say $re
        if ($re -notmatch 'Enabled') { Fail 'WinRE not enabled after the C: shrink' }
        $bcd = (& bcdedit.exe /enum '{current}' | Out-String)
        if ($bcd -notmatch 'partition=C:') { Fail 'the boot entry does not point at C:' }
        # give the space back, as later phases expect the disk; a hang here once
        # held the VM for an hour with nothing on COM1, so bound it and say why
        $back = [int64](Get-Content "$dir\c-size.txt") - $c.Size
        Say (& fsutil.exe fsinfo ntfsinfo C: | Out-String)
        Say "extending C: back by $back bytes"
        $job = Start-Job -ScriptBlock {
            param($pm, $d, $n, $by)
            $o = & $pm resize $d $n --by $by --apply --yes --allow-system-disk 2>&1
            "exit=$LASTEXITCODE"; $o | Out-String -Width 160
        } -ArgumentList $pm, $c.DiskNumber, $c.PartitionNumber, "+$([int64]($back / 1MB))M"
        if (-not (Wait-Job $job -Timeout 900)) {
            Say 'the extend has not returned after 15 minutes'
            Show (Get-Process | Where-Object { $_.ProcessName -match 'partmove|powershell|vds|wmiprvse|chkdsk' } | Select-Object Id, ProcessName, CPU, StartTime)
            Show (Get-WinEvent -LogName System -MaxEvents 40 -ErrorAction SilentlyContinue | Select-Object TimeCreated, ProviderName, Id, LevelDisplayName, Message)
            Show (Get-Partition -DriveLetter C)
            Show (Get-Volume -DriveLetter C)
            Fail 'extending C: back hung'
        }
        $r = (Receive-Job $job | Out-String)
        Say $r
        if ($r -notmatch 'exit=0') { Fail 'extending C: back failed' }
        Show (Get-Partition -DriveLetter C)
        $scan = Repair-Volume -DriveLetter C -Scan
        if ("$scan" -ne 'NoErrorsFound') { Fail "C: scan after extend: $scan" }
        Remove-Item -Recurse -Force "$dir\sdata"
        Remove-Item -Force "$dir\c-size.txt"
        if (Test-Path "$dir\reserve-off.txt") {
            Say ((& dism.exe /Online /Set-ReservedStorageState /State:Enabled 2>&1) | Out-String)
            Remove-Item -Force "$dir\reserve-off.txt"
        }
        Set-Content -Encoding ascii "$dir\mode" 'mpreos-1'
        Say 'PHASE cshrink OK'
        Off
    }
    'mpreos-1' {
        # (#86) merge --preos: B right behind Data holds a file another process
        # keeps open, so the online merge refuses; the queued one moves B's
        # files into Data in PreOS, deletes B and extends Data over it
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        $d = (Get-Disk | Select-Object -First 1).Number
        # a leftover B from an earlier attempt goes first
        $old = @(Get-Partition -DiskNumber $d | Where-Object { $_.DriveLetter -and (Get-Volume -DriveLetter $_.DriveLetter -ErrorAction SilentlyContinue).FileSystemLabel -eq 'MergeB' })
        foreach ($q in $old) { Remove-Partition -DiskNumber $d -PartitionNumber $q.PartitionNumber -Confirm:$false }
        $dp = DataPart
        if ($dp.Part.Size -gt 2GB) { Pm resize $d $dp.Part.PartitionNumber --size 2G --apply --yes --allow-system-disk | Out-Null; $dp = DataPart }
        $tail = (Get-Disk -Number $d).Size - $dp.Part.Offset - $dp.Part.Size
        if ($tail -lt 600MB) {
            Pm resize $d $dp.Part.PartitionNumber --size "$([int64](($dp.Part.Size - 512MB) / 1MB))M" --apply --yes --allow-system-disk | Out-Null
            $dp = DataPart
        }
        $bOff = $dp.Part.Offset + $dp.Part.Size
        $used = @([IO.DriveInfo]::GetDrives() | ForEach-Object { $_.Name[0] })
        $letter = [char[]](72..90) | Where-Object { $used -notcontains $_ } | Select-Object -First 1
        $b = New-Partition -DiskNumber $d -Offset $bOff -Size 512MB -GptType '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' -DriveLetter $letter
        $b | Format-Volume -FileSystem NTFS -NewFileSystemLabel MergeB -Confirm:$false | Out-Null
        $b = Get-Partition -DiskNumber $d -PartitionNumber $b.PartitionNumber
        New-Item -ItemType Directory -Force "$($letter):\mdata" | Out-Null
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        foreach ($i in 121..124) { [IO.File]::WriteAllBytes("$($letter):\mdata\data$i.bin", [PreosData]::Make($i, 32MB)) }
        Hashes "$($letter):\mdata" | Export-Csv -NoTypeInformation "$dir\mhashes.csv"
        Set-Content "$dir\m-want.txt" ($b.Offset + $b.Size - $dp.Part.Offset)
        Set-Content "$dir\m-boff.txt" $b.Offset
        # another process holds a file open with no sharing at all
        $hold = "`$f = [IO.File]::Open('$($letter):\mdata\data121.bin', 'Open', 'Read', 'None'); Start-Sleep 3600"
        Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', $hold -WindowStyle Hidden
        Start-Sleep 5
        $o = & $pm merge $d $dp.Part.PartitionNumber $b.PartitionNumber --allow-system-disk 2>&1
        $txt = ($o | Out-String -Width 160)
        Say $txt
        if ($LASTEXITCODE -eq 0 -or $txt -notmatch 'open in another process') { Fail 'the online merge did not refuse the open file' }
        Pm merge $d $dp.Part.PartitionNumber $b.PartitionNumber --preos --allow-system-disk | Out-Null
        Pm merge $d $dp.Part.PartitionNumber $b.PartitionNumber --preos --apply --yes --allow-system-disk | Out-Null
        if ((Status) -notmatch 'queued') { Fail 'merge not queued' }
        Set-Content -Encoding ascii "$dir\mode" 'mpreos-2'
        Restart
    }
    'mpreos-2' {
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after the merge: $st" }
        CheckUnstaged $st
        if ($st -notmatch 'deleted partition') { Fail 'run.log does not show the delete' }
        $d = (Get-Disk | Select-Object -First 1).Number
        $boff = [int64](Get-Content "$dir\m-boff.txt")
        if (Get-Partition -DiskNumber $d | Where-Object Offset -eq $boff) { Fail 'B is still there' }
        $dp = DataPart
        $want = [int64](Get-Content "$dir\m-want.txt")
        if ($dp.Part.Size -ne $want) { Fail "Data is $($dp.Part.Size) bytes, expected $want" }
        $v = $dp.Part | Get-Volume
        if ($v.Size -lt $want - 16MB) { Fail "Data's NTFS ($($v.Size)) was not extended to $want" }
        $root = "$($dp.Part.DriveLetter):\_merged_MergeB\mdata"
        $a = (Hashes $root | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        $bh = (Import-Csv "$dir\mhashes.csv" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        if ($a -ne $bh) { Fail "merged files differ: got [$a]" }
        $scan = Repair-Volume -DriveLetter $dp.Part.DriveLetter -Scan
        if ("$scan" -ne 'NoErrorsFound') { Fail "Data scan: $scan" }
        Remove-Item -Recurse -Force "$($dp.Part.DriveLetter):\_merged_MergeB"
        Say "merged: 4 files intact in $root, Data is $want bytes"
        Set-Content -Encoding ascii "$dir\mode" 'spreos-1'
        Say 'PHASE mpreos OK'
        Off
    }
    'spreos-1' {
        # (#86) split --preos: a folder of Data with a file another process keeps
        # open, so the online split refuses; --preos shrinks Data and makes the
        # new partition online while reserving, and only the folder move is queued
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        $d = (Get-Disk | Select-Object -First 1).Number
        # the new partition takes ~1 GiB over the folder's size: grow Data into
        # the tail when what is free inside cannot cover it (undone at the end)
        $dp = RoomyDataPart
        $v = $dp.Part | Get-Volume
        if ($v.SizeRemaining -lt 1400MB) {
            $need = [int64][math]::Ceiling((1400MB - $v.SizeRemaining) / 1MB)
            Pm resize $d $dp.Part.PartitionNumber --by "+${need}M" --apply --yes --allow-system-disk | Out-Null
            Set-Content "$dir\s-grew.txt" $need
            $dp = DataPart
        }
        $dl = $dp.Part.DriveLetter
        Set-Content "$dir\s-oldsize.txt" $dp.Part.Size
        New-Item -ItemType Directory -Force "${dl}:\splitme\sub" | Out-Null
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        foreach ($i in 131..133) { [IO.File]::WriteAllBytes("${dl}:\splitme\data$i.bin", [PreosData]::Make($i, 32MB)) }
        [IO.File]::WriteAllText("${dl}:\splitme\sub\note.txt", 'split me')
        Hashes "${dl}:\splitme" | Export-Csv -NoTypeInformation "$dir\shashes.csv"
        # another process holds a file open with no sharing at all
        $hold = "`$f = [IO.File]::Open('${dl}:\splitme\data131.bin', 'Open', 'Read', 'None'); Start-Sleep 3600"
        Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', $hold -WindowStyle Hidden
        Start-Sleep 5
        $o = & $pm split $d $dp.Part.PartitionNumber --dir splitme --label SplitQ --allow-system-disk 2>&1
        $txt = ($o | Out-String -Width 160)
        Say $txt
        if ($LASTEXITCODE -eq 0 -or $txt -notmatch 'open in another process') { Fail 'the online split did not refuse the open file' }
        Pm split $d $dp.Part.PartitionNumber --dir splitme --label SplitQ --preos --allow-system-disk | Out-Null
        Pm split $d $dp.Part.PartitionNumber --dir splitme --label SplitQ --preos --apply --yes --allow-system-disk | Out-Null
        if ((Status) -notmatch 'queued') { Fail 'split not queued' }
        # the host's half ran while reserving: Data shrank, the new partition
        # exists — and nothing moved yet
        $q = @(Get-Partition -DiskNumber $d | Where-Object { ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystemLabel -eq 'SplitQ' })
        if ($q.Count -ne 1) { Fail 'the new partition was not made while reserving' }
        $q = $q[0]
        if ((DataPart).Part.Size -ge [int64](Get-Content "$dir\s-oldsize.txt")) { Fail 'Data was not shrunk while reserving' }
        if (-not (Test-Path "${dl}:\splitme\data131.bin")) { Fail 'the folder moved before PreOS' }
        if (Test-Path "$($q.DriveLetter):\splitme") { Fail 'the folder is already on the new partition' }
        Set-Content -Encoding ascii "$dir\mode" 'spreos-2'
        Restart
    }
    'spreos-2' {
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after the split: $st" }
        CheckUnstaged $st
        $d = (Get-Disk | Select-Object -First 1).Number
        $q = @(Get-Partition -DiskNumber $d | Where-Object { ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystemLabel -eq 'SplitQ' })
        if ($q.Count -ne 1) { Fail "no single SplitQ partition ($($q.Count))" }
        $q = $q[0]
        if (-not $q.DriveLetter) { Fail 'the new partition has no drive letter' }
        $a = (Hashes "$($q.DriveLetter):\splitme" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        $bh = (Import-Csv "$dir\shashes.csv" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        if ($a -ne $bh) { Fail "split files differ: got [$a]" }
        $dp = DataPart
        $old = [int64](Get-Content "$dir\s-oldsize.txt")
        if ($q.Offset -ne $dp.Part.Offset + $dp.Part.Size) { Fail 'the new partition is not right behind Data' }
        if ($q.Offset + $q.Size -ne $dp.Part.Offset + $old) { Fail 'Data plus the new partition is not the old Data' }
        if (Test-Path "$($dp.Part.DriveLetter):\splitme") { Fail 'the folder is still on Data' }
        $scan = Repair-Volume -DriveLetter $q.DriveLetter -Scan
        if ("$scan" -ne 'NoErrorsFound') { Fail "split partition scan: $scan" }
        Say "split: 4 files intact on SplitQ ($($q.Size) bytes), Data is $($dp.Part.Size) bytes"
        # merge it back online: the folder lands under _merged_SplitQ, Data regrows over Q
        Pm merge $d $dp.Part.PartitionNumber $q.PartitionNumber --apply --yes --allow-system-disk | Out-Null
        $dp = DataPart
        if ($dp.Part.Size -ne $old) { Fail "Data is $($dp.Part.Size) bytes after merging back, expected $old" }
        Remove-Item -Recurse -Force "$($dp.Part.DriveLetter):\_merged_SplitQ"
        if (Test-Path "$dir\s-grew.txt") {
            Pm resize $d $dp.Part.PartitionNumber --by "-$([int64](Get-Content "$dir\s-grew.txt"))M" --apply --yes --allow-system-disk | Out-Null
            Remove-Item "$dir\s-grew.txt"
        }
        Set-Content -Encoding ascii "$dir\mode" 'bde-1'
        Say 'PHASE spreos OK'
        Off
    }
    'bde-1' {
        # BitLocker on Data: a move is refused before anything is written (fvevol blocks
        # raw writes into an encrypted volume), Windows resizes it encrypted while it is
        # unlocked, a locked one refuses the resize; decrypting leaves the files intact
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        $dp = DataPart
        $q = "$($dp.Part.DriveLetter):"
        $num = $dp.Part.PartitionNumber
        $v = Get-BitLockerVolume -MountPoint $q -ErrorAction SilentlyContinue
        if ($v -and $v.VolumeStatus -ne 'FullyDecrypted') {
            # an earlier failed run left it encrypted (and locked after the reboot): start over
            Say "$q left $($v.VolumeStatus) / $($v.LockStatus) by an earlier run: recreating it"
            $o = $dp.Part.Offset; $s = $dp.Part.Size
            Remove-Partition -DiskNumber $dp.Disk -PartitionNumber $num -Confirm:$false
            $np = New-Partition -DiskNumber $dp.Disk -Offset $o -Size $s -GptType '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' -DriveLetter $dp.Part.DriveLetter
            $np | Format-Volume -FileSystem NTFS -NewFileSystemLabel Data -Confirm:$false | Out-Null
            if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
            foreach ($i in 1..4) { [IO.File]::WriteAllBytes("$q\data$i.bin", [PreosData]::Make($i, 32MB)) }
            $dp = DataPart
            $num = $dp.Part.PartitionNumber
        }
        $was = Hashes $q
        Say "encrypting $q (disk $($dp.Disk) part #$num)"
        $kp = Enable-BitLocker -MountPoint $q -EncryptionMethod XtsAes128 -UsedSpaceOnly -RecoveryPasswordProtector -WarningAction SilentlyContinue
        $key = ($kp.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' | Select-Object -First 1).RecoveryPassword
        if (-not $key) { Fail 'no recovery password after Enable-BitLocker' }
        Set-Content "$dir\bde-key.txt" $key
        $t0 = Get-Date
        while ((Get-BitLockerVolume -MountPoint $q).VolumeStatus -ne 'FullyEncrypted') {
            if ((Get-Date) - $t0 -gt [timespan]::FromMinutes(30)) { Fail "$q not FullyEncrypted after 30 min" }
            Start-Sleep 10
        }
        Say "$q FullyEncrypted"
        $off = (DataPart).Part.Offset
        # online only: with --preos the move is allowed (bdemove)
        foreach ($a in @(@('--by', '+128M', '--apply', '--yes'), @('--by', '+128M'))) {
            $o = & $pm move $dp.Disk $num @a --allow-system-disk 2>&1
            $rc = $LASTEXITCODE
            Say ($o | Out-String -Width 160)
            if ($rc -eq 0) { Fail "move $a of an encrypted partition was not refused" }
            if ((Flat $o) -notmatch 'manage-bde -off') { Fail "move $a refused for another reason (exit $rc)" }
        }
        if ((DataPart).Part.Offset -ne $off) { Fail 'the refused move moved the partition' }
        if ((Status) -notmatch 'no PreOS queue') { Fail 'the refused move queued something' }
        Say 'PHASE bde-move-refused OK'
        $size = (DataPart).Part.Size
        Pm resize $dp.Disk $num --by -128M --apply --yes --allow-system-disk
        if ((DataPart).Part.Size -ne $size - 128MB) { Fail "encrypted shrink: size $((DataPart).Part.Size), expected $($size - 128MB)" }
        Pm resize $dp.Disk $num --by +128M --apply --yes --allow-system-disk
        if ((DataPart).Part.Size -ne $size) { Fail "encrypted extend: size $((DataPart).Part.Size), expected $size" }
        # BitLocker then encrypts the space the extend added
        $t0 = Get-Date
        while ((Get-BitLockerVolume -MountPoint $q).VolumeStatus -eq 'EncryptionInProgress') {
            if ((Get-Date) - $t0 -gt [timespan]::FromMinutes(30)) { Fail "$q still encrypting the extended space after 30 min" }
            Start-Sleep 5
        }
        $v = Get-BitLockerVolume -MountPoint $q
        if ($v.VolumeStatus -ne 'FullyEncrypted' -or $v.LockStatus -ne 'Unlocked') { Fail "after resize: $($v.VolumeStatus) / $($v.LockStatus)" }
        Say 'PHASE bde-resize OK'
        Lock-BitLocker -MountPoint $q -ForceDismount | Out-Null
        # PreOS moves an encrypted volume whole, but only a settled, unlocked one
        $o = & $pm move $dp.Disk $num --by -16M --preos --allow-system-disk 2>&1
        $rc = $LASTEXITCODE
        Say ($o | Out-String -Width 160)
        if ($rc -eq 0) { Fail 'the PreOS move of a locked volume was not refused' }
        if ((Flat $o) -notmatch 'manage-bde -unlock') { Fail "locked PreOS move refused for another reason (exit $rc)" }
        if ((Status) -notmatch 'no PreOS queue') { Fail 'the refused PreOS move queued something' }
        Say 'PHASE bde-locked-preos-refused OK'
        $o = & $pm resize $dp.Disk $num --by -128M --apply --yes --allow-system-disk 2>&1
        $rc = $LASTEXITCODE
        Say ($o | Out-String -Width 160)
        if ($rc -eq 0) { Fail 'resize of a locked volume was not refused' }
        if ((Flat $o) -notmatch 'manage-bde -unlock') { Fail "locked resize refused for another reason (exit $rc)" }
        if ((DataPart).Part.Size -ne $size) { Fail 'the refused resize changed the partition' }
        Unlock-BitLocker -MountPoint $q -RecoveryPassword $key | Out-Null
        Say 'PHASE bde-locked-refused OK'
        Disable-BitLocker -MountPoint $q | Out-Null
        $t0 = Get-Date
        while ((Get-BitLockerVolume -MountPoint $q).VolumeStatus -ne 'FullyDecrypted') {
            if ((Get-Date) - $t0 -gt [timespan]::FromMinutes(30)) { Fail "$q not FullyDecrypted after 30 min" }
            Start-Sleep 10
        }
        $a = ($was | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        $b = (Hashes $q | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        if ($a -ne $b) { Fail "files on $q changed across encrypt / resize / lock / decrypt" }
        $scan = Repair-Volume -DriveLetter $dp.Part.DriveLetter -Scan
        if ("$scan" -ne 'NoErrorsFound') { Fail "$q scan: $scan" }
        Say "$q decrypted, $($was.Count) files intact, $scan"
        Start-Sleep 30
        Set-Content -Encoding ascii "$dir\mode" 'bdemove-1'
        Say 'PHASE bde OK'
        Off
    }
    'bdemove-1' {
        # an encrypted Data partition moved by PreOS: refused online, queued with --preos;
        # the PreOS image runs without BitLocker's driver, so the raw copy goes through
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        $dp = DataPart
        $q = "$($dp.Part.DriveLetter):"
        if ("$((Get-BitLockerVolume -MountPoint $q).VolumeStatus)" -ne 'FullyDecrypted') { Fail "$q is not decrypted at the start" }
        $kp = Enable-BitLocker -MountPoint $q -EncryptionMethod XtsAes128 -UsedSpaceOnly -RecoveryPasswordProtector -WarningAction SilentlyContinue
        $key = ($kp.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' | Select-Object -First 1).RecoveryPassword
        if (-not $key) { Fail 'no recovery password after Enable-BitLocker' }
        Set-Content "$dir\bde-key.txt" $key
        Wait-Bde $q 'FullyEncrypted' 30
        Say "$q FullyEncrypted"
        Set-Content "$dir\moved-offset.txt" $dp.Part.Offset
        Hashes $q | Export-Csv -NoTypeInformation "$dir\hashes.csv"
        Refused 'online move of an encrypted partition' '--preos' move $dp.Disk $dp.Part.PartitionNumber --by +256M --apply --yes --allow-system-disk
        $o = Pm move $dp.Disk $dp.Part.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
        if ((Flat $o) -notmatch 'fvevol') { Fail 'the staged image did not report fvevol disabled' }
        if ((Status) -notmatch 'queued') { Fail 'not queued after move --preos' }
        Set-Content -Encoding ascii "$dir\mode" 'bdemove-2'
        Restart
    }
    'bdemove-2' {
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after the encrypted move: $st" }
        CheckUnstaged $st
        $dp = DataPart
        $q = "$($dp.Part.DriveLetter):"
        $v = Get-BitLockerVolume -MountPoint $q
        Say "after PreOS: $q $($v.VolumeStatus) / $($v.LockStatus)"
        if ($v.LockStatus -eq 'Locked') { Unlock-BitLocker -MountPoint $q -RecoveryPassword (Get-Content "$dir\bde-key.txt") | Out-Null }
        $v = Get-BitLockerVolume -MountPoint $q
        if ($v.VolumeStatus -ne 'FullyEncrypted' -or $v.LockStatus -ne 'Unlocked') { Fail "moved volume: $($v.VolumeStatus) / $($v.LockStatus)" }
        CheckMoved ([int64](Get-Content "$dir\moved-offset.txt")) 268435456 'encrypted Data after PreOS'
        $scan = Repair-Volume -DriveLetter $dp.Part.DriveLetter -Scan
        Say "Repair-Volume -Scan ${q}: $scan"
        if ("$scan" -ne 'NoErrorsFound') { Fail "$q scan: $scan" }
        # leave it decrypted for the next stage (and give fvevol time to commit)
        Disable-BitLocker -MountPoint $q | Out-Null
        Wait-Bde $q 'FullyDecrypted' 30
        Start-Sleep 30
        Set-Content -Encoding ascii "$dir\mode" 'bdec-1'
        Say 'PHASE bdemove OK'
        Off
    }
    'bdec-1' {
        # the running Windows' own C:, encrypted (password protector: the eval VM has no TPM)
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        New-Item -ItemType Directory -Force "$dir\cdata" | Out-Null
        if (-not ('PreosData' -as [type])) { Add-Type -Path "$dir\preos-data.cs" }
        foreach ($i in 101..104) { [IO.File]::WriteAllBytes("$dir\cdata\data$i.bin", [PreosData]::Make($i, 64MB)) }
        Hashes "$dir\cdata" | Export-Csv -NoTypeInformation "$dir\chashes.csv"
        $pol = 'HKLM:\SOFTWARE\Policies\Microsoft\FVE'
        New-Item $pol -Force | Out-Null
        Set-ItemProperty $pol UseAdvancedStartup -Value 1
        Set-ItemProperty $pol EnableBDEWithNoTPM -Value 1
        if ("$((Get-BitLockerVolume -MountPoint C:).VolumeStatus)" -eq 'FullyDecrypted') {
            Enable-BitLocker -MountPoint C: -EncryptionMethod XtsAes128 -UsedSpaceOnly -SkipHardwareTest `
                -PasswordProtector -Password (ConvertTo-SecureString 'preos-bde-test' -AsPlainText -Force) -WarningAction SilentlyContinue | Out-Null
            $kp = Add-BitLockerKeyProtector -MountPoint C: -RecoveryPasswordProtector -WarningAction SilentlyContinue
            Set-Content "$dir\c-key.txt" (($kp.KeyProtector | Where-Object KeyProtectorType -eq 'RecoveryPassword' | Select-Object -First 1).RecoveryPassword)
        }
        Wait-Bde 'C:' 'FullyEncrypted' 60
        Say "C: FullyEncrypted, protection $((Get-BitLockerVolume -MountPoint C:).ProtectionStatus)"
        $c = Get-Partition -DriveLetter C
        Say "shrinking the encrypted C: (disk $($c.DiskNumber) part #$($c.PartitionNumber)) by 512MiB"
        Pm resize $c.DiskNumber $c.PartitionNumber --by -512M --apply --yes --allow-system-disk
        $c = Get-Partition -DriveLetter C
        Set-Content "$dir\c-offset.txt" $c.Offset
        # protectors on: the boot after the move would stop at the password prompt
        if ("$((Get-BitLockerVolume -MountPoint C:).ProtectionStatus)" -eq 'On') {
            Refused 'C: move with protection on' 'manage-bde -protectors -disable' move $c.DiskNumber $c.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
        } else { Say 'C: protection is not on yet: the refusal is not exercised' }
        Suspend-BitLocker -MountPoint C: -RebootCount 2 | Out-Null
        Say "C: protection $((Get-BitLockerVolume -MountPoint C:).ProtectionStatus) (suspended for 2 restarts)"
        # #99: PreOS cannot read an encrypted C:'s hiberfil.sys, so with
        # hibernation on the reservation is refused until it is turned off
        if (Test-Path C:\hiberfil.sys) {
            Refused 'encrypted C: move with hibernation on' 'hibernate --off' move $c.DiskNumber $c.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
            if ((Status) -notmatch 'no PreOS queue') { Fail 'the refused move queued something' }
            Pm hibernate --off --apply --yes | Out-Null
            Set-Content "$dir\bdec-hiber.txt" 'on'
            Say 'PHASE bdec-hiber-refused OK'
        } else { Say 'hibernation is off: the encrypted-C: hibernation refusal is not exercised' }
        $o = Pm move $c.DiskNumber $c.PartitionNumber --by +256M --preos --apply --yes --allow-system-disk
        if ((Status) -notmatch 'queued') { Fail 'C: move not queued' }
        Set-Content -Encoding ascii "$dir\mode" 'bdec-2'
        Restart
    }
    'bdec-2' {
        # this boot is the main check: Windows came up from the moved, encrypted C:
        $st = Status
        if ($st -notmatch 'finished') { Fail "status not done after the C: move: $st" }
        CheckUnstaged $st
        $off = [int64](Get-Content "$dir\c-offset.txt")
        $c = Get-Partition -DriveLetter C
        if ($c.Offset -ne $off + 268435456) { Fail "C: is at $($c.Offset), expected $($off + 268435456)" }
        $v = Get-BitLockerVolume -MountPoint C:
        Say "C: $($v.VolumeStatus), protection $($v.ProtectionStatus)"
        if ($v.VolumeStatus -ne 'FullyEncrypted') { Fail "C: is $($v.VolumeStatus) after the move" }
        $a = (Hashes "$dir\cdata" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        $b = (Import-Csv "$dir\chashes.csv" | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
        if ($a -ne $b) { Fail 'files on C: changed' }
        Say "C: at $($c.Offset) (+268435456), files intact"
        $scan = Repair-Volume -DriveLetter C -Scan
        Say "Repair-Volume -Scan C: $scan"
        if ("$scan" -ne 'NoErrorsFound') { Fail "C: scan: $scan" }
        $re = (& reagentc.exe /info | Out-String)
        if ($re -notmatch 'Enabled') { Say $re; Fail 'WinRE not enabled after the C: move' }
        # extend back, encrypted; BitLocker then encrypts the added space
        Pm resize $c.DiskNumber $c.PartitionNumber --by +256M --apply --yes --allow-system-disk
        Wait-Bde 'C:' 'FullyEncrypted' 30
        Say 'PHASE bdec-move OK'
        # restore the VM: decrypt C:, drop the no-TPM policy
        Disable-BitLocker -MountPoint C: | Out-Null
        Wait-Bde 'C:' 'FullyDecrypted' 90
        Remove-Item 'HKLM:\SOFTWARE\Policies\Microsoft\FVE' -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path "$dir\bdec-hiber.txt") {
            $null = & powercfg.exe /h on
            Remove-Item "$dir\bdec-hiber.txt"
            Say "hibernation back on: C:\hiberfil.sys $(Test-Path C:\hiberfil.sys)"
        }
        Start-Sleep 30
        Set-Content -Encoding ascii "$dir\mode" 'diag-1'
        Say 'PHASE bdec OK'
        Off
    }
    'diag-1' {
        # with a queue on the ESP, so the bundle carries the PreOS files too
        $dp = DataPart
        Pm move $dp.Disk $dp.Part.PartitionNumber --by +128M --preos --apply --yes --allow-system-disk
        if ((Status) -notmatch 'queued') { Fail "not queued" }
        $zip = "$dir\diag.zip"; $out = "$dir\diag"
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $zip, $out, "$dir\diag2.zip"
        $o = & $pm diag --out $zip 2>&1
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $zip)) { Show $o; Fail "diag failed (exit $LASTEXITCODE)" }
        Show $o
        Expand-Archive -Path $zip -DestinationPath $out
        $files = @(Get-ChildItem -Recurse -File $out | ForEach-Object { $_.FullName.Substring($out.Length + 1) })
        Say "bundle: $($files -join ', ')"
        $want = 'manifest.txt', 'system.txt', 'disks.txt', 'disks.json', 'list-0.txt', 'preos-status.txt',
            'bcdedit-enum-all.txt', 'reagentc-info.txt', 'manage-bde-status.txt', 'partitions.txt', 'volumes.txt',
            'logs\partmove.log'
        foreach ($w in $want) { if ($files -notcontains $w) { Fail "bundle lacks $w" } }
        if (-not ($files -like 'preos-queue\*')) { Fail 'bundle lacks the PreOS queue files' }
        $man = Get-Content -Raw "$out\manifest.txt"
        if ($man -match 'not collected') { Fail "files not collected:`n$man" }
        if ((Get-Content -Raw "$out\preos-status.txt") -notmatch 'queued') { Fail 'preos-status.txt does not show the queue' }
        if ((Get-Content -Raw "$out\system.txt") -notmatch 'elevated: True') { Fail 'system.txt: not elevated?' }
        # what must not leave the machine
        $serials = @(Get-PhysicalDisk | ForEach-Object { "$($_.SerialNumber)".Trim() } | Where-Object { $_.Length -ge 3 })
        $secrets = $serials + @($env:COMPUTERNAME)
        foreach ($s in $secrets) {
            $hit = Get-ChildItem -Recurse -File $out | Select-String -SimpleMatch -List $s
            if ($hit) { Fail "secret '$s' left in $($hit.Path -join ', ')" }
        }
        if (-not (Select-String -Quiet -SimpleMatch '<serial' "$out\disks.txt")) { Fail 'disks.txt: serial not replaced' }
        Say "no serial ($($serials -join ', ')) or computer name in the bundle"
        # --json: one diag event naming the zip
        $j = & $pm diag --out "$dir\diag2.zip" --json 2>&1
        $ev = $j | ForEach-Object { try { $_ | ConvertFrom-Json } catch { } } | Where-Object { $_.event -eq 'diag' }
        if (-not $ev -or -not (Test-Path "$dir\diag2.zip") -or $ev.files.Count -lt $want.Count) { Show $j; Fail 'diag --json: no diag event' }
        # an existing --out is refused, nothing overwritten
        $len = (Get-Item $zip).Length
        $null = & $pm diag --out $zip 2>&1
        if ($LASTEXITCODE -eq 0 -or (Get-Item $zip).Length -ne $len) { Fail 'diag overwrote an existing --out' }
        Pm preos --cancel
        if ((Status) -notmatch 'no PreOS queue') { Fail 'still queued after --cancel' }
        Set-Content -Encoding ascii "$dir\mode" 'hiber-1'
        Say 'PHASE diag OK'
        Off
    }
    'hiber-1' {
        # #99: PreOS must not write under a hibernated Windows. First with fake
        # images, so the refusal is certain to be reached: the reserving Windows'
        # C:\hiberfil.sys (hibernation off, so the file is ours), then another
        # volume's. Every refused boot must leave the disk as it was
        if ((Status) -notmatch 'no PreOS queue') { Say 'clearing a leftover queue'; Pm preos --cancel }
        Remove-Item -Force -ErrorAction SilentlyContinue "$dir\claim-*"
        # a cut-short earlier run leaves its fake image on Data (no Windows lives there)
        $dl = (DataPart).Part.DriveLetter
        if (Test-Path "$($dl):\hiberfil.sys") { Say "removing a leftover $($dl):\hiberfil.sys"; Remove-Item -Force "$($dl):\hiberfil.sys" }
        # ...and on C: (FakeHiber's 4 KiB file; a real one is far larger and powercfg owns it)
        $f = Get-Item -Force -ErrorAction SilentlyContinue C:\hiberfil.sys
        if ($f -and $f.Length -eq 4096) { Say 'removing a leftover fake C:\hiberfil.sys'; Remove-Item -Force C:\hiberfil.sys }
        Say (& powercfg.exe /a | Out-String)
        $had = Test-Path C:\hiberfil.sys
        $hb = (Get-ItemProperty $powerKey -Name HiberbootEnabled -ErrorAction SilentlyContinue).HiberbootEnabled
        Set-Content "$dir\hiber-state.txt" "$had $hb"
        Say "at the start: C:\hiberfil.sys $had, HiberbootEnabled $hb"
        if ($had) {
            Say "C:\hiberfil.sys header after a cold boot: $(HiberSig)"
            $null = & powercfg.exe /h off
            if (Test-Path C:\hiberfil.sys) { Fail 'powercfg /h off left C:\hiberfil.sys' }
        }
        FakeHiber 'C:'
        ReserveData
        Set-Content -Encoding ascii "$dir\mode" 'hiber-2'
        Restart
    }
    'hiber-2' {
        # PreOS found C:\hiberfil.sys holding an image: refused before its first write
        Remove-Item -Force -ErrorAction SilentlyContinue C:\hiberfil.sys
        CheckNotRun 'after the boot that found C:\hiberfil.sys'
        Say 'PHASE hiber-refused-system OK'
        $dp = DataPart
        # another volume's image is caught while re-arming, before any write...
        FakeHiber "$($dp.Part.DriveLetter):"
        $o = & $pm preos --rearm 2>&1
        $rc = $LASTEXITCODE
        Say ($o | Out-String -Width 160)
        if ($rc -eq 0) { Fail '--rearm with a hibernation image on another volume was not refused' }
        if ((Flat $o) -notmatch 'Hibernation on other volumes') { Fail "--rearm refused for another reason (exit $rc)" }
        if ((& bcdedit.exe /enum '{bootmgr}' | Out-String) -match 'bootsequence') { Fail 'the refused --rearm armed a boot' }
        Say 'PHASE hiber-rearm-other-refused OK'
        # ...and, made after the rearm, by PreOS at boot
        Remove-Item -Force "$($dp.Part.DriveLetter):\hiberfil.sys"
        Pm preos --rearm
        if ((Status) -notmatch 'next restart is armed') { Fail 'not armed after --rearm' }
        FakeHiber "$($dp.Part.DriveLetter):"
        SaveQueueFiles
        Set-Content -Encoding ascii "$dir\mode" 'hiber-3'
        Restart
    }
    'hiber-3' {
        # ... and another volume's image (another Windows, hibernated): refused too
        $dp = DataPart
        Remove-Item -Force "$($dp.Part.DriveLetter):\hiberfil.sys"
        CheckNotRun "after the boot that found $($dp.Part.DriveLetter):\hiberfil.sys"
        Say 'PHASE hiber-refused-other OK'
        Pm preos --rearm
        # then a BitLocker volume made after that rearm checked the disks: PreOS
        # cannot read it, windows.txt does not list it, so it refuses as well
        NewBdePart
        SaveQueueFiles
        Set-Content -Encoding ascii "$dir\mode" 'hiber-3b'
        Restart
    }
    'hiber-3b' {
        CheckNotRun 'after the boot that found an unchecked BitLocker partition'
        Say 'PHASE hiber-refused-unchecked OK'
        # locked (no auto-unlock without an encrypted C:), it cannot be checked:
        # --rearm checks again and refuses, arming nothing
        $x = "$(Get-Content "$dir\bdex-letter.txt")".Trim()
        if ((Get-BitLockerVolume -MountPoint $x).LockStatus -ne 'Locked') { Lock-BitLocker -MountPoint $x -ForceDismount | Out-Null }
        $o = & $pm preos --rearm 2>&1
        $rc = $LASTEXITCODE
        Say ($o | Out-String -Width 160)
        if ($rc -eq 0) { Fail '--rearm with a locked BitLocker partition was not refused' }
        if ((Flat $o) -notmatch 'manage-bde -unlock') { Fail "--rearm refused for another reason (exit $rc)" }
        if ((& bcdedit.exe /enum '{bootmgr}' | Out-String) -match 'bootsequence') { Fail 'the refused --rearm armed a boot' }
        Say 'PHASE hiber-rearm-locked-refused OK'
        # unlocked, --rearm checks it and lists it: the run goes ahead
        Unlock-BitLocker -MountPoint $x -RecoveryPassword "$(Get-Content "$dir\bdex-key.txt")".Trim() | Out-Null
        Pm preos --rearm
        Set-Content -Encoding ascii "$dir\mode" 'hiber-4'
        Restart
    }
    'hiber-4' {
        # no image anywhere: the same reservation runs once re-armed
        $st = Status
        if ($st -notmatch 'finished') { Fail "not finished with the images gone: $st" }
        CheckUnstaged $st
        CheckMoved ([int64](Get-Content "$dir\moved-offset.txt")) 268435456 'after the refusals and --rearm'
        $hl = HiberLine $st
        if ($hl -notmatch 'system Mounted') { Fail "PreOS did not find the reserving Windows' volume: $hl" }
        if ($hl -notmatch 'unchecked: none') { Fail "PreOS did not account for the checked BitLocker partition: $hl" }
        Say 'PHASE hiber-rearm OK'
        RemoveBdePart
        # then the real thing: fast startup on, a move reserved, and a shut down
        $null = & powercfg.exe /h on
        if (-not (Test-Path C:\hiberfil.sys)) {
            # the VM's firmware offers no S4 (powercfg /a above): nothing to
            # hibernate, so no fast-startup shut down to resume from here
            Say 'PHASE hiber-nos4: no C:\hiberfil.sys after powercfg /h on; the real shut down with fast startup is not exercised'
            RestoreHiber
            ReserveBlocked
        }
        Set-ItemProperty $powerKey HiberbootEnabled -Value 1 -Type DWord
        Say "C:\hiberfil.sys header with hibernation on: $(HiberSig)"
        ResumeHooks
        ReserveData
        Remove-Item -Force -ErrorAction SilentlyContinue "$dir\claim-*"
        Set-Content -Encoding ascii "$dir\mode" 'hiber-5'
        HybridOff
    }
    'hiber-5' {
        # the host powered the VM on after the shut down: bootmgr resumed the
        # hibernated Windows - or booted PreOS first, which had to refuse. Either
        # way nothing may have been written
        $bt = BootType
        Say "started by: $Event; boot type (Kernel-Boot 27): $bt"
        $armed = (& bcdedit.exe /enum '{bootmgr}' | Out-String) -match 'bootsequence'
        Say "PreOS boot still armed: $armed"
        Say "C:\hiberfil.sys header after the resume: $(HiberSig)"
        $st = Status
        if ($bt -notmatch '^0x1 ') { Fail "not a resume from fast startup ($bt): the shut down did not hibernate" }
        if ($st -match 'PreOS run log') { Fail 'PreOS wrote its run log under the hibernated Windows' }
        $was = "$(Get-Content -Raw "$dir\queue-files.txt")".Trim()
        $now = "$(QueueFiles)".Trim()
        if ($now -ne $was) { Fail "the queue folder changed under the hibernated Windows (was: $was) (now: $now)" }
        CheckMoved ([int64](Get-Content "$dir\moved-offset.txt")) 0 'after the resume'
        if ($armed) {
            if ($st -notmatch 'next restart is armed') { Fail 'armed, yet the status does not say so' }
            Say 'bootmgr resumed the hibernated Windows and left the PreOS boot armed'
        } else {
            if ($st -notmatch 'used without running it') { Fail "the boot was spent, yet the status does not say so" }
            Say 'the PreOS boot was spent without a run (PreOS refused, or bootmgr dropped it): --rearm'
            Pm preos --rearm
        }
        Say 'PHASE hiber-resume OK'
        Set-Content -Encoding ascii "$dir\mode" 'hiber-6'
        Restart
    }
    'hiber-6' {
        # a restart after the resume: the resumed Windows' hiberfil.sys must not
        # read as an image, or every later run would be refused
        $st = Status
        if ($st -notmatch 'finished') { Fail "not finished after a resume + restart (a resumed hiberfil.sys refused?): $st" }
        CheckUnstaged $st
        CheckMoved ([int64](Get-Content "$dir\moved-offset.txt")) 268435456 'after the resume and a restart'
        Say "PreOS: $(HiberLine $st)"
        Say 'PHASE hiber-resume-run OK'
        RestoreHiber
        ReserveBlocked
    }
    'hiber-7' {
        $st = Status
        if ($st -notmatch 'PreOS run failed') { Fail "the run with a partition in its way did not fail: $st" }
        if ((Flat $st) -notmatch 'changed after the queue was written') { Fail 'the run failed for another reason' }
        CheckMoved ([int64](Get-Content "$dir\moved-offset.txt")) 0 'after the refused run'
        $w = (Get-Content "$dir\block.txt") -split ' '
        $np = Get-Partition -DiskNumber (DataPart).Disk -PartitionNumber ([int]$w[0])
        if ($np.Offset -ne [int64]$w[1] -or $np.Size -ne [int64]$w[2]) { Fail "the partition in the way moved: $($np.Offset)/$($np.Size)" }
        if ("$(Get-Content "$($np.DriveLetter):\block.txt")" -notmatch '^made after the reservation') { Fail 'the partition in the way lost its file' }
        Pm preos --cancel
        if ((Status) -notmatch 'no PreOS queue') { Fail 'still queued after --cancel' }
        Remove-Partition -DiskNumber $np.DiskNumber -PartitionNumber $np.PartitionNumber -Confirm:$false
        Say 'PHASE hiber-overlap OK'
        Say 'PHASE hiber OK'
        Off
    }
    default { Fail "unknown mode $mode" }
}
