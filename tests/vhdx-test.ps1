# End-to-end test on a throwaway VHDX that mimics the real disk:
#   [C (R:)] [recovery] [D (S:)]  ->  shrink D, slide D + recovery right, extend C.
# Run elevated from the repo root:  powershell -File tests\vhdx-test.ps1 [-CrashTest]
param([switch]$CrashTest, [int]$ShiftMB = 600, [string]$Dir = 'X:\disk-manage-testenv')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env_ = $Dir # scratch VHDXs live off the system disk
$vhd  = Join-Path $env_ 'test.vhdx'
$exe  = Join-Path $root 'target\release\partmove.exe'
$jnl  = Join-Path $env_ 'partmove.journal'
$log  = Join-Path $env_ 'run.log' # --apply run log, kept with the test files
New-Item -ItemType Directory -Force $env_ | Out-Null

function Invoke-DP([string]$script) {
    $f = Join-Path $env_ 'dp.txt'
    Set-Content -Encoding ascii $f $script
    $out = diskpart /s $f
    if ($LASTEXITCODE -ne 0) { $out; throw "diskpart failed" }
}
function PM { & $exe @args; if ($LASTEXITCODE -ne 0) { throw "partmove $args -> $LASTEXITCODE" } }

# fresh disk
Remove-Item -ErrorAction SilentlyContinue $jnl
if (Test-Path $vhd) { Invoke-DP "select vdisk file=`"$vhd`"`ndetach vdisk noerr"; Remove-Item $vhd }
Invoke-DP @"
create vdisk file="$vhd" maximum=4096 type=expandable
attach vdisk
convert gpt
create partition primary size=1500
format fs=ntfs quick label=TC
assign letter=R
create partition primary size=300
format fs=ntfs quick label=TREC
set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac
gpt attributes=0x8000000000000001
create partition primary
format fs=ntfs quick label=TD
assign letter=S
"@
$disk = (Get-DiskImage $vhd | Get-Disk).Number
Write-Host "test disk = $disk"

# test data: random files on D (S:) and C (R:), hashes recorded
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
foreach ($d in 'S','R') {
    New-Item -ItemType Directory -Force "${d}:\data" | Out-Null
    $sizes = if ($d -eq 'S') { 64MB,128MB,256MB,512MB,1MB,4KB,17 } else { 200MB }
    $i = 0
    foreach ($s in $sizes) {
        $buf = New-Object byte[] $s; $rng.GetBytes($buf)
        [IO.File]::WriteAllBytes("${d}:\data\f$i.bin", $buf); $i++
    }
}
$before = Get-ChildItem S:\data,R:\data -File | Get-FileHash | Select-Object Path,Hash

PM list $disk
$parts = Get-Partition -DiskNumber $disk | Sort-Object Offset
$cPart = $parts | Where-Object DriveLetter -eq 'R'
$recov = $parts | Where-Object { $_.GptType -eq '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}' }
$dPart = $parts | Where-Object DriveLetter -eq 'S'

# 1. shrink D from its end
Invoke-DP "select volume S`nshrink desired=$ShiftMB"
# 2. slide D, then recovery, right
if ($CrashTest) {
    & $exe move $disk $dPart.PartitionNumber --by "${ShiftMB}M" --journal $jnl --apply --crash-after 7 --yes --log $log
    if ($LASTEXITCODE -ne 99) { throw "expected simulated crash" }
    Write-Host "--- after simulated crash:"; PM list $disk
    PM resume --journal $jnl --apply --yes --log $log
} else {
    PM move $disk $dPart.PartitionNumber --by "${ShiftMB}M" --journal $jnl --apply --yes --log $log
}
PM move $disk $recov.PartitionNumber --by "${ShiftMB}M" --journal $jnl --apply --yes --log $log
# 3. extend C into the freed space
Invoke-DP "select volume R`nextend"
PM list $disk

# verify
Start-Sleep 2
$after = Get-ChildItem S:\data,R:\data -File | Get-FileHash | Select-Object Path,Hash
$diff = Compare-Object $before $after -Property Path,Hash
foreach ($d in 'R','S') { chkdsk "${d}:" | Select-String 'Windows has scanned|found no problems|問題は見つかりませんでした|errors|エラー' }
Get-Volume -DriveLetter R,S | Format-Table DriveLetter,FileSystemLabel,@{n='SizeMB';e={[int]($_.Size/1MB)}} -Auto
if ($diff) { $diff; throw "HASH MISMATCH" }
Write-Host "PASS: all $($after.Count) files intact"
