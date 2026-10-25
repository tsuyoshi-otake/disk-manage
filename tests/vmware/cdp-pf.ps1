# CDP driver for the pagefile remedy flow (issue #24) against the real e2e
# disk-manage-gui.exe in the dualboot-gui VM. Runs as SYSTEM from the dbt-cdp task,
# steered by C:\ssdtest\pf-phase.txt:
#   fix    : allocate wizard -> size screen must be blocked by the pagefile check with
#            the 「ページファイルを移す」 remedy; click it (dialog OK), expect the setting
#            in the registry and the 「今すぐ再起動」 remedy; click that (dialog OK) and
#            let the GUI restart Windows. Writes pf-fix.txt.
#   verify : after that reboot the size screen must not be blocked and the checks
#            screen's pagefile row must be ok. Writes pf-verify.txt, reports
#            PFGUI DONE and powers off.
# Screenshots go to C:\ssdtest\shots\vm-pf-*.png. Windows PowerShell 5.1.
$dir = 'C:\ssdtest'
$shots = "$dir\shots"
New-Item -ItemType Directory -Force $shots | Out-Null
$phase = (Get-Content "$dir\pf-phase.txt" -Raw -ErrorAction SilentlyContinue)
$phase = if ($phase) { $phase.Trim() } else { '' }
$com = $null
try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }
function Say([string]$s) {
    foreach ($l in ($s -split "`r?`n")) {
        $l = ($l -split "`r")[-1].TrimEnd()
        if ($l -eq '') { continue }
        $line = "$(Get-Date -Format HH:mm:ss) $l"
        Add-Content -Path "$dir\cdp-pf.log" -Value $line
        if ($com) { try { $com.WriteLine($line) } catch {} }
    }
}
# fix: a failure must not leave the VM up forever; verify: the end of the run either way
function Done([string]$result) {
    Set-Content "$dir\pf-$phase.txt" $result
    Say "pf-$phase.txt = $result"
    if ($phase -eq 'verify' -and $result -eq 'OK') { Say 'PFGUI DONE' }
    Say 'powering off'
    if ($com) { $com.Close() }
    Start-Sleep 15
    shutdown.exe /s /f /t 0
    exit
}
function PagingFiles {
    @((Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management').PagingFiles)
}

Say "cdp-pf: phase '$phase'; waiting for disk-manage-gui (WebView2 :9222)"
if ($phase -notin 'fix', 'verify') { Done "FAILED: unknown phase '$phase'" }
for ($i = 0; $i -lt 45; $i++) {
    $gui = @(Get-Process disk-manage-gui -ErrorAction SilentlyContinue)
    if (-not $gui) { schtasks.exe /run /tn dbt-gui 2>&1 | Out-Null }
    $err = ''
    # 127.0.0.1, not localhost: WebView2 listens on IPv4 only
    try { $list = Invoke-RestMethod 'http://127.0.0.1:9222/json/list' -TimeoutSec 10 } catch { $list = $null; $err = "$_" }
    $page = $list | Where-Object { $_.type -eq 'page' } | Select-Object -First 1
    if ($page) { break }
    if ($i % 6 -eq 5) {
        $wv = @(Get-Process msedgewebview2 -ErrorAction SilentlyContinue).Count
        $port = (@(Get-NetTCPConnection -LocalPort 9222 -State Listen -ErrorAction SilentlyContinue) | ForEach-Object { "$($_.LocalAddress) pid $($_.OwningProcess)" }) -join ', '
        $ver = try { (Invoke-WebRequest 'http://127.0.0.1:9222/json/version' -UseBasicParsing -TimeoutSec 10).Content -replace '\s+', ' ' } catch { "version err: $_" }
        Say "still waiting: gui pids [$(($gui | ForEach-Object Id) -join ',')] responding [$(($gui | ForEach-Object Responding) -join ',')] title '$(($gui | ForEach-Object MainWindowTitle) -join ',')' webview2 procs $wv, :9222 listen [$port], targets $(if ($list) { @($list).Count } else { 0 }), err '$err', $ver"
        $cpu = Get-Process | Sort-Object CPU -Descending | Select-Object -First 5 | ForEach-Object { "$($_.Name)=$([int]$_.CPU)s" }
        Say "top cpu: $($cpu -join ' '); free mem MB $([int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1024))"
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
function Next([int]$sec = 300) {
    if (-not (Wait-Expr "var b=document.querySelector('[data-test=alloc-next]'); b && !b.disabled" $sec)) {
        Shot "vm-pf-$phase-next-stuck"
        Done "FAILED: alloc-next never enabled ($sec s). Page: $(Text '#app')"
    }
    Click 'alloc-next'
}
# home -> target C: (#3) -> donor #5 -> size screen
function To-Size {
    if (-not (Wait-Sel 'nav-alloc' 180)) { Done 'FAILED: app shell never appeared' }
    Click 'nav-alloc'
    if (-not (Wait-Sel 'alloc-next')) { Done 'FAILED: target screen did not load' }
    Eval "var e=document.querySelector('[data-test=part-3]'); if(e){e.click();true}else{false}" | Out-Null
    Start-Sleep 1
    Next
    if (-not (Wait-Sel 'alloc-donor-5')) { Done 'FAILED: donor screen did not load' }
    Click 'alloc-donor-5'
    Start-Sleep 1
    Next
    if (-not (Wait-Sel 'alloc-size-num')) { Done 'FAILED: size screen did not load' }
}

try {
    To-Size
    if ($phase -eq 'fix') {
        Say "PagingFiles before: $((PagingFiles) -join '; ')"
        # the 1 MiB probe runs on entry: blocked panel (expected) or the slider
        if (-not (Wait-Sel 'alloc-blocked' 300)) {
            Shot 'vm-pf-01-not-blocked'
            Done "FAILED: the size screen was not blocked by the pagefile. Page: $(Text '#app')"
        }
        Start-Sleep 1
        Shot 'vm-pf-01-blocked'
        Say "blocked panel: $(Text '[data-test=alloc-blocked]')"
        if (-not (Wait-Sel 'remedy-pagefile' 5)) { Done 'FAILED: no ページファイルを移す button on the pagefile check' }
        Click 'remedy-pagefile' | Out-Null
        if (-not (Wait-Sel 'simple-dialog' 10)) { Done 'FAILED: the pagefile dialog did not open' }
        Shot 'vm-pf-02-pagefile-dialog'
        Say "dialog: $(Text '[data-test=simple-dialog]')"
        Click 'dlg-ok' | Out-Null
        # fix_pagefile runs partmove pagefile --off D: --apply, then the screen re-probes
        if (-not (Wait-Sel 'remedy-reboot' 300)) {
            Shot 'vm-pf-03-no-reboot-remedy'
            Done "FAILED: no 今すぐ再起動 remedy after changing the setting. Page: $(Text '#app')"
        }
        Start-Sleep 1
        Shot 'vm-pf-03-reboot-pending'
        Say "after the change: $(Text '[data-test=alloc-blocked]')"
        $pf = @(PagingFiles)
        Say "PagingFiles after: $($pf -join '; ')"
        if (($pf -join '|') -ne 'C:\pagefile.sys 0 0') { Done "FAILED: PagingFiles is '$($pf -join '; ')', expected C:\pagefile.sys 0 0" }
        $log = Get-Content 'C:\ProgramData\disk-manage\logs\partmove.log' -Tail 12 -ErrorAction SilentlyContinue | Out-String
        Say "run log tail: $log"
        if ($log -notmatch 'PagingFiles') { Done 'FAILED: the setting change is not in the run log' }
        # first restart: scheduled, then taken back with 再起動を取り消す
        Click 'remedy-reboot' | Out-Null
        if (-not (Wait-Sel 'simple-dialog' 10)) { Done 'FAILED: the reboot dialog did not open' }
        Shot 'vm-pf-04-reboot-dialog'
        Click 'dlg-ok' | Out-Null
        if (-not (Wait-Expr "var c=document.querySelector('[data-test=remedy-reboot-cancel]'); c && !c.hidden" 20)) {
            Done "FAILED: no 再起動を取り消す after scheduling the restart. Page: $(Text '#app')"
        }
        Shot 'vm-pf-05-reboot-scheduled'
        Say "scheduled: $(Text '[data-test=check-pagefile]')"
        Start-Sleep 5
        Click 'remedy-reboot-cancel' | Out-Null
        if (-not (Wait-Expr "var b=document.querySelector('[data-test=remedy-reboot]'); b && !b.disabled" 20)) { Done 'FAILED: the reboot button did not come back after cancelling' }
        Shot 'vm-pf-06-reboot-cancelled'
        Say "cancelled: $(Text '[data-test=check-pagefile]')"
        Start-Sleep 75   # past the 60 s: a cancel that did not take would restart us here
        Say 'still up 80 s after cancelling: the cancel held'
        # second restart: for real
        Click 'remedy-reboot' | Out-Null
        if (-not (Wait-Sel 'simple-dialog' 10)) { Done 'FAILED: the reboot dialog did not open again' }
        # written before the click: the restart takes this process down with it
        Set-Content "$dir\pf-fix.txt" 'OK reboot-clicked'
        Say 'clicking 今すぐ再起動 again — the GUI asks Windows to restart in 60 s'
        if ($com) { $com.Close(); $com = $null }
        Click 'dlg-ok' | Out-Null
        Start-Sleep 240
        $com = $null
        try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }
        Shot 'vm-pf-98-no-restart'
        Done "FAILED: Windows did not restart within 4 min of 今すぐ再起動. Page: $(Text '#app')"
    }

    # verify
    if (-not (Wait-Expr "var b=document.querySelector('[data-test=alloc-next]'); (b && !b.disabled) || !!document.querySelector('[data-test=alloc-blocked]')" 300)) {
        Done "FAILED: the size probe never resolved. Page: $(Text '#app')"
    }
    Start-Sleep 1
    Shot 'vm-pf-07-size'
    if ([bool](Eval "!!document.querySelector('[data-test=alloc-blocked]')")) {
        Done "FAILED: still blocked after the reboot: $(Text '[data-test=alloc-blocked]')"
    }
    Next
    if (-not (Wait-Expr "var l=document.querySelector('[data-test=alloc-checks]'); l && l.children.length>0" 300)) {
        Done "FAILED: checks never resolved. Page: $(Text '#app')"
    }
    Start-Sleep 1
    Shot 'vm-pf-08-checks'
    $cls = Eval "var e=document.querySelector('[data-test=check-pagefile]'); e ? e.className : ''"
    Say "pagefile check row: '$cls' — $(Text '[data-test=check-pagefile]')"
    if ($cls -notmatch '\bok\b') { Done "FAILED: the pagefile check is '$cls' after the reboot" }
    $bad = Eval "Array.from(document.querySelectorAll('#app .ck.fail')).map(e=>e.innerText).join(' | ')"
    if ($bad) { Done "FAILED: other checks failed: $bad" }
    Done 'OK'
} catch {
    Say "driver exception: $_"
    try { Shot "vm-pf-99-error-$phase" } catch {}
    Done "FAILED: $_"
}
