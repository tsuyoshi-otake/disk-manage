# Win11 side of the dualboot-test VM (dualboot-test.ps1). Runs as SYSTEM from scheduled
# tasks (dbtest-onstart / dbtest-onlogon), steered by C:\ssdtest\mode.txt, with step.txt
# for chained multi-boot runs. Everything goes to C:\ssdtest\guest.log and COM1, which
# VMware writes to a file on the host. Windows PowerShell 5.1.
#
# modes:
#   oobe    first boot: record layout/BCD/WinRE/pagefile, hash the Win10 volume's test data
#           and boot-critical files, write d-part.json. Expects the pagefile on D:
#           (provisioned offline); fixes + reboots once if Windows ignored it.
#   bcdexp  step '' : move the pagefile to C: and reboot
#           step 'pf': shrink D: by expGB, slide it right with partmove, dump the BCD,
#           then bcdedit /bootsequence to Win10 (whose mode is expverify)
#           step 'after10': final Win11 boot: dump state, report BCDEXP DONE
param([string]$Event = 'startup')
$ErrorActionPreference = 'Continue'
$dir = 'C:\ssdtest'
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
function Off { Say 'powering off'; if ($com) { $com.Close() }; Start-Sleep 20; shutdown.exe /s /f /t 0; exit }
function Reboot { Say 'rebooting'; if ($com) { $com.Close() }; Start-Sleep 20; shutdown.exe /r /f /t 0; exit }
function Fail([string]$what, $detail) { Say "FAILED: $what"; if ($detail) { Show $detail }; Off }
function Layout($disk) {
    Get-Partition -DiskNumber $disk | Sort-Object Offset | ForEach-Object {
        [pscustomobject]@{ Num = $_.PartitionNumber; Letter = $_.DriveLetter; Offset = $_.Offset; Size = $_.Size; Type = $_.GptType; Guid = $_.Guid }
    }
}
function Dump-State([string]$name) {
    Show (Get-Disk | Format-Table Number, FriendlyName, PartitionStyle, IsBoot, BusType, Size, Guid -AutoSize)
    $lay = @(Layout 0)
    Show ($lay | Format-Table -AutoSize)
    $lay | ConvertTo-Json | Set-Content "$dir\$name.json"
    $b = bcdedit.exe /enum all /v | Out-String
    Set-Content "$dir\$name-bcd.txt" $b
    Show $b
    Show (reagentc.exe /info | Out-String)
}
function Ids { Get-Content "$dir\ids.json" -Raw | ConvertFrom-Json }
function Pagefiles {
    @(Get-CimInstance Win32_PageFileUsage -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name) $($_.AllocatedBaseSize)MB" })
}
function Set-Pagefile([string]$spec) {
    Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management' `
        -Name PagingFiles -Value ([string[]]@($spec)) -Type MultiString
}
# the Win10 volume, found by its partition GUID (letters are a view, not an identity)
function Win10Part($ids) {
    Get-Partition -DiskNumber 0 | Where-Object { "$($_.Guid)" -eq $ids.win10part } | Select-Object -First 1
}
# boot-critical Win10 binaries: moved partitions must deliver them byte-identical
$win10sys = @(
    'Windows\System32\ntoskrnl.exe', 'Windows\System32\hal.dll', 'Windows\System32\kernel32.dll',
    'Windows\System32\ntdll.dll', 'Windows\System32\winload.efi', 'Windows\System32\winload.exe',
    'Windows\System32\winresume.efi', 'Windows\System32\smss.exe', 'Windows\System32\wininit.exe',
    'Windows\System32\winlogon.exe', 'Windows\System32\csrss.exe', 'Windows\System32\services.exe',
    'Windows\System32\lsass.exe', 'Windows\System32\svchost.exe', 'Windows\System32\ci.dll',
    'Windows\System32\clfs.sys', 'Windows\System32\bootvid.dll', 'Windows\System32\drivers\ACPI.sys',
    'Windows\System32\drivers\disk.sys', 'Windows\System32\drivers\ntfs.sys',
    'Windows\System32\drivers\volmgr.sys', 'Windows\System32\drivers\partmgr.sys',
    'Windows\System32\drivers\storahci.sys', 'Windows\System32\drivers\msisadrv.sys',
    'Windows\System32\drivers\volsnap.sys', 'Windows\System32\drivers\Ntfs.sys'
)
function HashList([string]$root) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $files = @(Get-ChildItem "$root\data" -Recurse -File -Force -ErrorAction SilentlyContinue)
    $files += @(Get-ChildItem "$root\Windows\Boot" -Recurse -File -Force -ErrorAction SilentlyContinue)
    foreach ($r in $win10sys) { if (Test-Path "$root\$r") { $files += Get-Item "$root\$r" -Force } }
    $files | Sort-Object FullName -Unique | ForEach-Object {
        $f = [IO.File]::OpenRead($_.FullName)
        try { $h = [BitConverter]::ToString($sha.ComputeHash($f)) -replace '-' } finally { $f.Close() }
        [pscustomobject]@{ Path = $_.FullName.Substring(3); Hash = $h }
    }
}

