# runs in tester's interactive session (dbt-gui task, elevated): start the real GUI
$log = 'C:\ssdtest\gui-launch.log'
"$(Get-Date -Format o) launching disk-manage-gui.exe" | Set-Content $log
if (Get-Process disk-manage-gui -ErrorAction SilentlyContinue) { 'already running' | Add-Content $log; exit }
# The VM is en-US, so the GUI would come up in English (#64). The drivers match
# Japanese text; a stage that checks the English UI writes 'en' to gui-lang.txt.
$lang = 'ja'
if (Test-Path 'C:\ssdtest\gui-lang.txt') { $lang = (Get-Content 'C:\ssdtest\gui-lang.txt' -Raw).Trim() }
$env:DISK_MANAGE_LANG = $lang
"lang $lang" | Add-Content $log
try {
    # stderr carries a startup panic (e.g. WebView2 creation) that would otherwise vanish
    $p = Start-Process 'C:\ssdtest\disk-manage-gui.exe' -WorkingDirectory 'C:\ssdtest' -PassThru `
        -RedirectStandardError 'C:\ssdtest\gui-stderr.log' -RedirectStandardOutput 'C:\ssdtest\gui-stdout.log'
    "started pid $($p.Id)" | Add-Content $log
} catch {
    "FAILED: $_" | Add-Content $log
}
