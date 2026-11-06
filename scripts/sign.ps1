# Sign files through SignPath (OSS tier) and replace each with its signed copy.
# One file goes up as-is; several go up in a single zip so one signing request
# covers them (the artifact configuration on the SignPath side decides which
# members get signed — see docs\signing.md for the one-time project setup).
#
#   pwsh -File scripts\sign.ps1 -File a.exe, b.exe
#
# Requires the SignPath PowerShell module (`Install-Module SignPath -Scope
# CurrentUser`) and these environment variables:
#   SIGNPATH_ORGANIZATION_ID   your SignPath organization GUID        (required)
#   SIGNPATH_API_TOKEN         an API token of a user allowed to sign (required)
#   SIGNPATH_PROJECT_SLUG      project slug          (default: disk-manage)
#   SIGNPATH_POLICY_SLUG       signing policy slug   (default: release-signing)
#   SIGNPATH_ARTIFACT_CONFIG_SLUG  artifact configuration (optional: the
#                              project's default is used when unset)
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string[]]$File
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

foreach ($e in 'SIGNPATH_ORGANIZATION_ID', 'SIGNPATH_API_TOKEN') {
    if (-not (Get-Item "Env:$e" -ErrorAction SilentlyContinue)) { throw "set `$env:$e first (see docs\signing.md)" }
}
if (-not (Get-Module -ListAvailable SignPath)) { throw 'the SignPath module is missing (Install-Module SignPath -Scope CurrentUser)' }
Import-Module SignPath

$File = $File | ForEach-Object { (Resolve-Path -LiteralPath $_).Path }
foreach ($f in $File) { if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "missing: $f" } }

$req = @{
    OrganizationId    = $env:SIGNPATH_ORGANIZATION_ID
    ApiToken          = $env:SIGNPATH_API_TOKEN
    ProjectSlug       = if ($env:SIGNPATH_PROJECT_SLUG) { $env:SIGNPATH_PROJECT_SLUG } else { 'disk-manage' }
    SigningPolicySlug = if ($env:SIGNPATH_POLICY_SLUG) { $env:SIGNPATH_POLICY_SLUG } else { 'release-signing' }
}
if ($env:SIGNPATH_ARTIFACT_CONFIG_SLUG) { $req.ArtifactConfigurationSlug = $env:SIGNPATH_ARTIFACT_CONFIG_SLUG }

$stamp = [Guid]::NewGuid().ToString('N')
$work = Join-Path $env:TEMP "signpath-$stamp"
New-Item -ItemType Directory $work | Out-Null
try {
    if ($File.Count -gt 1) {
        $artifact = Join-Path $work 'submit.zip'
        Compress-Archive -Path $File -DestinationPath $artifact
    } else {
        $artifact = $File[0]
    }
    $signed = Join-Path $work ('signed' + [IO.Path]::GetExtension($artifact))
    Write-Host "submitting $($File.Count) file(s) to SignPath ($($req.ProjectSlug)/$($req.SigningPolicySlug))..."
    Submit-SigningRequest @req -InputArtifactPath $artifact -OutputArtifactPath $signed -WaitForCompletion | Out-Null

    if ($File.Count -gt 1) {
        $out = Join-Path $work 'signed'
        Expand-Archive -LiteralPath $signed -DestinationPath $out
        $got = Get-ChildItem -Recurse -File $out
        foreach ($f in $File) {
            $s = @($got | Where-Object Name -eq (Split-Path -Leaf $f))
            if ($s.Count -ne 1) { throw "the signed artifact holds no unique copy of $(Split-Path -Leaf $f) ($($s.Count) found)" }
            Copy-Item -Force -LiteralPath $s[0].FullName -Destination $f
        }
    } else {
        Copy-Item -Force -LiteralPath $signed -Destination $File[0]
    }
    Write-Host "signed: $($File -join ', ')"
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
