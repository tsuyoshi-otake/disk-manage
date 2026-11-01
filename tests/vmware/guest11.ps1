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
#   pfgui   (issue #24) pagefile -> D:, CLI refusal carries pagefile_off, then cdp-pf.ps1
#           clicks the GUI remedy + restart; after it the check passes, PFGUI DONE
#   diaggui (issue #62) cdp-diag.ps1 clicks the logs screen's make-diag button and checks the zip, DIAGGUI DONE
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
try { [IO.File]::Open($marker, 'CreateNew').Close() } catch { Say 'already running this boot'; if ($com) { $com.Close() }; exit }
# the losing task may have held COM1 when this one tried; wait for it to let go
for ($i = 0; -not $com -and $i -lt 30; $i++) {
    Start-Sleep 1
    try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }
}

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
    # 'after10'/'done' belong to the shared tail below
    if ($step -notin 'after10', 'done') { Say "unknown step '$step'" ; Off }
}

if ($mode -eq 'alloc') {
    $step = (Get-Content "$dir\step.txt" -Raw -ErrorAction SilentlyContinue)
    $step = if ($step) { $step.Trim() } else { '' }
    Say "step='$step'"
    if ($step -eq '') {
        # the pagefile is on C: after bcdexp; put it back on D: so the dry run
        # must refuse (that refusal is part of what this stage proves)
        Say 'putting the pagefile back on D: to demonstrate the refusal'
        Set-Pagefile 'D:\pagefile.sys 4096 4096'
        Set-Content "$dir\step.txt" 'pf-on-d'
        Reboot
    }
    if ($step -eq 'pf-on-d') {
        $pf = @(Pagefiles)
        Say "pagefiles: $($pf -join '; ')"
        if (-not ($pf | Where-Object { $_ -like 'D:\*' })) { Fail 'the pagefile did not land on D:' }
        Remove-Item -ErrorAction SilentlyContinue "$dir\alloc.json"
        Say 'dry run: partmove allocate 0 --from 5 --to 3 --size 30G --json (must refuse)'
        $out = & "$dir\partmove.exe" allocate 0 --from 5 --to 3 --size 30G --journal "$dir\alloc.json" --json --allow-system-disk 2>&1 | Out-String
        $out -split "`r?`n" | Where-Object { $_.Trim() } | ForEach-Object { Say "$_" }
        Say "dry-run exit code: $LASTEXITCODE"
        if ($LASTEXITCODE -eq 0) { Fail 'allocate accepted a donor whose volume holds the pagefile' }
        if ($out -notmatch 'pagefile') { Fail "the refusal did not name the pagefile: $out" }
        Say 'ALLOC REFUSAL OK'
        Say 'moving the pagefile to C: (system managed)'
        Set-Pagefile 'C:\pagefile.sys 0 0'
        Set-Content "$dir\step.txt" 'run'
        Reboot
    }
    if ($step -eq 'run') {
        $pf = @(Pagefiles)
        Say "pagefiles: $($pf -join '; ')"
        if ($pf | Where-Object { $_ -like 'D:\*' }) { Fail 'the pagefile is still on D:' }
        if (Test-Path "$dir\alloc.json") {
            Say 'alloc journal exists — resuming the composite (partmove resume --apply --yes --json --allow-system-disk)'
            $out = & "$dir\partmove.exe" resume --journal "$dir\alloc.json" --apply --yes --json --allow-system-disk 2>&1 | Out-String
        } else {
            Say 'partmove allocate 0 --from 5 --to 3 --size 30G --apply --yes --json --allow-system-disk'
            $out = & "$dir\partmove.exe" allocate 0 --from 5 --to 3 --size 30G --journal "$dir\alloc.json" --apply --yes --json --allow-system-disk 2>&1 | Out-String
        }
        $out -split "`r?`n" | Where-Object { $_.Trim() } | ForEach-Object { Say "$_" }
        Say "exit code: $LASTEXITCODE"
        if ($LASTEXITCODE -ne 0) { Fail "allocate exited $LASTEXITCODE" }
        Say 'ALLOC RUN OK'
        Dump-State 'alloc-after'
        Set-Content "$dir\step.txt" 'verify'
        Reboot
    }
    # 'verify'/'after10'/'done' belong to the shared tail below
    if ($step -notin 'verify', 'after10', 'done') { Say "unknown alloc step '$step'" ; Off }
}

