# CDP driver for the real disk-manage-gui.exe (e2e build: WebView2 remote
# debugging on :9222). Runs inside the VM as SYSTEM from the dbt-cdp scheduled
# task. Clicks through the allocate wizard (target -> donor -> size -> checks ->
# plan -> confirm -> run -> done), screenshots every step to C:\ssdtest\shots\,
# reports over COM1, writes gui-done.txt and reboots so the 'verify' step runs.
# Windows PowerShell 5.1.
$dir = 'C:\ssdtest'
$shots = "$dir\shots"
New-Item -ItemType Directory -Force $shots | Out-Null
$com = $null
try { $com = New-Object System.IO.Ports.SerialPort 'COM1', 115200; $com.Open() } catch { $com = $null }
function Say([string]$s) {
    foreach ($l in ($s -split "`r?`n")) {
        $l = ($l -split "`r")[-1].TrimEnd()
        if ($l -eq '') { continue }
        $line = "$(Get-Date -Format HH:mm:ss) $l"
        Add-Content -Path "$dir\cdp-gui.log" -Value $line
        if ($com) { try { $com.WriteLine($line) } catch {} }
    }
}
function Done([string]$result) {
    Set-Content "$dir\gui-done.txt" $result
    Say "gui-done.txt = $result; rebooting for the verify step"
    if ($com) { $com.Close() }
    Start-Sleep 15
    shutdown.exe /r /f /t 0
    exit
}

Say 'cdp-gui: waiting for the GUI task to bring up disk-manage-gui (WebView2 :9222)'
$wv2 = Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' -ErrorAction SilentlyContinue
Say ("WebView2 runtime: " + $(if ($wv2) { $wv2.pv } else { 'MISSING' }))
if (-not $wv2) { Done 'FAILED: no WebView2 runtime in the guest' }

# the GUI itself is launched by the dbt-gui (tester, interactive) task at logon;
# prod it in case the task has not fired yet, then poll the devtools endpoint
for ($i = 0; $i -lt 30; $i++) {
    $running = Get-Process disk-manage-gui -ErrorAction SilentlyContinue
    if (-not $running) { schtasks.exe /run /tn dbt-gui 2>&1 | Out-Null }
    try { $list = Invoke-RestMethod 'http://localhost:9222/json/list' -TimeoutSec 2 } catch { $list = $null }
    $page = $list | Where-Object { $_.type -eq 'page' } | Select-Object -First 1
    if ($page) { break }
    Start-Sleep 5
}
if (-not $page) { Done 'FAILED: no CDP page target after ~2.5 min' }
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
# wizard nav is disabled while a probe/plan is in flight — .click() on a
# disabled button silently no-ops, so always wait for the enabled state
function Next([int]$sec = 300) {
    if (-not (Wait-Expr "var b=document.querySelector('[data-test=alloc-next]'); b && !b.disabled" $sec)) {
        $txt = Eval "document.querySelector('#app') ? document.querySelector('#app').innerText.slice(0,500) : ''"
        Shot 'vm-97-next-stuck'
        Done "FAILED: alloc-next never enabled ($sec s). Page: $txt"
    }
    Click 'alloc-next'
}
# confirm dialog + the long run: shared by the wizard path and the resume path
function Confirm-And-Wait([string]$shotPrefix) {
    if (-not (Wait-Sel 'confirm-input' 60)) { Done 'FAILED: confirm dialog did not appear' }
    $hint = Eval "document.querySelector('.cf-hint') ? document.querySelector('.cf-hint').textContent : ''"
    $token = ($hint -split '\s+')[-1]
    Say "confirm token from the hint: $token"
    Eval "var i=document.querySelector('[data-test=confirm-input]'); i.value='$token'; i.dispatchEvent(new Event('input',{bubbles:true})); true" | Out-Null
    Shot "$shotPrefix-confirm"
    Click 'confirm-ok'
    Say 'run started; polling for run-done (the move takes tens of minutes)'
    $t0 = Get-Date; $n = 0
    while (-not (Wait-Expr "!!document.querySelector('[data-test=run-done]')" 25)) {
        if (((Get-Date) - $t0).TotalMinutes -gt 120) { Shot 'vm-98-timeout'; Done 'FAILED: run-done never appeared (120 min)' }
        $n++
        if ($n % 12 -eq 1) { Shot ('vm-08-run-{0:d2}' -f [int]($n / 12)) }
    }
    Shot 'vm-09-done'
    Done 'OK'
}

