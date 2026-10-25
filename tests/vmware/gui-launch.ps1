# runs in tester's interactive session (dbt-gui task, elevated): start the real GUI
$log = 'C:\ssdtest\gui-launch.log'
"$(Get-Date -Format o) launching disk-manage-gui.exe" | Set-Content $log
if (Get-Process disk-manage-gui -ErrorAction SilentlyContinue) { 'already running' | Add-Content $log; exit }
try {
    Start-Process 'C:\ssdtest\disk-manage-gui.exe' -WorkingDirectory 'C:\ssdtest'
    'started' | Add-Content $log
} catch {
    "FAILED: $_" | Add-Content $log
}
