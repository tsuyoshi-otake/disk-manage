# CDP driver for 「問題を報告」→「診断ファイルを作る」 (issue #62) against the real e2e
# disk-manage-gui.exe in the dualboot-gui VM. Runs as SYSTEM from the dbt-cdp task; the
# GUI itself runs elevated in tester's session, so `partmove diag` runs as tester.
# Logs screen -> click the button -> the GUI must report the zip it wrote under
# %ProgramData%\disk-manage\diag\; the zip must hold the listings and the run log,
# nothing failed to collect, and no disk serial, computer name or user name.
# Writes diag-gui.txt, reports DIAGGUI DONE and powers off. Screenshots go to
# C:\ssdtest\shots\vm-diag-*.png. Windows PowerShell 5.1.
$dir = 'C:\ssdtest'
$shots = "$dir\shots"
# gui-launch.ps1 starts the GUI in this language (#64); 'en' also checks that no
# Japanese is left on the screens the run visits
$lang = 'ja'
if (Test-Path "$dir\gui-lang.txt") { $lang = (Get-Content "$dir\gui-lang.txt" -Raw).Trim() }
New-Item -ItemType Directory -Force $shots | Out-Null
$com = $null
try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }
function Say([string]$s) {
    foreach ($l in ($s -split "`r?`n")) {
        $l = ($l -split "`r")[-1].TrimEnd()
        if ($l -eq '') { continue }
        $line = "$(Get-Date -Format HH:mm:ss) $l"
        Add-Content -Path "$dir\cdp-diag.log" -Value $line
        if ($com) { try { $com.WriteLine($line) } catch {} }
    }
}
# the end of the run either way: a failure must not leave the VM up forever
function Done([string]$result) {
    Set-Content "$dir\diag-gui.txt" $result
    Say "diag-gui.txt = $result"
    if ($result -eq 'OK') { Say 'DIAGGUI DONE' }
    Say 'powering off'
    if ($com) { $com.Close() }
    Start-Sleep 15
    shutdown.exe /s /f /t 0
    exit
}

Say 'cdp-diag: waiting for disk-manage-gui (WebView2 :9222)'
for ($i = 0; $i -lt 45; $i++) {
    if (-not (Get-Process disk-manage-gui -ErrorAction SilentlyContinue)) { schtasks.exe /run /tn dbt-gui 2>&1 | Out-Null }
    # 127.0.0.1, not localhost: WebView2 listens on IPv4 only
    try { $list = Invoke-RestMethod 'http://127.0.0.1:9222/json/list' -TimeoutSec 10 } catch { $list = $null }
    $page = $list | Where-Object { $_.type -eq 'page' } | Select-Object -First 1
    if ($page) { break }
    if ($i % 6 -eq 5) {
        foreach ($f in 'gui-launch.log', 'gui-stderr.log') { Say "$f : $(Get-Content "$dir\$f" -Raw -ErrorAction SilentlyContinue)" }
    }
    Start-Sleep 5
}
if (-not $page) { Done 'FAILED: no CDP page target after ~5 min' }
Say "CDP target: $($page.url)"

$ws = [System.Net.WebSockets.ClientWebSocket]::new()
$ws.ConnectAsync([Uri]$page.webSocketDebuggerUrl, [Threading.CancellationToken]::None).Wait()
$script:msgid = 0
function Recv-Msg {
    $ms = [IO.MemoryStream]::new()
    $buf = New-Object byte[] 1048576
    $seg = [ArraySegment[byte]]::new($buf)
    do {
        $r = $ws.ReceiveAsync($seg, [Threading.CancellationToken]::None).Result
        $ms.Write($buf, 0, $r.Count)
    } while (-not $r.EndOfMessage)
    [Text.Encoding]::UTF8.GetString($ms.ToArray()) | ConvertFrom-Json
}
function Send-Cdp([string]$method, $params = @{}) {
    $script:msgid++
    $id = $script:msgid
    $json = @{ id = $id; method = $method; params = $params } | ConvertTo-Json -Compress -Depth 12
    $bytes = [Text.Encoding]::UTF8.GetBytes($json)
    $ws.SendAsync([ArraySegment[byte]]::new($bytes), 'Text', $true, [Threading.CancellationToken]::None).Wait()
    do { $msg = Recv-Msg } while ($msg.id -ne $id)
    if ($msg.error) { Say "cdp error on $method : $($msg.error.message)" }
    $msg
}
function Eval([string]$expr) {
    $r = Send-Cdp 'Runtime.evaluate' @{ expression = $expr; returnByValue = $true }
    $r.result.result.value
}
function Shot([string]$name) {
    $r = Send-Cdp 'Page.captureScreenshot' @{ format = 'png' }
    if ($r.result.data) {
        [IO.File]::WriteAllBytes("$shots\$name.png", [Convert]::FromBase64String($r.result.data))
        Say "shot: $name.png"
    }
}
function Wait-Expr([string]$expr, [int]$sec = 90) {
    $t0 = Get-Date
    while (((Get-Date) - $t0).TotalSeconds -lt $sec) {
        try { if (Eval $expr) { return $true } } catch { }
        Start-Sleep -Milliseconds 700
    }
    $false
}
function Wait-Sel([string]$sel, [int]$sec = 90) { Wait-Expr "!!document.querySelector('[data-test=$sel]')" $sec }
function Click([string]$sel) {
    Eval "var e=document.querySelector('[data-test=$sel]'); if(e){e.click();true}else{false}"
}
function Text([string]$sel) { Eval "var e=document.querySelector('$sel'); e ? e.innerText : ''" }

