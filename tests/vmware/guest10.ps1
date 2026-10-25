# Win10 side of the dualboot-test VM (dualboot-test.ps1). Stands in for the user's Win7 on D:.
# Runs as SYSTEM from scheduled tasks (dbtest-onstart / dbtest-onlogon), steered by
# C:\ssdtest\mode.txt (this install's own C: — the partition that Win11 calls D:).
# Reports to C:\ssdtest\guest.log and COM1. Windows PowerShell 5.1.
#
# modes:
#   oobe      first boot: record layout/BCD/WinRE in this install's view
#   expverify after partmove slid this partition right: prove we booted from it anyway —
#             same partition GUID at the expected new offset, hashes unchanged, BCD intact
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

$os = Get-CimInstance Win32_OperatingSystem
Say "=== dbtest10 event=$Event, $($os.Caption) $($os.Version), booted $($os.LastBootUpTime) ==="
if ($Event -eq 'register') {
    foreach ($t in 'onstart', 'onlogon') {
        $tr = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File $dir\guest10.ps1 -Event $t"
        Say (schtasks.exe /create /tn "dbtest-$t" /sc $t /ru SYSTEM /rl HIGHEST /f /tr $tr 2>&1 | Out-String)
    }
    exit
}
$marker = "$dir\ran-$($os.LastBootUpTime.ToString('yyyyMMddHHmmss'))"
try { [IO.File]::Open($marker, 'CreateNew').Close() } catch { Say 'already running this boot'; exit }

$mode = (Get-Content "$dir\mode.txt" -Raw -ErrorAction SilentlyContinue)
if (-not $mode) { Say 'no mode.txt; nothing to do'; exit }
$mode = $mode.Trim()
Say "mode=$mode"

if ($mode -eq 'oobe') {
    Dump-State 'oobe10'
    Say ("system drive C: = partition #{0} at offset {1:N0}" -f (Get-Partition -DriveLetter C).PartitionNumber, (Get-Partition -DriveLetter C).Offset)
    Say 'OOBE10 OK'
    Off
}

if ($mode -eq 'expverify') {
    Dump-State 'expverify'
    $fail = @()
    $exp = Get-Content "$dir\expect.json" -Raw | ConvertFrom-Json
    $p = Get-Partition -DriveLetter C
    Say ("system partition: guid {0} offset {1:N0} size {2:N2} GiB" -f $p.Guid, $p.Offset, ($p.Size / 1GB))
    Say ("expect:          guid {0} offset {1:N0} (old {2:N0} + shift {3:N0})" -f $exp.Guid, ($exp.OldOffset + $exp.Shift), $exp.OldOffset, $exp.Shift)
    if ("$($p.Guid)" -ne "$($exp.Guid)") { $fail += "system partition GUID $($p.Guid) != $($exp.Guid)" }
    if ([int64]$p.Offset -ne [int64]$exp.OldOffset + [int64]$exp.Shift) { $fail += "system partition at $($p.Offset), expected $($exp.OldOffset + $exp.Shift)" }

    # file integrity: everything Win11 hashed on this volume before the move
    $sha = [Security.Cryptography.SHA256]::Create()
    $checked = 0
    foreach ($w in $exp.Hashes) {
        $path = "C:\$($w.Path)"
        if (-not (Test-Path $path)) { $fail += "missing after the move: $path"; continue }
        $f = [IO.File]::OpenRead($path)
        try { $h = [BitConverter]::ToString($sha.ComputeHash($f)) -replace '-' } finally { $f.Close() }
        if ($h -ne $w.Hash) { $fail += "hash differs after the move: $path" }
        $checked++
    }
    Say "$checked file hashes checked"
    if ($checked -eq 0) { $fail += 'expect.json carried no hashes' }
    # the BCD entry the firmware used: it points at this partition regardless of the move
    Show (bcdedit.exe /enum '{current}' /v | Out-String)
    foreach ($v in 'C', 'D') {
        $r = Repair-Volume -DriveLetter $v -Scan -ErrorAction SilentlyContinue
        Say "Repair-Volume ${v}: -Scan -> $r"
        if ("$r" -ne 'NoErrorsFound') { $fail += "volume ${v}: $r" }
    }
    # the Win11 side reads this marker to know the boot worked; it reboots us until it exists
    if ($fail) { $fail | ForEach-Object { Say "  - $_" }; Set-Content "$dir\win10-ran.txt" ('FAILED: ' + ($fail -join '; ')); Say 'WIN10 VERIFY FAILED' }
    else { Set-Content "$dir\win10-ran.txt" 'OK'; Say 'WIN10 VERIFY OK' }
    Off
}

Say "unknown mode '$mode'; nothing to do"
exit