$os = Get-CimInstance Win32_OperatingSystem
Say "=== dbtest11 event=$Event, $($os.Caption) $($os.Version), booted $($os.LastBootUpTime) ==="
if ($Event -eq 'register') {
    foreach ($t in 'onstart', 'onlogon') {
        $tr = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File $dir\guest11.ps1 -Event $t"
        Say (schtasks.exe /create /tn "dbtest-$t" /sc $t /ru SYSTEM /rl HIGHEST /f /tr $tr 2>&1 | Out-String)
    }
    exit
}
# one run per boot: the startup and logon tasks race, CreateNew lets exactly one through
$marker = "$dir\ran-$($os.LastBootUpTime.ToString('yyyyMMddHHmmss'))"
try { [IO.File]::Open($marker, 'CreateNew').Close() } catch { Say 'already running this boot'; exit }

$mode = (Get-Content "$dir\mode.txt" -Raw -ErrorAction SilentlyContinue)
if (-not $mode) { Say 'no mode.txt; nothing to do'; exit }
$mode = $mode.Trim()
$ids = Ids
Say "mode=$mode"

if ($mode -eq 'oobe') {
    Dump-State 'oobe11'
    $pf = @(Pagefiles)
    Say "pagefiles: $($pf -join '; ')"
    if (-not ($pf | Where-Object { $_ -like 'D:\*' })) {
        Say 'no pagefile on D: yet; setting D:\pagefile.sys 4096 4096 and rebooting once'
        Set-Pagefile 'D:\pagefile.sys 4096 4096'
        Reboot
    }
    $p = Win10Part $ids
    if (-not $p) { Fail 'the Win10 partition (by GUID) is not there' }
    Say ("Win10 partition #{0} letter {1} offset {2:N0} size {3:N2} GiB" -f $p.PartitionNumber, $p.DriveLetter, $p.Offset, ($p.Size / 1GB))
    @{ Guid = "$($p.Guid)"; Offset = [int64]$p.Offset; Size = [int64]$p.Size } | ConvertTo-Json | Set-Content "$dir\d-part.json"
    $hashes = @(HashList "$(($p.DriveLetter)):")
    $hashes | Export-Csv "$dir\hashes-d.csv" -NoTypeInformation
    try { Copy-Item -Force "$dir\d-part.json", "$dir\hashes-d.csv" "$(($p.DriveLetter)):\ssdtest\" } catch { Say "cannot mirror records onto the Win10 volume: $_" }
    Say "recorded $($hashes.Count) hashes of the Win10 volume"
    Say 'OOBE11 OK'
    Off
}

if ($mode -eq 'bcdexp') {
    $step = (Get-Content "$dir\step.txt" -Raw -ErrorAction SilentlyContinue)
    $step = if ($step) { $step.Trim() } else { '' }
    Say "step='$step'"
    if ($step -eq '') {
        # step 1: the pagefile pins D: (volume cannot be locked); move it to C:, reboot
        Say 'moving the pagefile to C: (system managed)'
        Set-Pagefile 'C:\pagefile.sys 0 0'
        Set-Content "$dir\step.txt" 'pf'
        Reboot
    }
    if ($step -eq 'pf') {
        $pf = @(Pagefiles)
        Say "pagefiles: $($pf -join '; ')"
        if ($pf | Where-Object { $_ -like 'D:\*' }) { Fail 'the pagefile is still on D:' }
        $p = Win10Part $ids
        if (-not $p) { Fail 'the Win10 partition (by GUID) is not there' }
        $orig = Get-Content "$dir\d-part.json" -Raw | ConvertFrom-Json
        $shift = [int64]$ids.expGB * 1GB
        $newSize = $orig.Size - $shift
        $moved = ([int64]$p.Offset -eq ($orig.Offset + $shift))
        if ($moved) {
            Say 'already moved (a rerun); skipping shrink + move'
        } else {
            if (-not $p.DriveLetter) { Fail 'the Win10 volume has no letter' }
            $letter = $p.DriveLetter
            if ([int64]$p.Size -ne $newSize) {
                $sup = Get-PartitionSupportedSize -DriveLetter $letter
                Say ("shrinking ${letter}: {0:N2} -> {1:N2} GiB (supported {2:N2}..{3:N2})" -f ($p.Size / 1GB), ($newSize / 1GB), ($sup.SizeMin / 1GB), ($sup.SizeMax / 1GB))
                if ($newSize -lt $sup.SizeMin) { Fail "cannot shrink ${letter}: by $([math]::Round($shift/1GB)) GiB (min $($sup.SizeMin))" }
                Resize-Partition -DriveLetter $letter -Size $newSize
                $p = Get-Partition -DiskNumber 0 -PartitionNumber $p.PartitionNumber
                Say "after shrink: offset $($p.Offset) size $($p.Size)"
            } else { Say 'already shrunk (a rerun)' }
            Dump-State 'bcdexp-shrunk'
            # what Win10 will check: same partition GUID, offset moved by exactly $shift
            $hashes = @(Import-Csv "$dir\hashes-d.csv" -ErrorAction SilentlyContinue)
            if (-not $hashes) { $hashes = @(HashList "${letter}:") }
            @{ Guid = $ids.win10part; OldOffset = [int64]$p.Offset; Shift = $shift; Hashes = $hashes } |
                ConvertTo-Json -Depth 4 -Compress | Set-Content "${letter}:\ssdtest\expect.json"
            $by = '+{0}G' -f ($shift / 1GB)
            if (Test-Path "$dir\pm-d.journal") {
                Say "partmove resume --journal pm-d.journal (an earlier move was cut short)"
                & "$dir\partmove.exe" resume --journal "$dir\pm-d.journal" --apply --yes --allow-system-disk 2>&1 | ForEach-Object { Say "$_" }
            } else {
                Say "partmove move 0 $($p.PartitionNumber) --by $by --apply --yes --allow-system-disk"
                & "$dir\partmove.exe" move 0 $p.PartitionNumber --by $by --journal "$dir\pm-d.journal" --apply --yes --allow-system-disk 2>&1 | ForEach-Object { Say "$_" }
            }
            if ($LASTEXITCODE -ne 0) { Fail "partmove exited $LASTEXITCODE" }
            Say 'BCDEXP MOVE OK'
            Dump-State 'bcdexp-moved'
        }
        Set-Content "$dir\step.txt" 'after10'
        Say "bootsequence -> win10 ($($ids.win10))"
        Show (bcdedit.exe /bootsequence $ids.win10 | Out-String)
        Reboot
    }
    if ($step -eq 'after10') {
        # Win10 reports onto its own volume (C:\ssdtest in its view). No report means
        # its boot died first — /bootsequence is one-shot, so issue it again.
        $p = Win10Part $ids
        $ran = if ($p -and $p.DriveLetter) { "$(($p.DriveLetter)):\ssdtest\win10-ran.txt" } else { $null }
        if ($ran -and (Test-Path $ran)) {
            $result = (Get-Content $ran -Raw).Trim()
            Dump-State 'bcdexp-final'
            Say "win10 reported: $result"
            Say 'BCDEXP DONE'
            Off
        }
        Say 'win10 never ran (its bring-up bugcheck is a dice roll); re-issuing bootsequence'
        Show (bcdedit.exe /bootsequence $ids.win10 | Out-String)
        Reboot
    }
    Say "unknown step '$step'"
    Off
}

Say "unknown mode '$mode'; nothing to do"
exit