try {
    # home -> allocate wizard
    if (-not (Wait-Expr "!!document.querySelector('[data-test=nav-alloc]')" 180)) { Done 'FAILED: app shell never appeared' }
    Shot 'vm-01-home'

    # a journal in %ProgramData% means an earlier run was cut short (hard reset):
    # finish it through the resume screen rather than starting a new allocate
    $hasJournal = [bool](Eval "var b=document.getElementById('badge-resume'); b && b.textContent.trim() !== '' && b.textContent.trim() !== '0'")
    if ($hasJournal) {
        Say 'a journal exists — driving the resume screen'
        Click 'nav-resume'
        if (-not (Wait-Sel 'resume-run')) { Done 'FAILED: journal exists but the resume screen has no run button' }
        Shot 'vm-02-resume'
        Click 'resume-run'
        Confirm-And-Wait 'vm-03'
    }

    Click 'nav-alloc'
    if (-not (Wait-Sel 'alloc-next')) { Done 'FAILED: target screen did not load' }
    # make sure C: is the target (the wizard auto-picks it, but be explicit)
    Eval "var e=document.querySelector('[data-test=part-3]'); if(e){e.click();true}else{false}" | Out-Null
    Start-Sleep 1
    Shot 'vm-02-target'
    Next

    if (-not (Wait-Sel 'alloc-donor-5')) { Done 'FAILED: donor screen did not load' }
    Click 'alloc-donor-5'
    Start-Sleep 1
    Shot 'vm-03-donor'
    Next

    if (-not (Wait-Sel 'alloc-size-num')) { Done 'FAILED: size screen did not load' }
    Eval "var i=document.querySelector('[data-test=alloc-size-num]'); i.value='30'; i.dispatchEvent(new Event('change',{bubbles:true})); i.value" | Out-Null
    Start-Sleep 1
    Shot 'vm-04-size'
    Next

    # checks run on entry: .ck-list rows on success, a danger callout + recheck
    # button on a plan error — wait for either so a backend failure is reported,
    # not timed out (alloc-recheck also renders on success, so rows decide)
    $ok = Wait-Expr "var l=document.querySelector('[data-test=alloc-checks]'); (l && l.children.length>0) || !!document.querySelector('[data-test=alloc-recheck]')" 300
    if (-not $ok) {
        $txt = Eval "document.querySelector('#app') ? document.querySelector('#app').innerText.slice(0,600) : ''"
        Shot 'vm-96-checks-stuck'
        Done "FAILED: checks never resolved (300 s). Page: $txt"
    }
    Start-Sleep 1
    Shot 'vm-05-checks'
    if (-not [bool](Eval "var l=document.querySelector('[data-test=alloc-checks]'); l && l.children.length>0")) {
        $txt = Eval "document.querySelector('#app') ? document.querySelector('#app').innerText.slice(0,600) : ''"
        Done "FAILED: plan_alloc errored in the GUI: $txt"
    }
    $bad = Eval "Array.from(document.querySelectorAll('#app .ck.fail')).map(e=>e.textContent).join(' | ')"
    if ($bad) { Done "FAILED: pre-checks failed in the GUI: $bad" }
    Next

    if (-not (Wait-Expr "!!document.querySelector('.plan-list li')" 120)) { Done 'FAILED: plan screen did not load' }
    Shot 'vm-06-plan'
    Next
    Confirm-And-Wait 'vm-07'
} catch {
    Say "driver exception: $_"
    try { Shot 'vm-99-error' } catch {}
    Done "FAILED: $_"
}