if ($mode -eq 'guirun') {
    $step = (Get-Content "$dir\step.txt" -Raw -ErrorAction SilentlyContinue)
    $step = if ($step) { $step.Trim() } else { '' }
    Say "step='$step'"
    if ($step -eq '') {
        # launch the real GUI in tester's interactive session (elevated via the
        # task, so no UAC prompt) and the CDP driver as SYSTEM
        Say 'scheduling the GUI task (tester, interactive, highest) and the CDP driver (SYSTEM)'
        # /sc once + manual /run for both: onlogon only fires on a *future*
        # logon, and whether autologon lands before or after the task exists is
        # a race — the first GUI launch was silently skipped half the time
        Say (schtasks.exe /create /tn dbt-gui /ru tester /rp 'dualboot-test' /rl highest /it /sc once /st 00:00 /sd 01/01/2030 `
            /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\gui-launch.ps1" /f 2>&1 | Out-String)
        Say (schtasks.exe /create /tn dbt-cdp /ru SYSTEM /rl highest /sc once /st 00:00 /sd 01/01/2030 `
            /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\cdp-gui.ps1" /f 2>&1 | Out-String)
        Say (schtasks.exe /run /tn dbt-gui 2>&1 | Out-String)
        Say (schtasks.exe /run /tn dbt-cdp 2>&1 | Out-String)
        Set-Content "$dir\step.txt" 'wait'
        Say 'GUI + CDP driver launched; the driver reports over COM1 and powers off when done'
        exit   # keep the VM up: the driver owns the clock now
    }
    if ($step -eq 'wait') {
        if (Test-Path "$dir\gui-done.txt") {
            $result = (Get-Content "$dir\gui-done.txt" -Raw).Trim()
            Say "gui driver reported: $result"
            if ($result -like 'OK*') { Set-Content "$dir\step.txt" 'verify'; Reboot }
            Fail "the GUI run did not complete: $result"
        }
        # we were restarted mid-run: prod the GUI + driver back to life; the
        # driver detects the leftover journal and uses the resume screen
        if (-not (Get-Process disk-manage-gui -ErrorAction SilentlyContinue)) { schtasks.exe /run /tn dbt-gui 2>&1 | Out-Null }
        schtasks.exe /run /tn dbt-cdp 2>&1 | Out-Null
        Say 'gui-done.txt not there yet; re-prodded the tasks, keep waiting'
        exit
    }
    # 'verify'/'after10'/'done' belong to the shared tail below
    if ($step -notin 'verify', 'after10', 'done') { Say "unknown guirun step '$step'" ; Off }
}

if ($mode -eq 'pfgui') {
    # issue #24: the GUI must explain the pagefile refusal and fix it itself
    # (partmove pagefile --off D: --apply via the button, then restart via the button)
    $step = (Get-Content "$dir\step.txt" -Raw -ErrorAction SilentlyContinue)
    $step = if ($step) { $step.Trim() } else { '' }
    Say "step='$step'"
    function DryRun {
        Remove-Item -ErrorAction SilentlyContinue "$dir\pf-dry.json"
        $out = & "$dir\partmove.exe" allocate 0 --from 5 --to 3 --size 1G --journal "$dir\pf-dry.json" --json --allow-system-disk 2>&1 | Out-String
        $out -split "`r?`n" | Where-Object { $_.Trim() } | ForEach-Object { Say "$_" }
        Say "dry-run exit code: $LASTEXITCODE"
        $out
    }
    function PfDoc {
        $out = & "$dir\partmove.exe" pagefile --json 2>&1 | Out-String
        Say "partmove pagefile --json: $out (exit $LASTEXITCODE)"
        if ($LASTEXITCODE -ne 0) { Fail 'partmove pagefile --json failed' }
        $out | ConvertFrom-Json
    }
    function Launch([string]$phase) {
        Set-Content "$dir\pf-phase.txt" $phase
        Remove-Item -ErrorAction SilentlyContinue "$dir\pf-$phase.txt"
        Say (schtasks.exe /create /tn dbt-gui /ru tester /rp 'dualboot-test' /rl highest /it /sc once /st 00:00 /sd 01/01/2030 `
            /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\gui-launch.ps1" /f 2>&1 | Out-String)
        Say (schtasks.exe /create /tn dbt-cdp /ru SYSTEM /rl highest /sc once /st 00:00 /sd 01/01/2030 `
            /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\cdp-pf.ps1" /f 2>&1 | Out-String)
        Say (schtasks.exe /run /tn dbt-gui 2>&1 | Out-String)
        Say (schtasks.exe /run /tn dbt-cdp 2>&1 | Out-String)
        Say "GUI + cdp-pf ($phase) launched; the driver reports over COM1"
    }
    if ($step -eq '') {
        Say 'putting the pagefile on D: (like the user''s machine)'
        Set-Pagefile 'D:\pagefile.sys 4096 4096'
        Set-Content "$dir\step.txt" 'pf-on-d'
        Reboot
    }
    if ($step -eq 'pf-on-d') {
        $pf = @(Pagefiles)
        Say "pagefiles: $($pf -join '; ')"
        if (-not ($pf | Where-Object { $_ -like 'D:\*' })) { Fail 'the pagefile did not land on D:' }
        $doc = PfDoc
        if (-not (@($doc.configured) -match '^D:')) { Fail "partmove pagefile does not see D: configured" }
        $out = DryRun
        if ($LASTEXITCODE -eq 0) { Fail 'allocate accepted a donor whose volume holds the pagefile' }
        if ($out -notmatch '"kind":"pagefile_off"') { Fail 'the pagefile check carries no pagefile_off action' }
        Say 'PF REFUSAL OK'
        # C: too full for the moved pagefile: no remedy button, and --apply refuses
        $want = & "$dir\partmove.exe" pagefile --off D: --json 2>&1 | Out-String | ConvertFrom-Json
        Say "system_need $($want.system_need) system_free $($want.system_free)"
        if (-not ($want.system_need -gt 0)) { Fail 'partmove pagefile --off D: says C: needs no room' }
        $fill = [int64]$want.system_free - [int64]$want.system_need - 1GB
        $filler = "$dir\filler.bin"
        Remove-Item -ErrorAction SilentlyContinue $filler
        Say (fsutil.exe file createnew $filler $fill 2>&1 | Out-String)
        try {
            $out = DryRun
            if ($out -notmatch '"id":"pagefile","status":"fail"[^}]*"action":null') { Fail 'with C: full the pagefile check still offers the remedy' }
            $out = & "$dir\partmove.exe" pagefile --off D: --apply --yes 2>&1 | Out-String
            Say "pagefile --apply with C: full: exit $LASTEXITCODE"
            if ($LASTEXITCODE -eq 0) { Fail 'partmove pagefile --apply moved the pagefile onto a full C:' }
            $pf = @((Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management').PagingFiles)
            if (($pf -join '|') -ne 'D:\pagefile.sys 4096 4096') { Fail "PagingFiles changed although the move was refused: $($pf -join '; ')" }
        } finally { Remove-Item -Force -ErrorAction SilentlyContinue $filler }
        Say 'PF ROOM REFUSAL OK'
        Set-Content "$dir\step.txt" 'gui-fix'
        Launch 'fix'
        exit   # the driver clicks the remedy, then the GUI restarts Windows
    }
    if ($step -eq 'gui-fix') {
        $r = (Get-Content "$dir\pf-fix.txt" -Raw -ErrorAction SilentlyContinue)
        $r = if ($r) { $r.Trim() } else { '' }
        Say "pf-fix.txt: '$r'"
        if ($r -notlike 'OK*') { Fail "the GUI fix did not complete: $r" }
        $pf = @(Pagefiles)
        Say "pagefiles: $($pf -join '; ')"
        if ($pf | Where-Object { $_ -like 'D:\*' }) { Fail 'the pagefile is still on D: after the GUI restart' }
        $doc = PfDoc
        if ($doc.reboot_required) { Fail 'partmove pagefile still says a restart is required' }
        $out = DryRun
        if ($out -match '"id":"pagefile","status":"fail"') { Fail 'the pagefile check still fails after the restart' }
        if ($LASTEXITCODE -ne 0) { Fail "the 1G dry run still refuses (exit $LASTEXITCODE)" }
        Say 'PF FIXED OK'
        Set-Content "$dir\step.txt" 'gui-verify'
        Launch 'verify'
        exit   # the driver reports PFGUI DONE and powers off
    }
    if ($step -eq 'gui-verify') {
        if (Test-Path "$dir\pf-verify.txt") { Fail "the verify driver ended: $((Get-Content "$dir\pf-verify.txt" -Raw).Trim())" }
        Launch 'verify'
        exit
    }
    Say "unknown pfgui step '$step'"; Off
}

if ($mode -eq 'diaggui') {
    # issue #62: the logs screen's make-diag button; cdp-diag.ps1 clicks it, checks the
    # zip, reports DIAGGUI DONE and powers off
    if (Test-Path "$dir\diag-gui.txt") { Fail "the diag driver already ended: $((Get-Content "$dir\diag-gui.txt" -Raw).Trim())" }
    Say (schtasks.exe /create /tn dbt-gui /ru tester /rp 'dualboot-test' /rl highest /it /sc once /st 00:00 /sd 01/01/2030 `
        /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\gui-launch.ps1" /f 2>&1 | Out-String)
    Say (schtasks.exe /create /tn dbt-cdp /ru SYSTEM /rl highest /sc once /st 00:00 /sd 01/01/2030 `
        /tr "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ssdtest\cdp-diag.ps1" /f 2>&1 | Out-String)
    Say (schtasks.exe /run /tn dbt-gui 2>&1 | Out-String)
    Say (schtasks.exe /run /tn dbt-cdp 2>&1 | Out-String)
    Say 'GUI + cdp-diag launched; the driver reports over COM1'
    exit
}

if ($mode -eq 'winre') {
    # the user's host: WinRE staged by reagentc itself, so /disable takes the image
    # off the recovery partition into System32\Recovery. v0.3.2 then failed its
    # /setreimage on the partition; the fixed partmove must resume from there.
    $step = (Get-Content "$dir\step.txt" -Raw -ErrorAction SilentlyContinue)
    $step = if ($step) { $step.Trim() } else { '' }
    Say "step='$step'"
    $local = "$env:SystemRoot\System32\Recovery\Winre.wim"
    function Info { $i = reagentc.exe /info | Out-String; Say $i; $i }
    if ($step -eq '') {
        Info | Out-Null
        # WinRE on #4, but with its image location in System32\Recovery as Windows
        # Setup leaves it, so the /disable inside allocate takes the image off #4.
        # (A plain /enable of a System32 image stages it on C: itself when C: has
        # room, so #4 is filled by hand and pinned with /setreimage first.)
        $p4 = Get-Partition -DiskNumber 0 -PartitionNumber 4
        Say (reagentc.exe /disable | Out-String)
        $p4 | Add-PartitionAccessPath -AccessPath 'R:\' -ErrorAction SilentlyContinue
        try {
            $onpart = 'R:\Recovery\WindowsRE\Winre.wim'
            Say "after /disable: local $(Test-Path $local), on #4 $(Test-Path $onpart)"
            if (-not (Test-Path $onpart)) {
                if (-not (Test-Path $local)) { Fail 'no Winre.wim anywhere' }
                New-Item -ItemType Directory -Force 'R:\Recovery\WindowsRE' | Out-Null
                Copy-Item -Force $local $onpart
            }
            Remove-Item -Force -ErrorAction SilentlyContinue $local
            Remove-Item -Recurse -Force -ErrorAction SilentlyContinue 'C:\Recovery\WindowsRE'
        } finally { $p4 | Remove-PartitionAccessPath -AccessPath 'R:\' -ErrorAction SilentlyContinue }
        Say (reagentc.exe /setreimage /path '\\?\GLOBALROOT\device\harddisk0\partition4\Recovery\WindowsRE' /target "$env:SystemRoot" | Out-String)
        Say (reagentc.exe /enable | Out-String)
        $i = Info
        if ($i -notmatch 'harddisk0\\partition4') { Fail 'setup: WinRE did not land on partition 4' }
        @{ CSize = [int64](Get-Partition -DriveLetter C).Size } | ConvertTo-Json | Set-Content "$dir\winre-c.json"
        Remove-Item -ErrorAction SilentlyContinue "$dir\winre.json", "$dir\pm032.out", "$dir\pm032.err"
        Say 'v0.3.2: partmove allocate 0 --from 5 --to 3 --size 128M --apply (must fail at the WinRE re-enable)'
        $pm = Start-Process -PassThru -NoNewWindow -FilePath "$dir\pm032.exe" `
            -ArgumentList 'allocate', '0', '--from', '5', '--to', '3', '--size', '128M', '--journal', "`"$dir\winre.json`"", '--apply', '--yes', '--allow-system-disk' `
            -RedirectStandardOutput "$dir\pm032.out" -RedirectStandardError "$dir\pm032.err"
        # A reagentc-staged WinRE (Setup install) leaves #4 empty on /disable, with the
        # image in System32\Recovery. reagentc keeps a /setreimage'd one on #4, so do
        # that move by hand while allocate copies #5 (step 3), before #4 moves.
        $done = 0
        while (-not $pm.HasExited -and $done -lt 1) {
            Start-Sleep 2
            $j = Get-Content "$dir\winre.json" -ErrorAction SilentlyContinue | Select-String '^done=(\d+)$' | Select-Object -Last 1
            if ($j) { $done = [int]$j.Matches[0].Groups[1].Value }
        }
        if ($done -ne 1 -and $done -ne 2) { Fail "allocate was not in step 2/3 when the image was to be moved (done=$done, exited $($pm.HasExited))" }
        $p4 = Get-Partition -DiskNumber 0 -PartitionNumber 4
        $p4 | Add-PartitionAccessPath -AccessPath 'R:\'
        try {
            if (-not (Test-Path $onpart)) { Fail '/disable took the image off #4 by itself' }
            Copy-Item -Force $onpart $local
            Remove-Item -Force $onpart
        } finally { $p4 | Remove-PartitionAccessPath -AccessPath 'R:\' }
        Say "image moved like a Setup install's /disable: local $(Test-Path $local); journal done=$done"
        $j = Get-Content "$dir\winre.json" | Select-String '^done=(\d+)$' | Select-Object -Last 1
        if ([int]$j.Matches[0].Groups[1].Value -ge 3) { Fail 'allocate reached the #4 move while the image was being moved' }
        $pm.WaitForExit()
        $code = $pm.ExitCode
        $out = (Get-Content -Raw "$dir\pm032.out") + (Get-Content -Raw "$dir\pm032.err")
        $out -split "`r?`n" | Where-Object { $_.Trim() -and $_ -notmatch '^copy +\d+%' } | ForEach-Object { Say "$_" }
        Say "v0.3.2 exit code: $code"
        if ($code -eq 0) { Fail 'v0.3.2 did not fail: the host failure is not reproduced' }
        if ($out -notmatch 'setreimage') { Fail 'v0.3.2 failed somewhere else than /setreimage' }
        if (-not (Select-String -Quiet -Path "$dir\winre.json" -Pattern '^done=4$')) { Fail "the journal is not at done=4: $(Get-Content "$dir\winre.json" -Raw)" }
        Say "after the failure: local image $(Test-Path $local)"
        Info | Out-Null
        Say 'WINRE REPRO OK'
        # kept for the redo below: the same journal, as if the resume had been cut
        # off after its WinRE step but before journaling it
        Copy-Item -Force "$dir\winre.json" "$dir\winre-redo.json"
        Say 'fixed: partmove resume --journal winre.json --apply --yes --allow-system-disk'
        $out = & "$dir\partmove.exe" resume --journal "$dir\winre.json" --apply --yes --allow-system-disk 2>&1 | Out-String
        $out -split "`r?`n" | Where-Object { $_.Trim() } | ForEach-Object { Say "$_" }
        Say "resume exit code: $LASTEXITCODE"
        if ($LASTEXITCODE -ne 0) { Fail "resume failed ($LASTEXITCODE)" }
        $i = Info
        if ($i -notmatch 'harddisk0\\partition4') { Fail 'WinRE is not back on partition 4' }
        if (Test-Path $local) { Fail 'the image is still in System32\Recovery' }
        $c0 = (Get-Content "$dir\winre-c.json" -Raw | ConvertFrom-Json).CSize
        $c1 = [int64](Get-Partition -DriveLetter C).Size
        Say "C: $c0 -> $c1"
        if ($c1 -ne $c0 + 128MB) { Fail 'C: did not grow by 128 MiB' }
        Say 'WINRE RESUME OK'
        # redo from done=4 (spec/Alloc.tla): WinRE is already enabled on #4 and C:
        # already extended, so both steps must accept their own result
        Say 'redo: partmove resume --journal winre-redo.json --apply --yes --allow-system-disk'
        $out = & "$dir\partmove.exe" resume --journal "$dir\winre-redo.json" --apply --yes --allow-system-disk 2>&1 | Out-String
        $out -split "`r?`n" | Where-Object { $_.Trim() } | ForEach-Object { Say "$_" }
        Say "redo exit code: $LASTEXITCODE"
        if ($LASTEXITCODE -ne 0) { Fail "the redo failed ($LASTEXITCODE)" }
        $i = Info
        if ($i -notmatch 'harddisk0\partition4') { Fail 'WinRE left partition 4 on the redo' }
        if ($i -notmatch 'Enabled') { Fail 'WinRE is not enabled after the redo' }
        if (Test-Path $local) { Fail 'the redo put an image back in System32\Recovery' }
        $c2 = [int64](Get-Partition -DriveLetter C).Size
        if ($c2 -ne $c1) { Fail "the redo changed C: ($c1 -> $c2)" }
        Say 'WINRE REDO OK'
        Set-Content "$dir\step.txt" 'boot'
        Reboot
    }
    if ($step -eq 'boot') {
        $i = Info
        if ($i -notmatch 'harddisk0\\partition4') { Fail 'WinRE is not on partition 4 after the reboot' }
        Dump-State 'winre-final'
        Set-Content "$dir\step.txt" 'done'
        Say 'WINRE DONE'
        Off
    }
    Say "unknown winre step '$step'"; Off
}

# steps shared by the alloc/guirun flows
$step = (Get-Content "$dir\step.txt" -Raw -ErrorAction SilentlyContinue)
$step = if ($step) { $step.Trim() } else { '' }
if ($step -eq 'verify') {
    $exp = Get-Content "$dir\alloc-expect.json" -Raw | ConvertFrom-Json
    $c = Get-Partition -DriveLetter C
    $p = Win10Part $ids
    $fail = @()
    if (-not $p) { Fail 'the Win10 partition (by GUID) is not there' }
    Say ("C: {0:N2} GiB (expect {1:N2}); win10 partition #{2} offset {3:N0} (expect {4:N0}) size {5:N2} GiB (expect {6:N2})" -f `
        ($c.Size / 1GB), ($exp.CSize / 1GB), $p.PartitionNumber, $p.Offset, $exp.DOffset, ($p.Size / 1GB), ($exp.DSize / 1GB))
    # offsets are partition-table exact; sizes go through Windows shrink/extend,
    # which may round by a few clusters — allow a chunk's worth of slack
    $tol = 16MB
    if ([math]::Abs([int64]$c.Size - [int64]$exp.CSize) -gt $tol) { $fail += "C: size $($c.Size) != $($exp.CSize)" }
    if ([int64]$p.Offset -ne [int64]$exp.DOffset) { $fail += "win10 partition offset $($p.Offset) != $($exp.DOffset)" }
    if ([math]::Abs([int64]$p.Size - [int64]$exp.DSize) -gt $tol) { $fail += "win10 partition size $($p.Size) != $($exp.DSize)" }
    $letter = $p.DriveLetter
    if (-not $letter) { $fail += 'the Win10 volume has no letter in this view' }
    # file integrity on the moved volume
    $hashes = @(Import-Csv "$dir\hashes-d.csv" -ErrorAction SilentlyContinue)
    if ($letter -and $hashes) {
        $sha = [Security.Cryptography.SHA256]::Create()
        $bad = 0; $checked = 0
        foreach ($w in $hashes) {
            $path = "${letter}:\$($w.Path)"
            if (-not (Test-Path $path)) { $bad++; Say "missing after the moves: $path"; continue }
            $f = [IO.File]::OpenRead($path)
            try { $h = [BitConverter]::ToString($sha.ComputeHash($f)) -replace '-' } finally { $f.Close() }
            if ($h -ne $w.Hash) { $bad++; Say "hash differs after the moves: $path" }
            $checked++
        }
        Say "$checked hashes checked, $bad bad"
        if ($bad) { $fail += "$bad hash mismatches on the moved volume" }
    }
    # WinRE: alloc disabled it to move partition 4, then had to re-enable + verify
    $re = reagentc.exe /info | Out-String
    Show $re
    if ($re -notmatch 'Enabled') { $fail += 'WinRE is not enabled after the recovery-partition move' }
    foreach ($v in @('C') + @($letter)) {
        $r = Repair-Volume -DriveLetter $v -Scan -ErrorAction SilentlyContinue
        Say "Repair-Volume ${v}: -Scan -> $r"
        if ("$r" -ne 'NoErrorsFound') { $fail += "volume ${v}: $r" }
    }
    $b = bcdedit.exe /enum $ids.win10 /v | Out-String
    if ($b -notmatch 'device\s+partition=') { $fail += 'the win10 BCD entry lost its device element' }
    # Win10's own verification of this state: same GUID+hashes, current offset
    if ($letter) {
        Remove-Item -ErrorAction SilentlyContinue "${letter}:\ssdtest\win10-ran.txt"
        @{ Guid = $ids.win10part; OldOffset = [int64]$p.Offset; Shift = 0; Hashes = $hashes } |
            ConvertTo-Json -Depth 4 -Compress | Set-Content "${letter}:\ssdtest\expect.json"
    }
    if ($fail) {
        $fail | ForEach-Object { Say "  - $_" }
        Say 'ALLOC VERIFY FAILED'
        Set-Content "$dir\step.txt" 'done'
        Off
    }
    Say 'ALLOC VERIFY OK'
    Set-Content "$dir\step.txt" 'after10'
    Say "bootsequence -> win10 ($($ids.win10))"
    Show (bcdedit.exe /bootsequence $ids.win10 | Out-String)
    Reboot
}
if ($step -eq 'done') { Say 'step done; powering off'; Off }
if ($step -eq 'after10') {
    $p = Win10Part $ids
    $ran = if ($p -and $p.DriveLetter) { "$(($p.DriveLetter)):\ssdtest\win10-ran.txt" } else { $null }
    if ($ran -and (Test-Path $ran)) {
        $result = (Get-Content $ran -Raw).Trim()
        Dump-State "$mode-final"
        Say "win10 reported: $result"
        if ($result -ne 'OK') { Fail "win10 did not verify cleanly: $result" }
        Say "$($mode.ToUpper()) DONE"
        Off
    }
    Say 'win10 never ran (its bring-up bugcheck is a dice roll); re-issuing bootsequence'
    Show (bcdedit.exe /bootsequence $ids.win10 | Out-String)
    Reboot
}

Say "unknown mode '$mode' / step '$step'; nothing to do"
exit
