# Model-checks every config in this directory against its spec (PartMove.tla: the engine's
# move; PreOS.tla: the PreOS session around it; Alloc.tla: the allocate composite; FileMove.tla: the split/merge file move;
# Recluster.tla: the recluster step order; NtfsShrink.tla: the offline shrink's step order). The good configs must pass (all invariants +
# their temporal property); each Bug* config must break the invariant or property it was
# written to break, so a spec that silently stopped modelling the bug fails here too.
#   pwsh -File spec/tlc.ps1 [-Jar <tla2tools.jar>]
param(
    [string]$Jar = $(if ($env:TLA2TOOLS) { $env:TLA2TOOLS } else { Join-Path $HOME 'tools/tla2tools.jar' })
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false  # TLC exits non-zero on purpose for Bug*

# config = spec, expected violation ($null = must pass; 'prop:<name>' = a temporal property)
$expect = [ordered]@{
    Right             = 'PartMove', $null
    Left              = 'PartMove', $null
    Big               = 'PartMove', $null
    BigLeft           = 'PartMove', $null
    RightSmallChunk   = 'PartMove', $null
    LeftByLenMinus1   = 'PartMove', $null
    BugChunkTooBig    = 'PartMove', 'SourceIntact'      # re-copying a torn chunk clobbers uncopied source
    BugNoHide         = 'PartMove', 'MountableIsWhole'  # a crash exposes a half-moved volume to Windows
    BugTypeOnly       = 'PartMove', 'MountableIsWhole'  # MOVING alone: Windows still mounts the NTFS boot sector
    BugBackupFirst    = 'PartMove', 'MountableIsWhole'  # left by len-1: the unmasked backup lands where the GPT points
    BugJournalResume = 'PreOS', 'NoOrphanMove'
    BugJournalCancel = 'PreOS', 'NoOrphanMove'
    ApplySafe = 'Apply', $null
    BugSwappedDisk = 'Apply', 'Confirmed'
    BugAncestor = 'Apply', 'ChainIntact'
    BugTruncateTemp = 'Apply', 'ChainIntact'
    PreOSSafe         = 'PreOS', $null
    PreOSLive         = 'PreOS', $null
    PreOSDataLive     = 'PreOS', $null
    BugCancelOrphan   = 'PreOS', 'NoOrphanMove'         # --cancel deletes the journal of a half-done move
    BugSysMoveNoMedia = 'PreOS', 'prop:Completes'       # no self-arm: C: cut off mid-move, Windows cannot boot to --rearm
    SysMoveSelfArm    = 'PreOS', $null                  # self-arm: power losses mid-run resume by themselves
    BugSysMoveBootLimit  = 'PreOS', 'prop:Completes'    # ... until the boot limit: the price of no boot loop
    BugSysMoveBootWindow = 'PreOS', 'prop:Completes'    # ... and not a loss while WinPE boots, before it re-arms
    PreOSSafeFallback    = 'PreOS', $null               # the boot-default pin (#63) keeps every safety property
    SysMoveFallback      = 'PreOS', $null               # ... and closes the boot window: losses while WinPE boots resume
    SysMoveFallbackDeep  = 'PreOS', $null               # ... and the boot limit: more losses than MaxBoots still finish
    BugUnstageEarly      = 'PreOS', 'ImageWhileNeeded'  # the image deleted before the ok result: a cut-off run re-arms onto nothing (#75)
    BugNoHiberCheck      = 'PreOS', 'NoWriteUnderHiber' # no hibernation check: PreOS writes under a Windows a shut down hibernated (#99)
    AllocSafe         = 'Alloc', $null
    AllocLive         = 'Alloc', $null
    AllocMoveFirst    = 'Alloc', $null
    BugJournalAfter   = 'Alloc', 'NoOrphan'             # the first move hides its partition before any journal
    BugResizeNoRedo   = 'Alloc', 'NeverRefused'         # a resize done but not journaled refuses the resume
    BugMoveNoRedo     = 'Alloc', 'NeverRefused'         # a move finished but not journaled refuses the resume
    BugWinreNoRedo    = 'Alloc', 'NeverRefused'         # reagentc refusing a no-op /disable or /enable on redo
    FileMoveSafe      = 'FileMove', $null
    BugNoVerify       = 'FileMove', 'NoLoss'            # a silently bad copy published, then the source deleted
    BugDeleteFirst    = 'FileMove', 'NoLoss'            # the source deleted before the copy is published
    BugInPlace        = 'FileMove', 'NeverRefused'      # copying under the final name: a torn copy blocks the rerun
    BugPartialExists  = 'FileMove', 'ForeignPartialIntact' # recovery must not delete an unrelated partial
    ReclusterSafe     = 'Recluster', $null
    ReclusterDefended = 'Recluster', $null              # a lying stage journal: the pre-format re-tally refuses, NoLoss holds
    BugJournalEarly   = 'Recluster', 'NoLoss'           # staging journaled early with no re-tally: format erases P
    BugWipeStage      = 'Recluster', 'NoLoss'           # the stage dropped while a file exists only there
    BugForeignStage   = 'Recluster', 'NoForeignStageUse'
    BugMissingStageSuccess = 'Recluster', 'CompletedRestored'
    PartialRefuses    = 'FileMove', $null
    BugIgnoreWalkError = 'Recluster', 'NoLoss'
    SourceWalkRefuses = 'Recluster', $null
    ShrinkSafe        = 'NtfsShrink', $null
    ShrinkDefended    = 'NtfsShrink', $null             # DoneEarly's stale $Bitmap: the re-walk refuses to unhide it
    BugShrinkTypeOnly    = 'NtfsShrink', 'MountableIsWhole'  # MOVING alone: Windows mounts the half-shrunk volume
    BugShrinkNoWal       = 'NtfsShrink', 'NoLoss'            # a record written in place tears with no journaled image
    BugShrinkStaleImage  = 'NtfsShrink', 'MountableIsWhole'  # images from the plan's snapshot: the 2nd write of r undoes the 1st
    BugShrinkNoMirror    = 'NtfsShrink', 'MountableIsWhole'  # $MFT's base record rewritten without its $MFTMirr copy
    BugShrinkBackupEarly = 'NtfsShrink', 'NoLoss'            # the new backup boot sector lands on data not yet moved
    BugShrinkBackupStale = 'NtfsShrink', 'MountableIsWhole'  # the backup copied from the primary before its new size
    BugShrinkDoneEarly   = 'NtfsShrink', 'MountableIsWhole'  # done journaled before $Bitmap follows, no re-walk
}
$known = Get-ChildItem $PSScriptRoot -Filter *.cfg | ForEach-Object BaseName
$unlisted = $known | Where-Object { -not $expect.Contains($_) }
if ($unlisted) { throw "configs without an expected result in tlc.ps1: $($unlisted -join ', ')" }
if (-not (Test-Path $Jar)) { throw "tla2tools.jar not found: $Jar" }

# Run on a copy: newer TLC builds drop *_TTrace_* files and states/ next to the spec.
$work = Join-Path ([IO.Path]::GetTempPath()) "partmove-tlc-$PID"
New-Item -ItemType Directory $work | Out-Null
Copy-Item (Join-Path $PSScriptRoot '*.tla'), (Join-Path $PSScriptRoot '*.cfg') $work

$bad = 0
Push-Location $work
try {
    foreach ($cfg in $expect.Keys) {
        $spec, $inv = $expect[$cfg]
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $out = & java -XX:+UseParallelGC -cp $Jar tlc2.TLC -metadir (Join-Path $work "meta-$cfg") `
            -config "$cfg.cfg" "$spec.tla" 2>&1 | Out-String
        $rc = $LASTEXITCODE
        $secs = '{0,5:N1}s' -f $sw.Elapsed.TotalSeconds
        $m = [regex]::Matches($out, '([\d,]+) distinct states found')
        $states = if ($m.Count) { "$($m[$m.Count - 1].Groups[1].Value) states" } else { '' }
        if ($inv -like 'prop:*') {
            # 13 = TLC's liveness-violation exit status
            $p = $inv.Substring(5)
            $ok = $rc -eq 13 -and $out -match "Error: Temporal propert(y $p was|ies were) violated"
            $want = "violates $p"
        } elseif ($inv) {
            # 12 = TLC's safety-violation exit status
            $ok = $rc -eq 12 -and $out -match "Error: Invariant $inv is violated\."
            $want = "violates $inv"
        } else {
            $ok = $rc -eq 0 -and $out -match 'Model checking completed\. No error has been found\.'
            $want = 'passes'
        }
        $got = if ($out -match 'Error: (Invariant \w+ is violated|Temporal propert(y \w+ was|ies were) violated)') { $Matches[1] } else { "exit $rc" }
        if ($ok) {
            Write-Host ("ok    {0,-18} {1}  {2,-26} {3}" -f $cfg, $secs, $want, $states)
        } else {
            $bad++
            Write-Host ("FAIL  {0,-18} {1}  expected: {2}, got: {3}" -f $cfg, $secs, $want, $got)
            Write-Host $out
        }
    }
} finally {
    Pop-Location
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($bad) { Write-Host "$bad config(s) did not behave as expected"; exit 1 }
