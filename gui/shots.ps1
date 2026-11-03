# Headless screenshots of every screen/route of the mock UI, light + dark.
# Usage: pwsh -File gui\shots.ps1 [-Out <dir>]
param(
  [string]$Out = 'X:\disk-manage-wt\reports\gui-shots',
  [string]$Edge = 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
)
$ErrorActionPreference = 'Continue'
$base = (Resolve-Path "$PSScriptRoot\ui\index.html").Path -replace '\\', '/'
New-Item -ItemType Directory -Force -Path $Out | Out-Null

$routes = @(
  'home', 'home:sel', 'home:loadfail',
  'clone/source', 'clone/target', 'clone/options', 'clone/plan', 'clone/plan:confirm',
  'clone/run:frozen', 'clone/done',
  'move/disk', 'move/part', 'move/position', 'move/plan', 'move/run:frozen', 'move/done', 'move/queued',
  'alloc/target', 'alloc/donor', 'alloc/size', 'alloc/checks', 'alloc/checks:pffail', 'alloc/checks:blockers', 'alloc/plan', 'alloc/run:frozen', 'alloc/done',
  'split/disk', 'split/part', 'split/folders', 'split/options', 'split/plan', 'split/plan:problems', 'split/run:frozen', 'split/done',
  'merge/disk', 'merge/a', 'merge/b', 'merge/plan', 'merge/run:frozen', 'merge/done',
  'resume', 'resume:journal', 'resume:ajournal', 'resume:sjournal', 'resume/run:frozen',
  'create/options', 'create/plan', 'create/run:frozen', 'create/done',
  'delete/plan', 'delete/run:frozen', 'delete/done',
  'format/options', 'format/plan', 'format/run:frozen', 'format/done',
  'resize/size', 'resize/size:blockers', 'resize/plan', 'resize/run:frozen', 'resize/done',
  'copy/target', 'copy/options', 'copy/plan', 'copy/run:frozen', 'copy/done',
  'convert/plan', 'convert/run:frozen', 'convert/done',
  'wipe/options', 'wipe/plan', 'wipe/plan:whole', 'wipe/plan:whole,confirm', 'wipe/run:frozen', 'wipe/done',
  'recover/scan', 'recover/scan:frozen', 'recover/pick', 'recover/pick:nocand', 'recover/plan', 'recover/run:frozen', 'recover/done',
  'media/dest', 'media/dest:nooscdimg', 'media/options', 'media/plan', 'media/plan:media-exists', 'media/run:frozen', 'media/done',
  'schedules', 'schedule/options', 'schedule/plan', 'schedule/plan:refused', 'schedule/run:frozen', 'schedule/done',
  'schedrun/plan', 'schedrun/run:frozen', 'schedrun/done', 'schedrm/plan', 'schedrm/done',
  'home:misalign',
  'home:preos-queued', 'home:preos-interrupted', 'home:preos-done', 'home:preos-failed', 'home:preos-failed-flying', 'home:preos-missing',
  'logs'
)
foreach ($theme in 'light', 'dark') {
  foreach ($r in $routes) {
    $mod = if ($r -match ':') { "$r,$theme" } else { "$r`:$theme" }
    $name = "$theme-" + ($r -replace '[:/]', '_') + '.png'
    & $Edge --headless=new --disable-gpu --allow-file-access-from-files --hide-scrollbars `
      --virtual-time-budget=9000 --window-size=1280,800 `
      --screenshot="$Out\$name" "file:///$base#$mod" 2>$null | Out-Null
    Write-Host "$name"
  }
}
Write-Host "done -> $Out"