try {
    $out = "$env:ProgramData\disk-manage\diag"
    $before = @(Get-ChildItem "$out\*.zip" -ErrorAction SilentlyContinue | ForEach-Object FullName)
    if (-not (Wait-Sel 'nav-logs' 180)) { Done 'FAILED: app shell never appeared' }
    Click 'nav-logs' | Out-Null
    if (-not (Wait-Sel 'make-diag')) { Done "FAILED: no 診断ファイルを作る button on the logs screen. Page: $(Text '#app')" }
    Start-Sleep 1
    Shot 'vm-diag-1-logs'
    Click 'make-diag' | Out-Null
    if ($lang -eq 'en') {
        $ok = 'The zip is selected in File Explorer'; $bad = 'Could not create the diagnostics file'; $missing = 'could not be collected'
    } else {
        $ok = '個のファイルをまとめました'; $bad = '診断ファイルを作れませんでした'; $missing = '集められず'
    }
    if (-not (Wait-Expr "document.body.innerText.includes('$ok') || document.body.innerText.includes('$bad')" 300)) {
        Shot 'vm-diag-9-stuck'
        Done "FAILED: no result after 5 min. Page: $(Text '#app')"
    }
    Start-Sleep 1
    Shot 'vm-diag-2-done'
    $page = Text '#app'
    if ($page -match $bad) { Done "FAILED: the GUI reported a failure: $page" }
    $zip = @(Get-ChildItem "$out\*.zip" | Where-Object { $before -notcontains $_.FullName })
    if ($zip.Count -ne 1) { Done "FAILED: expected one new zip in $out, found $($zip.Count)" }
    $zip = $zip[0]
    if ($page -notmatch [regex]::Escape($zip.Name)) { Done "FAILED: the GUI does not name $($zip.Name)" }
    if ($page -match $missing) { Done "FAILED: the GUI reports files not collected: $page" }
    if ($lang -eq 'en') {
        # the whole window: nav, title bar, logs screen, the result line
        $all = Eval 'document.body.innerText'
        $jp = [regex]::Matches($all, '[぀-ヿ㐀-鿿ｦ-ﾟ]+') | ForEach-Object Value | Select-Object -Unique
        if ($jp) { Done "FAILED: Japanese left in the English UI: $($jp -join ' | ')" }
        Say 'en: no Japanese in the window'
    }
    Say "zip: $($zip.FullName) ($($zip.Length) bytes)"
    $x = "$dir\diag-gui"
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $x
    Expand-Archive -Path $zip.FullName -DestinationPath $x
    $files = @(Get-ChildItem -Recurse -File $x | ForEach-Object { $_.FullName.Substring($x.Length + 1) })
    Say "bundle: $($files -join ', ')"
    foreach ($w in 'manifest.txt', 'system.txt', 'disks.txt', 'disks.json', 'list-0.txt', 'preos-status.txt',
        'bcdedit-enum-all.txt', 'reagentc-info.txt', 'partitions.txt', 'volumes.txt', 'logs\partmove.log') {
        if ($files -notcontains $w) { Done "FAILED: the bundle lacks $w" }
    }
    $man = Get-Content -Raw "$x\manifest.txt"
    if ($man -match 'not collected') { Done "FAILED: files not collected:`n$man" }
    if ((Get-Content -Raw "$x\system.txt") -notmatch 'elevated: True') { Done 'FAILED: system.txt says the GUI ran diag unelevated' }
    # the GUI runs as tester: that name must be gone too
    $serials = @(Get-PhysicalDisk | ForEach-Object { "$($_.SerialNumber)".Trim() } | Where-Object { $_.Length -ge 3 })
    foreach ($s in $serials + @($env:COMPUTERNAME, 'tester')) {
        $hit = Get-ChildItem -Recurse -File $x | Select-String -SimpleMatch -List $s
        if ($hit) { Done "FAILED: '$s' left in $(($hit | ForEach-Object { $_.Path.Substring($x.Length + 1) }) -join ', ')" }
    }
    Say "no serial ($($serials -join ', ')), computer name or user name in the bundle"
    Done 'OK'
} catch {
    Say "driver exception: $_"
    try { Shot 'vm-diag-99-error' } catch {}
    Done "FAILED: $_"
}
