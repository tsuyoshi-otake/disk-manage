# Scheduled backups (issue #85) inside the preos-test VM (Windows PowerShell
# 5.1), started by preos-guest.ps1 when C:\ssdtest\mode is sched-*. One boot
# does the whole flow; everything goes to C:\ssdtest\guest.log and COM1.
#
#   a. `schedule add` from C:\ssdtest\partmove.exe is refused (not installed)
#   b. exe copied to C:\Program Files\disk-manage -> add registers the task
#      and creates the destination SYSTEM/Administrators-only; task XML has
#      the SYSTEM principal + the run action, icacls shows the protected DACL
#      on schedules\; add refuses an existing folder users can change, a
#      junction, and a folder on the source partition
#   c. the task itself fires at the scheduled minute as SYSTEM -> last.txt ok,
#      a full image appears; the image's DACL is SYSTEM/Administrators only
#   d. change Data -> schtasks /Run -> an incremental on the full, not on a
#      newer valid image Users can write; `schedule list` shows the last run
#   e. change Data -> /Run -> a new full; the old chain is deleted, unrelated,
#      pattern-matching-but-broken and user-writable files remain
#   f. image-info --verify the retained image; restore --new onto a guest VHD;
#      hashes match Data at that point
#   f2. a prefix twin `data-x` (same source, same --dir): its run is a clean
#       full (no data-* candidate), and data's full+retention never touches it
#   g. Users write on schedules\, then on the destination -> /Run refused,
#      reason in last.txt; ACLs back
#   g3. a schedule whose --dir is on a VHD at V: records that volume and the
#       hash of the key add leaves there. A byte copy of that VHD (same volume
#       GUID) with the key replaced or missing is refused, and so is another
#       VHD at V: with a folder just like add's; nothing is written to either
#   h. a definition whose GUIDs resolve to nothing fails cleanly
#   i. remove deletes task + definition, leaves the images
# Along the way the dry runs of add/list/run/remove print their --json output
# as `JSON <tag> rc=N: ...` lines - the GUI's samples. Each dry run is checked
# to have changed nothing.
param([string]$Mode = 'sched-1')
$ErrorActionPreference = 'Continue'
$dir = 'C:\ssdtest'
$pm = "$dir\partmove.exe"                          # the uninstalled exe (step a)
$pmf = 'C:\Program Files\disk-manage\partmove.exe' # the installed one (step b+)
$sdir = 'C:\ProgramData\disk-manage\schedules'
$bdir = 'C:\pm-sched'
$name = 'data'
$task = "\disk-manage\backup-$name"
$dpf = Join-Path $env:TEMP 'sched-dp.txt'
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
function Run([string]$exe) {
    $o = & $exe @args 2>&1
    $rc = $LASTEXITCODE
    Say ($o | Out-String -Width 160)
    return @{ Out = $o; Rc = $rc }
}
function Pmf {
    $r = Run $pmf @args
    if ($r.Rc -ne 0) { Fail "partmove $args -> exit $($r.Rc)" }
    return $r.Out
}
function Flat($o) { (($o | ForEach-Object { "$_" }) -join ' ') -replace '\s+', ' ' }
function Refused([string]$exe, [string]$why, [string]$want, [string[]]$rest) {
    $r = Run $exe @rest
    if ($r.Rc -eq 0) { Fail "$why was not refused" }
    if ((Flat $r.Out) -notmatch [regex]::Escape($want)) { Fail "$why refused for another reason (exit $($r.Rc))" }
    Say "$why refused as expected"
}
# a dry run's --json output, one COM1 line per output line; returns it flat
# so the caller can check what it planned
function Sample([string]$tag, [string]$exe, [string[]]$rest) {
    $o = & $exe @rest --json 2>&1
    $rc = $LASTEXITCODE
    foreach ($l in @($o)) {
        $s = "$l".Trim()
        if ($s) { Say "JSON $tag rc=$($rc): $s" }
    }
    return (Flat $o)
}
function DataPart {
    $d = (Get-Disk | Select-Object -First 1).Number
    $c = @(Get-Partition -DiskNumber $d | Where-Object { $_.GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' -and $_.Size -lt 4GB })
    $p = @($c | Where-Object { ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystemLabel -eq 'Data' }) | Select-Object -First 1
    if (-not $p -and $c.Count -eq 1) { $p = $c[0] }
    if (-not $p) { Fail "no single Data partition found ($($c.Count) candidates)" }
    return @{ Disk = $d; Part = $p }
}
function Hashes([string]$root) {
    $sha = [Security.Cryptography.SHA256]::Create()
    Get-ChildItem $root -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\(System Volume Information|\$RECYCLE\.BIN)\\' } |
        Sort-Object FullName | ForEach-Object {
            $f = [IO.File]::OpenRead($_.FullName)
            try { $h = [BitConverter]::ToString($sha.ComputeHash($f)) -replace '-' } finally { $f.Close() }
            [pscustomobject]@{ Path = $_.FullName.Substring($root.Length); Hash = $h }
        }
}
function SameHashes($a, $b) {
    $x = ($a | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
    $y = ($b | ForEach-Object { "$($_.Path)=$($_.Hash)" }) -join "`n"
    return ($x -eq $y)
}
# last.txt as a hashtable of its k=v lines ($null until it exists)
function LastRec([string]$n) {
    if (-not $n) { $n = $name }
    $p = "$sdir\$n.last.txt"
    if (-not (Test-Path $p)) { return $null }
    $h = @{}
    foreach ($l in (Get-Content $p)) {
        $kv = $l -split '=', 2
        if ($kv.Count -eq 2) { $h[$kv[0]] = $kv[1] }
    }
    return $h
}
# wait until last.txt holds a record newer than $prev (another started=; with
# no $prev any record - the clean slate removed the old one), then it must
# have state=$state and, when given, backup=$kind. A fresh record in another
# state is a failure now, not after $min minutes of waiting on a finished run.
# (Not the file name: two error records in a row both name no file.)
function Wait-Last([string]$state, [string]$kind, $prev, [int]$min, [string]$n) {
    $t0 = Get-Date
    while ($true) {
        $h = LastRec $n
        if ($h -and (-not $prev -or $h.started -ne $prev.started)) {
            if ($h.state -ne $state) { Show $h; Fail "last.txt state=$($h.state), wanted $state" }
            if ($kind -and $h.backup -ne $kind) { Show $h; Fail "last.txt backup=$($h.backup), wanted $kind" }
            return $h
        }
        if ((Get-Date) - $t0 -gt [timespan]::FromMinutes($min)) {
            Show $h
            Fail "last.txt not $state/$kind after $min min"
        }
        Start-Sleep 10
    }
}
function Images() { @(Get-ChildItem "$bdir\*.pmimg" -ErrorAction SilentlyContinue) }
# the schedule's own images of one kind, newest first - the planted corrupt
# and forged files match the name pattern, so they must never be picked as
# "the" image
function Owned([string]$n, [string]$kind) {
    @(Images | Where-Object { $_.Name -like "$n-*-$kind.pmimg" -and $_.FullName -ne $corrupt -and $_.FullName -ne $forged -and $_.Name -ne "$n-corrupt.pmimg" } |
        Sort-Object LastWriteTime -Descending)
}
function New-Mark([string]$root, [string]$tag, [int]$mb) {
    $bytes = New-Object byte[] ($mb * 1MB)
    (New-Object Random ([convert]::ToInt32($tag))).NextBytes($bytes)
    [IO.File]::WriteAllBytes("$root\sched-mark-$tag.bin", $bytes)
}
# an expandable GPT VHD with one NTFS volume at $letter (little real space;
# room enough for the space check of a Data full)
function New-VolVhd([string]$file, [string]$letter, [string]$label) {
    Remove-Item -Force $file -ErrorAction SilentlyContinue
    Set-Content -Encoding ascii $dpf "create vdisk file=`"$file`" maximum=4096 type=expandable`nattach vdisk`nconvert gpt`ncreate partition primary`nformat fs=ntfs quick label=$label`nassign letter=$letter"
    $out = & diskpart.exe /s $dpf
    if ($LASTEXITCODE -ne 0) { Say ($out | Out-String); Fail "diskpart $file failed" }
    Start-Sleep 3
    if (-not (Test-Path "${letter}:\")) { Fail "$file did not mount at ${letter}:" }
}
function Detach-VolVhd([string]$file) {
    Set-Content -Encoding ascii $dpf "select vdisk file=`"$file`"`ndetach vdisk"
    $null = & diskpart.exe /s $dpf
    Start-Sleep 2
}
function Drop-VolVhd([string]$file) {
    Detach-VolVhd $file
    Remove-Item -Force $file -ErrorAction SilentlyContinue
}
# attach an existing VHD (the only one attached then); its volume normally
# gets its old letter back, else it is given $letter
function Attach-VolVhd([string]$file, [string]$letter) {
    Set-Content -Encoding ascii $dpf "select vdisk file=`"$file`"`nattach vdisk"
    $out = & diskpart.exe /s $dpf
    if ($LASTEXITCODE -ne 0) { Say ($out | Out-String); Fail "diskpart attach $file failed" }
    Start-Sleep 3
    if (-not (Test-Path "${letter}:\")) {
        $p = Get-Disk | Where-Object BusType -eq 'File Backed Virtual' | Get-Partition |
            Where-Object GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' | Select-Object -First 1
        if ($p) { $p | Set-Partition -NewDriveLetter $letter; Start-Sleep 2 }
    }
    if (-not (Test-Path "${letter}:\")) { Fail "$file did not mount at ${letter}:" }
}
function Sha256Hex([byte[]]$b) {
    $sha = [Security.Cryptography.SHA256]::Create()
    ([BitConverter]::ToString($sha.ComputeHash($b)) -replace '-').ToLower()
}
# \\?\Volume{..} without the trailing slash: what a definition records
function VolOf([string]$letter) { (Get-Volume -DriveLetter $letter).Path.TrimEnd('\') }

if ($Mode -ne 'sched-1') { Fail "unknown mode $Mode" }
Say "schedule-guest: $Mode"
Set-Location $dir
Show (Get-Partition | Sort-Object DiskNumber, Offset | Format-Table DiskNumber, PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize | Out-String)

# clean slate: a rerun may find last run's tasks, definitions and images
& schtasks.exe /Delete /TN $task /F 2>$null | Out-Null
& schtasks.exe /Delete /TN "\disk-manage\backup-$name-x" /F 2>$null | Out-Null
& schtasks.exe /Delete /TN "\disk-manage\backup-$name-vol" /F 2>$null | Out-Null
& net.exe user pmadmin /delete 2>$null | Out-Null
foreach ($n in 'data', 'data-x', 'data-vol', 'bad', 'broken') {
    foreach ($e in 'txt', 'last.txt', 'lock') { Remove-Item -Force "$sdir\$n.$e" -ErrorAction SilentlyContinue }
}
# junctions go first and by rmdir: PS 5.1's Remove-Item -Recurse on a junction
# can walk into its target
$link = 'C:\pm-link'
$open = 'C:\pm-open'
if (Test-Path $link) { & cmd.exe /c rmdir $link | Out-Null }
Remove-Item -Recurse -Force $bdir, $open -ErrorAction SilentlyContinue
# add creates the destination itself (SYSTEM/Administrators only); the files
# planted in it are written after step b
$corrupt = "$bdir\data-20200101-000000-full.pmimg"
$forged = "$bdir\$name-29991231-235959-full.pmimg"

$dp = DataPart
Say "Data = disk $($dp.Disk) partition #$($dp.Part.PartitionNumber) at $($dp.Part.DriveLetter):"
$srcdir = "$($dp.Part.DriveLetter):\pm-sched-src"
Remove-Item -Recurse -Force $srcdir -ErrorAction SilentlyContinue

# -- a: the uninstalled exe must be refused
Refused $pm 'add from C:\ssdtest' 'not under' `
    @('schedule', 'add', "$($dp.Disk)", "$($dp.Part.PartitionNumber)", '--dir', $bdir, '--every', 'daily', '--at', '03:30', '--name', $name, '--apply', '--yes')
if (Test-Path $bdir) { Fail "the refused add created $bdir" }
# its dry run: the plan the GUI shows, with the exe check failing
$j = Sample 'add-refused' $pm @('schedule', 'add', "$($dp.Disk)", "$($dp.Part.PartitionNumber)", '--dir', $bdir, '--every', 'weekly:mon,fri', '--at', '03:30', '--name', $name)
if ($j -notmatch '"schedule_plan"') { Fail 'the dry run of add from C:\ssdtest printed no plan' }
if (Test-Path $bdir) { Fail "the add dry run created $bdir" }

# -- b: the installed exe registers the definition and the SYSTEM task
New-Item -ItemType Directory -Force 'C:\Program Files\disk-manage' | Out-Null
Copy-Item -Force $pm 'C:\Program Files\disk-manage\partmove.exe'
# a run log left by an earlier *user-SID* admin (what an EnableLUA=0 host
# produces): add must normalize it to BUILTIN\Administrators, not refuse
& net.exe user pmadmin 'Pm@dm1n!9x' /add | Out-Null
& net.exe localgroup administrators pmadmin /add | Out-Null
$log = 'C:\ProgramData\disk-manage\logs\partmove.log'
New-Item -ItemType Directory -Force (Split-Path $log) | Out-Null
if (-not (Test-Path $log)) { Set-Content $log 'leftover run log' }
& icacls.exe $log /setowner pmadmin | Out-Null
$at = (Get-Date).AddMinutes(3).ToString('HH:mm')
$j = Sample 'add-plan' $pmf @('schedule', 'add', "$($dp.Disk)", "$($dp.Part.PartitionNumber)", '--dir', $bdir, '--every', 'daily', '--at', $at, '--full-every', '2', '--keep-chains', '1', '--name', $name)
if ($j -notmatch '"schedule_plan"') { Fail 'the dry run of add printed no plan' }
if ((Test-Path $bdir) -or (Test-Path "$sdir\$name.txt")) { Fail 'the add dry run created the destination or the definition' }
Say "adding schedule $name (daily at $at, full-every 2, keep-chains 1)"
Pmf schedule add "$($dp.Disk)" "$($dp.Part.PartitionNumber)" --dir $bdir --every daily --at $at --full-every 2 --keep-chains 1 --name $name --apply --yes | Out-Null
if (-not (Test-Path "$sdir\$name.txt")) { Fail "no definition at $sdir\$name.txt" }
# the destination add created: owner BA, SYSTEM + Administrators only
if (-not (Test-Path $bdir)) { Fail "add did not create $bdir" }
$ic = (& icacls.exe $bdir) -join "`n"
if ($ic -notmatch 'SYSTEM:\(OI\)\(CI\)\(F\)' -or $ic -notmatch 'Administrators:\(OI\)\(CI\)\(F\)' -or $ic -match 'Users|Everyone|Authenticated') {
    Say $ic; Fail "$bdir is not SYSTEM/Administrators-only"
}
if ((Get-Acl $bdir).Owner -ne 'BUILTIN\Administrators') { Fail "$bdir owned by $((Get-Acl $bdir).Owner)" }
Say "destination $bdir created SYSTEM/Administrators-only, owned by BUILTIN\Administrators"
# files that must survive every retention pass: a strict-named file that is
# not a valid image (never a candidate, never a base), an unrelated name, and
# one that matches data-*.pmimg but not the strict pattern
[IO.File]::WriteAllBytes($corrupt, (New-Object byte[] 4096))
Set-Content "$bdir\keepme.txt" 'not an image'
[IO.File]::WriteAllBytes("$bdir\$name-corrupt.pmimg", (New-Object byte[] 4096))
$xml = & schtasks.exe /Query /TN $task /XML
if (-not $xml) { Fail "task $task not registered" }
$x = "$xml"
foreach ($want in 'S-1-5-18', 'HighestAvailable', "schedule run $name --apply --yes", 'Program Files\disk-manage\partmove.exe', 'IgnoreNew') {
    if ($x -notmatch [regex]::Escape($want)) { Say $x; Fail "task XML lacks $want" }
}
# Task Scheduler drops the default ExecutionTimeLimit (PT72H) from /Query /XML
# - accept its absence, refuse any other limit
if ($x -match '<ExecutionTimeLimit>([^<]+)</ExecutionTimeLimit>' -and $Matches[1] -ne 'PT72H') {
    Say $x; Fail "task XML has an unexpected ExecutionTimeLimit $($Matches[1])"
}
Say 'task XML: SYSTEM principal, HighestAvailable, run action, settings ok'
$ic = (& icacls.exe $sdir) -join "`n"
if ($ic -notmatch 'SYSTEM:\(OI\)\(CI\)\(F\)' -or $ic -notmatch 'Administrators:\(OI\)\(CI\)\(F\)' -or $ic -match 'Users') {
    Say $ic; Fail 'schedules\ DACL is not the protected one'
}
Say 'schedules\ DACL: SYSTEM + Administrators full, nothing else'
# the user-SID-owned log was normalized, and the definition was born with BA
foreach ($p in $log, "$sdir\$name.txt") {
    $own = (Get-Acl $p).Owner
    if ($own -ne 'BUILTIN\Administrators') { Fail "$p owned by $own, not BUILTIN\Administrators" }
}
Say 'partmove.log + definition owned by BUILTIN\Administrators'
$null = Sample 'list-new' $pmf @('schedule', 'list')

# --dir on the source partition itself: the same refusal backup gives. A new
# folder, so the destination check alone decides - and add, refused, must not
# have created it
Refused $pmf 'add with --dir on the source' 'on the partition being backed up' `
    @('schedule', 'add', "$($dp.Disk)", "$($dp.Part.PartitionNumber)", '--dir', $srcdir, '--every', 'daily', '--at', '03:30', '--name', "$name-src", '--apply', '--yes')
if (Test-Path $srcdir) { Fail "the refused add created $srcdir" }
Say 'add onto the source partition refused'
# an existing folder users can change: add never re-DACLs one (its contents may
# be anyone's), and anyone who can rename it could swap a junction in
New-Item -ItemType Directory -Force $open | Out-Null
& icacls.exe $open /grant '*S-1-5-32-545:(OI)(CI)(M)' | Out-Null
Refused $pmf 'add into a folder Users can change' 'refusing to trust' `
    @('schedule', 'add', "$($dp.Disk)", "$($dp.Part.PartitionNumber)", '--dir', $open, '--every', 'daily', '--at', '03:30', '--name', "$name-open", '--apply', '--yes')
# a junction is never a destination, wherever it points
& cmd.exe /c mklink /J $link $bdir | Out-Null
if (-not (Test-Path $link)) { Fail "mklink /J $link failed" }
Refused $pmf 'add into a junction' 'not a plain folder' `
    @('schedule', 'add', "$($dp.Disk)", "$($dp.Part.PartitionNumber)", '--dir', $link, '--every', 'daily', '--at', '03:30', '--name', "$name-link", '--apply', '--yes')
& cmd.exe /c rmdir $link | Out-Null
Remove-Item -Recurse -Force $open
foreach ($n in "$name-src", "$name-open", "$name-link") {
    if (Test-Path "$sdir\$n.txt") { Fail "a refused add left $sdir\$n.txt" }
}
Say 'add refused a folder Users can change and a junction'

# -- c: the task itself fires as SYSTEM at the scheduled minute
Say "waiting for the scheduled run at $at (last.txt ok/full)"
$h = Wait-Last 'ok' 'full' $null 12
$full1 = Owned $name 'full' | Select-Object -First 1
if (-not $full1) { Fail 'the scheduled run left no full image' }
if ($h.backup -ne 'full' -or $h.file -ne $full1.Name) { Show $h; Fail "last.txt does not name $($full1.Name)" }
Say "scheduled task wrote $($full1.Name) ($($full1.Length) bytes) as SYSTEM"
# the scheduled image itself is locked down: SYSTEM + Administrators only
$ic = (& icacls.exe $full1.FullName) -join "`n"
if ($ic -notmatch 'SYSTEM:\(F\)' -or $ic -notmatch 'Administrators:\(F\)' -or $ic -match 'Users|Everyone|Authenticated') {
    Say $ic; Fail 'the scheduled image DACL is not SYSTEM/Administrators-only'
}
if ((Get-Acl $full1.FullName).Owner -ne 'BUILTIN\Administrators') {
    Fail "image owned by $((Get-Acl $full1.FullName).Owner), not BUILTIN\Administrators"
}
Say 'image DACL + owner: SYSTEM + Administrators full, BUILTIN\Administrators'

# -- d: change Data, manual /Run -> incremental on the full
New-Mark "$($dp.Part.DriveLetter):\" '1' 8
# a strict-named, newer, *valid* image of the same source that Users can write:
# had the run counted it, the incremental would chain onto it (it is the
# newest). Only files born with the scheduled descriptor are candidates.
Pmf backup "$($dp.Disk)" "$($dp.Part.PartitionNumber)" --to $forged --apply --yes | Out-Null
& icacls.exe $forged /grant '*S-1-5-32-545:(W)' | Out-Null
Say "planted $(Split-Path -Leaf $forged): newer, valid, Users-writable"
$j = Sample 'run-incr' $pmf @('schedule', 'run', $name)
if ($j -notmatch '"action"\s*:\s*"incr"' -or $j -notmatch [regex]::Escape($full1.Name)) { Fail "the dry run does not plan an incremental on $($full1.Name)" }
Say 'Data changed; schtasks /Run -> expecting an incremental on the scheduled full'
& schtasks.exe /Run /TN $task | Out-Null
$h = Wait-Last 'ok' 'incr' $h 8
$incr1 = Owned $name 'incr' | Select-Object -First 1
if (-not $incr1) { Fail 'no incremental image after /Run' }
$info = Pmf image-info $incr1.FullName
if ((Flat $info) -notmatch 'incremental' -or (Flat $info) -notmatch [regex]::Escape($full1.Name)) {
    Fail "image-info does not show $($incr1.Name) as an incremental on $($full1.Name)"
}
Say "incremental $($incr1.Name) on $($full1.Name) verified"
# schedule list surfaces the last-run record (the GUI's next PR reads it)
$lst = Flat (Pmf schedule list)
if ($lst -notmatch 'last:\s*ok' -or $lst -notmatch 'incr') { Say $lst; Fail 'schedule list does not show the last run' }
Say 'schedule list shows last: ok incr'
$null = Sample 'list-ok' $pmf @('schedule', 'list')
# full-every 2 is reached and keep-chains 1: the next run is a full that
# retires the first chain
$j = Sample 'run-full' $pmf @('schedule', 'run', $name)
if ($j -notmatch '"action"\s*:\s*"full"' -or $j -notmatch [regex]::Escape($full1.Name) -or $j -notmatch [regex]::Escape($incr1.Name)) {
    Fail 'the dry run does not plan a full that retires the first chain'
}

# -- e: change Data again, /Run -> a new full; the old chain retires
New-Mark "$($dp.Part.DriveLetter):\" '2' 8
$hash2 = Hashes "$($dp.Part.DriveLetter):"
Say 'Data changed again; /Run -> expecting a new full and the old chain deleted'
& schtasks.exe /Run /TN $task | Out-Null
$h = Wait-Last 'ok' 'full' $h 8
$now = Images
$full2 = Owned $name 'full' | Select-Object -First 1
if (-not $full2 -or $full2.Name -eq $full1.Name) { Fail 'no NEW full image after the second /Run' }
if ($now | Where-Object { $_.Name -eq $full1.Name -or $_.Name -eq $incr1.Name }) { Fail 'the retired chain was not deleted' }
if (-not (Test-Path "$bdir\keepme.txt")) { Fail 'unrelated file keepme.txt was deleted' }
if (-not (Test-Path "$bdir\$name-corrupt.pmimg")) { Fail 'pattern-matching corrupt file was deleted' }
if (-not (Test-Path $forged)) { Fail 'retention deleted the Users-writable image it must not own' }
Say "retention: $($full1.Name)+$($incr1.Name) deleted, $($full2.Name) kept, keepme.txt + corrupt + forged files intact"

# -- f: verify the retained image, restore it onto a guest VHD, hash-compare
Pmf image-info $full2.FullName --verify | Out-Null
Say 'image-info --verify ok'
$vhd = "$bdir\rest.vhd"
# an empty GPT disk: restore --new places and publishes the partition itself
Set-Content -Encoding ascii $dpf "create vdisk file=`"$vhd`" maximum=3072 type=fixed`nattach vdisk`nconvert gpt"
$out = & diskpart.exe /s $dpf
if ($LASTEXITCODE -ne 0) { Say ($out | Out-String); Fail 'diskpart vdisk failed' }
Start-Sleep 3
$rd = (Get-Disk | Where-Object BusType -eq 'File Backed Virtual' | Select-Object -First 1).Number
if (-not $rd) { Fail 'the restore VHD did not attach' }
Say "restoring $($full2.Name) to disk $rd --new"
Pmf restore $full2.FullName "$rd" --new --apply --yes | Out-Null
Start-Sleep 3
$rp = Get-Partition -DiskNumber $rd | Where-Object GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' | Select-Object -First 1
if (-not $rp) { Fail 'no restored partition on the VHD' }
if (-not $rp.DriveLetter) { $rp | Set-Partition -NewDriveLetter 'S'; $rp = Get-Partition -DiskNumber $rd -PartitionNumber $rp.PartitionNumber }
$rh = Hashes "$($rp.DriveLetter):"
if (-not (SameHashes $rh $hash2)) { Fail "restored files differ from Data at backup time" }
Say "restored S:\ == Data at backup time ($($rh.Count) files)"
Set-Content -Encoding ascii $dpf "select vdisk file=`"$vhd`"`ndetach vdisk"
$null = & diskpart.exe /s $dpf
# 3 GB the later fulls need on C:
Remove-Item -Force $vhd -ErrorAction SilentlyContinue

# -- f2: a prefix-twin definition never collides: `data-x` files must be
# invisible to `data`'s candidates and retention, and vice versa
$twin = "$name-x"
Say "adding prefix twin $twin (same source, same --dir)"
$atx = (Get-Date).AddHours(3).ToString('HH:mm') # its task must never fire mid-test
Pmf schedule add "$($dp.Disk)" "$($dp.Part.PartitionNumber)" --dir $bdir --every daily --at $atx --name $twin --apply --yes | Out-Null
# its own run must be a FULL - had it taken data-* as candidates it would have
# chained an incremental onto them
Pmf schedule run $twin --apply --yes | Out-Null
$hx = LastRec $twin
if (-not $hx -or $hx.state -ne 'ok' -or $hx.backup -ne 'full') { Show $hx; Fail 'the twin run was not a clean full' }
$dximg = Owned $twin 'full' | Select-Object -First 1
if (-not $dximg) { Fail 'no twin full image' }
if (Images | Where-Object Name -like "$twin-*-incr.pmimg") { Fail 'the twin chained onto data-* images' }
Say "twin wrote its own full $($dximg.Name) - no data-* candidate leaked in"
# now data's next two runs: an incremental, then a full whose retention retires
# its old chain - the twin's image must survive both
& schtasks.exe /Run /TN $task | Out-Null
$h = Wait-Last 'ok' 'incr' $h 8
& schtasks.exe /Run /TN $task | Out-Null
$h = Wait-Last 'ok' 'full' $h 8
if (-not (Test-Path $dximg.FullName)) { Fail 'retention deleted the prefix twin image' }
Say "retention left $($dximg.Name) alone - the strict name pattern works"
Pmf schedule remove $twin --apply --yes | Out-Null
if (& schtasks.exe /Query /TN "\disk-manage\backup-$twin" /XML 2>$null) { Fail 'the twin task survived remove' }
Say 'twin removed'

# -- g: a user-writable schedules\ must refuse (the task runs as SYSTEM)
Say 'granting Users write on schedules\ -> /Run must be refused'
& icacls.exe $sdir /grant '*S-1-5-32-545:(OI)(CI)(W)' | Out-Null
& schtasks.exe /Run /TN $task | Out-Null
$h = Wait-Last 'error' '' $h 8
if (-not $h.error -or ($h.error -notmatch 'write rights|owned by|refusing to trust')) {
    Show $h; Fail 'the refusal reason is not in last.txt'
}
Say "refused as expected: $($h.error)"
& icacls.exe $sdir /remove:g '*S-1-5-32-545' | Out-Null
$ic = (& icacls.exe $sdir) -join "`n"
if ($ic -match 'Users') { Say $ic; Fail 'Users write was not removed' }
Say 'schedules\ ACL restored'
# the destination too: a folder Users can change could have a junction
# swapped in, and the image would follow it to their volume
Say 'granting Users write on the destination -> /Run must be refused'
& icacls.exe $bdir /grant '*S-1-5-32-545:(OI)(CI)(W)' | Out-Null
& schtasks.exe /Run /TN $task | Out-Null
$h = Wait-Last 'error' '' $h 8
if (-not $h.error -or $h.error -notmatch 'refusing to trust' -or $h.error -notmatch [regex]::Escape($bdir)) {
    Show $h; Fail 'the destination refusal is not in last.txt'
}
Say "refused as expected: $($h.error)"
& icacls.exe $bdir /remove:g '*S-1-5-32-545' | Out-Null
$ic = (& icacls.exe $bdir) -join "`n"
if ($ic -match 'Users') { Say $ic; Fail 'Users write on the destination was not removed' }
Say 'destination ACL restored'
$null = Sample 'list-error' $pmf @('schedule', 'list')

# -- g3: the destination must still be the volume add vetted, carrying the
# key add left there. A user who can plug in a stick can give it the
# destination's letter while the real volume is away. A FAT stick has no ACLs
# to check, and an NTFS one can carry a folder exactly like add's. The volume
# GUID is no secret either: a byte copy of the volume comes up under the same
# one. Only the key, which SYSTEM/Administrators alone can read, tells them
# apart.
$vn = "$name-vol"
$va = "$dir\vol-a.vhd"
$vb = "$dir\vol-b.vhd"
$vc = "$dir\vol-c.vhd"
$vdir = 'V:\pm-vol'
$vkey = "$vdir\$vn.dest-key"
if (Test-Path 'V:\') { Fail 'V: is already taken in the guest' }
New-VolVhd $va 'V' 'VolA'
$vola = VolOf 'V'
$atv = (Get-Date).AddHours(3).ToString('HH:mm') # its task must never fire mid-test
Say "adding $vn with --dir $vdir on VHD A ($vola)"
Pmf schedule add "$($dp.Disk)" "$($dp.Part.PartitionNumber)" --dir $vdir --every daily --at $atv --name $vn --apply --yes | Out-Null
$defl = @(Get-Content "$sdir\$vn.txt")
$rec = @($defl | Where-Object { $_ -like 'dest_volume=*' }) -replace '^dest_volume=', ''
if ($rec.Count -ne 1 -or $rec[0] -ne $vola) { Fail "the definition records dest_volume=$rec, V: is $vola" }
$kh = @($defl | Where-Object { $_ -like 'dest_key=*' }) -replace '^dest_key=', ''
if ($kh.Count -ne 1 -or $kh[0] -cnotmatch '^[0-9a-f]{64}$') { Fail "the definition records dest_key=$kh" }
if (-not (Test-Path $vkey) -or (Get-Item $vkey).Length -ne 32) { Fail "add left no 32-byte key at $vkey" }
if ((Sha256Hex ([IO.File]::ReadAllBytes($vkey))) -ne $kh[0]) { Fail 'dest_key is not the SHA-256 of the key file' }
$ic = (& icacls.exe $vkey) -join "`n"
if ($ic -notmatch 'SYSTEM:\(F\)' -or $ic -notmatch 'Administrators:\(F\)' -or $ic -match 'Users|Everyone|Authenticated') {
    Say $ic; Fail 'the key file is not SYSTEM/Administrators-only'
}
Say "definition binds $vdir to $vola and to the key's hash; the key is SYSTEM/Administrators-only"
# the bound volume passes the run's own checks (a dry run writes nothing)
$o = Flat (Pmf schedule run $vn)
if ($o -notmatch [regex]::Escape("$vdir\$vn-")) { Say $o; Fail "the dry run onto $vdir did not plan an image there" }
Say 'dry run onto the bound volume plans its image there'
# a byte copy of the volume: same volume GUID, same folder and DACLs. Only the
# key, which the attacker cannot read, is replaced
Detach-VolVhd $va
Copy-Item -Force $va $vb
Attach-VolVhd $vb 'V'
$volb = VolOf 'V'
if ($volb -ne $vola) { Fail "the byte copy came up as $volb, not $vola" }
$fk = New-Object byte[] 32
(New-Object Random 99).NextBytes($fk)
[IO.File]::WriteAllBytes($vkey, $fk)
Say "byte copy of VHD A at V: (same volume $volb), key replaced"
$lv = LastRec $vn
Refused $pmf 'run onto a copy of the volume with another key' 'does not match' @('schedule', 'run', $vn, '--apply', '--yes')
$hv = LastRec $vn
if (-not $hv -or ($lv -and $hv.started -eq $lv.started) -or $hv.state -ne 'error' -or $hv.error -notmatch 'does not match') {
    Show $hv; Fail 'the key refusal is not in last.txt'
}
if (@(Get-ChildItem -Force $vdir | Where-Object Name -ne "$vn.dest-key").Count -ne 0) { Fail "the refused run wrote into $vdir" }
Remove-Item -Force $vkey
Refused $pmf 'run onto a copy of the volume with no key' 'is missing' @('schedule', 'run', $vn)
Say 'a copy of the volume without the key is refused (replaced or missing), nothing written'
Drop-VolVhd $vb
Remove-Item -Force $va
# another volume takes V:, with a folder that passes the chain check by
# itself: SYSTEM + Administrators only, owned by Administrators
New-VolVhd $vc 'V' 'VolC'
$volv = VolOf 'V'
if ($volv -eq $vola) { Fail 'VHD C came up as the same volume as VHD A' }
New-Item -ItemType Directory $vdir | Out-Null
& icacls.exe $vdir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)(F)' '*S-1-5-32-544:(OI)(CI)(F)' | Out-Null
& icacls.exe $vdir /setowner '*S-1-5-32-544' | Out-Null
$ic = (& icacls.exe $vdir) -join "`n"
if ($ic -match 'Users|Everyone|Authenticated|CREATOR' -or (Get-Acl $vdir).Owner -ne 'BUILTIN\Administrators') {
    Say $ic; Fail "could not give $vdir the descriptor add uses"
}
Say "VHD C ($volv) now at V:, $vdir SYSTEM/Administrators-only like add's"
$lv = LastRec $vn
Refused $pmf 'run onto another volume at the same letter' 'that the schedule was added with' @('schedule', 'run', $vn, '--apply', '--yes')
$hv = LastRec $vn
if (-not $hv -or ($lv -and $hv.started -eq $lv.started) -or $hv.state -ne 'error' -or $hv.error -notmatch [regex]::Escape($volv)) {
    Show $hv; Fail 'the volume refusal is not in last.txt'
}
if (@(Get-ChildItem -Force $vdir).Count -ne 0) { Fail "the refused run wrote into $vdir" }
Say "refused as expected, nothing written to VHD C: $($hv.error)"
$null = Sample 'list-vol' $pmf @('schedule', 'list')
$null = Sample 'run-vol' $pmf @('schedule', 'run', $vn)
if (@(Get-ChildItem -Force $vdir).Count -ne 0) { Fail "the dry run wrote into $vdir" }
Drop-VolVhd $vc
Pmf schedule remove $vn --apply --yes | Out-Null
if (Test-Path "$sdir\$vn.txt") { Fail "$vn survived remove" }
Say "$vn removed"

# -- h: a definition whose GUIDs resolve to nothing fails cleanly (its
# destination is the real one, key included, so the source lookup is what
# refuses)
$volc = VolOf 'C'
$bk = New-Object byte[] 32
(New-Object Random 7).NextBytes($bk)
[IO.File]::WriteAllBytes("$bdir\bad.dest-key", $bk)
$bkh = Sha256Hex $bk
Set-Content "$sdir\bad.txt" @"
kind=schedule
version=1
name=bad
disk_guid=11111111-2222-3333-4444-555555555555
part_guid=66666666-7777-8888-9999-aaaaaaaaaaaa
dir=$bdir
dest_volume=$volc
dest_key=$bkh
every=daily
at=03:30
full_every=2
keep_chains=1
compress=0
created=1
"@
$acl = Get-Acl "$sdir\$name.txt"; Set-Acl "$sdir\bad.txt" $acl
Refused $pmf 'run of a definition with dead GUIDs' 'no partition matches' @('schedule', 'run', 'bad', '--apply', '--yes')
# and one list cannot parse (the GUI offers only Remove for it); with bad
# (no task, last error) and data, the list sample covers every row state
Set-Content "$sdir\broken.txt" "kind=schedule`nversion=1`nname=broken"
Set-Acl "$sdir\broken.txt" $acl
$j = Sample 'list-bad' $pmf @('schedule', 'list')
if ($j -notmatch '"valid"\s*:\s*false') { Fail 'schedule list does not show the broken definition as invalid' }
Remove-Item -Force "$sdir\bad.txt", "$sdir\bad.last.txt", "$sdir\bad.lock", "$bdir\bad.dest-key", "$sdir\broken.txt" -ErrorAction SilentlyContinue

# -- i: remove deletes task + definition, never an image
$left = (Images).Count
$j = Sample 'remove-plan' $pmf @('schedule', 'remove', $name)
if ($j -notmatch '"action"\s*:\s*"remove"') { Fail 'the remove dry run does not plan a remove' }
if (-not (Test-Path "$sdir\$name.txt")) { Fail 'the remove dry run deleted the definition' }
Pmf schedule remove $name --apply --yes | Out-Null
if (& schtasks.exe /Query /TN $task /XML 2>$null) { Fail 'the task survived remove' }
if (Test-Path "$sdir\$name.txt") { Fail 'the definition survived remove' }
if ((Images).Count -ne $left) { Fail 'remove deleted image files' }
if (-not (Test-Path $corrupt)) { Fail 'the strict-named unparseable file was deleted' }
if (-not (Test-Path $forged)) { Fail 'the Users-writable image was deleted' }
Say "remove: task + definition gone, $left image(s) intact"
Say 'strict-named unparseable file and Users-writable image survived every retention pass'

& net.exe user pmadmin /delete | Out-Null
Say 'PHASE sched OK'
Off
