# Model-checks PartMove.tla with every config in this directory. The good configs must pass
# (all invariants + Terminates); each Bug* config must break the invariant it was written to
# break, so a spec that silently stopped modelling the bug fails here too.
#   pwsh -File spec/tlc.ps1 [-Jar <tla2tools.jar>]
param(
    [string]$Jar = $(if ($env:TLA2TOOLS) { $env:TLA2TOOLS } else { Join-Path $HOME 'tools/tla2tools.jar' })
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false  # TLC exits non-zero on purpose for Bug*

$expect = [ordered]@{
    Right           = $null
    Left            = $null
    Big             = $null
    BigLeft         = $null
    RightSmallChunk = $null
    BugChunkTooBig  = 'SourceIntact'      # re-copying a torn chunk clobbers uncopied source
    BugNoHide       = 'MountableIsWhole'  # a crash exposes a half-moved volume to Windows
    BugTypeOnly     = 'MountableIsWhole'  # MOVING alone: Windows still mounts the NTFS boot sector
    BugBackupFirst  = 'MountableIsWhole'  # left by len-1: the unmasked backup lands where the GPT points
    LeftByLenMinus1 = $null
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
        $inv = $expect[$cfg]
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $out = & java -XX:+UseParallelGC -cp $Jar tlc2.TLC -metadir (Join-Path $work "meta-$cfg") `
            -config "$cfg.cfg" PartMove.tla 2>&1 | Out-String
        $rc = $LASTEXITCODE
        $secs = '{0,5:N1}s' -f $sw.Elapsed.TotalSeconds
        $m = [regex]::Matches($out, '([\d,]+) distinct states found')
        $states = if ($m.Count) { "$($m[$m.Count - 1].Groups[1].Value) states" } else { '' }
        if ($inv) {
            # 12 = TLC's safety-violation exit status
            $ok = $rc -eq 12 -and $out -match "Error: Invariant $inv is violated\."
            $want = "violates $inv"
        } else {
            $ok = $rc -eq 0 -and $out -match 'Model checking completed\. No error has been found\.'
            $want = 'passes'
        }
        $got = if ($out -match 'Error: (Invariant \w+ is violated|Temporal properties were violated)') { $Matches[1] } else { "exit $rc" }
        if ($ok) {
            Write-Host ("ok    {0,-16} {1}  {2,-26} {3}" -f $cfg, $secs, $want, $states)
        } else {
            $bad++
            Write-Host ("FAIL  {0,-16} {1}  expected: {2}, got: {3}" -f $cfg, $secs, $want, $got)
            Write-Host $out
        }
    }
} finally {
    Pop-Location
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($bad) { Write-Host "$bad config(s) did not behave as expected"; exit 1 }
