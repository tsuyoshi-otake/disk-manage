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
    [pscustomobject]@{ DiskGuid = $sys.Guid; Size = $sys.Size; WinRE = $winre; Layout = @(Layout $sys.Number) } |
        ConvertTo-Json -Depth 4 | Set-Content "$dir\before.json"
    Say "recorded $($hashes.Count) file hashes and the partition layout"

    $w = @(Writers)
    Say "VSS writers before the clone: $($w.Count), not Stable / No error: $(@($w | Where-Object { $_.State -ne 'Stable' -or $_.LastError -ne 'No error' }).Count)"

    & "$dir\ssdclone.exe" clone $sys.Number $blank[0].Number 2>&1 | ForEach-Object { Say "$_" }
    & "$dir\ssdclone.exe" clone $sys.Number $blank[0].Number --apply 2>&1 | ForEach-Object { Say "$_" }
    $rc = $LASTEXITCODE
    Remove-ItemProperty -Path $fns -Name ssdtest
    Update-HostStorageCache
    Show (Get-Disk -Number $blank[0].Number | Format-Table Number, PartitionStyle, IsOffline, OfflineReason, Guid -AutoSize)
    Show (Get-Partition -DiskNumber $blank[0].Number -ErrorAction SilentlyContinue | Format-Table PartitionNumber, Offset, Size, GptType -AutoSize)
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
$before = Get-Content "$dir\before.json" -Raw | ConvertFrom-Json
if ($disks.Count -ne 1) { $fail += "expected only the clone attached, found $($disks.Count) disks" }
if ($sys.Guid -ne $before.DiskGuid) { $fail += "boot disk GUID $($sys.Guid), source was $($before.DiskGuid)" }
$now = @(Layout $sys.Number)
Show ($now | Format-Table -AutoSize)
if ($now.Count -ne $before.Layout.Count) { $fail += "partition count $($now.Count), source had $($before.Layout.Count)" }
for ($i = 0; $i -lt [math]::Min($now.Count, $before.Layout.Count); $i++) {
    foreach ($k in 'Offset', 'Size', 'Type', 'Guid') {
        if ("$($now[$i].$k)" -ne "$($before.Layout[$i].$k)") { $fail += "partition $i ${k}: $($now[$i].$k) vs source $($before.Layout[$i].$k)" }
    }
}
$end = ($now | ForEach-Object { $_.Offset + $_.Size } | Measure-Object -Maximum).Maximum
Say ("disk {0:N1} GiB (source {1:N1} GiB), {2:N1} GiB unallocated after the last partition" -f ($sys.Size / 1GB), ($before.Size / 1GB), (($sys.Size - $end) / 1GB))

$want = @(Import-Csv "$dir\hashes.csv")
$got = @(Hashes "$dir\live.bin") + @(Hashes "$dir\nosnap")
if ($data) { $got += Hashes "$($data.DriveLetter):\" }
$diff = Compare-Object $want $got -Property Path, Hash
if ($diff) { Show $diff; $fail += "file hashes differ" } else { Say "$($got.Count) file hashes identical (incl. 64 MiB written just before the clone and a FilesNotToSnapshot file)" }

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
