# The update-manifest signing keys (gui/src/update.rs), the scheme Sakura Input's updater
# uses: ECDSA P-256, an `active` key that signs releases and a `standby` key pinned next to
# it so a lost active key does not strand every installed GUI. Each private key is a PKCS#8
# blob protected with DPAPI for the current Windows user, outside the repo in
# %LOCALAPPDATA%\disk-manage-release\ (update-signing-key.dpapi = active,
# update-signing-standby.dpapi = standby). Back both up with -Export. The public halves are
# gui\update-signing\public-keys-v1.txt, compiled into the GUI.
#   pwsh -File scripts\update-key.ps1 -New [-Standby]            create a key (once); prints its keyring record
#   pwsh -File scripts\update-key.ps1 -Show [-Standby]           print the existing key's keyring record
#   pwsh -File scripts\update-key.ps1 -Export <file> [-Standby]  password-protected backup (asks twice)
#   pwsh -File scripts\update-key.ps1 -Import <file> [-Standby]  restore a backup for this Windows user
#   pwsh -File scripts\update-key.ps1 -Sign <release-manifest-v2.txt> -Keyring <public-keys-v1.txt> [-Standby]
#       (release.ps1) writes release-manifest-v2.sig next to the manifest; refuses unless the
#       manifest is canonical, the key is in the keyring with the manifest's epoch and a
#       sequence window holding it, and the signature verifies against the keyring's point
param(
    [switch]$New,
    [switch]$Show,
    [string]$Export,
    [string]$Import,
    [string]$Sign,
    [string]$Keyring,
    [switch]$Standby
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:LOCALAPPDATA 'disk-manage-release'
$role = if ($Standby) { 'standby' } else { 'active' }
$keyFile = Join-Path $dir $(if ($Standby) { 'update-signing-standby.dpapi' } else { 'update-signing-key.dpapi' })
$entropy = [Text.Encoding]::ASCII.GetBytes('disk-manage update-manifest signing key')
# the domains gui/src/update.rs uses: KEY_ID_DOMAIN, MANIFEST_DOMAIN || ALGORITHM_DOMAIN
$keyDomain = [Text.Encoding]::ASCII.GetBytes("disk-manage update key v1`0")
$sigDomain = [Text.Encoding]::ASCII.GetBytes("disk-manage update manifest v2`0ecdsa-p256-sha256-p1363`0")
$p1363 = [Security.Cryptography.DSASignatureFormat]::IeeeP1363FixedFieldConcatenation
$fields = 'schema', 'product', 'repository', 'channel', 'platform', 'trust_epoch', 'release_sequence', 'version', 'tag',
    'source_commit', 'asset_name', 'installer_url', 'sha256', 'size', 'authenticode', 'minimum_updater_version', 'expires_unix'

function Hex([byte[]]$b) { [Convert]::ToHexString($b).ToLowerInvariant() }
function Join2([byte[]]$a, [byte[]]$b) { $o = [byte[]]::new($a.Length + $b.Length); $a.CopyTo($o, 0); $b.CopyTo($o, $a.Length); $o }
function Sha([byte[]]$b) { [Security.Cryptography.SHA256]::HashData($b) }

function Save-Key([Security.Cryptography.ECDsa]$ec) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    $pk = $ec.ExportPkcs8PrivateKey()
    try {
        $blob = [Security.Cryptography.ProtectedData]::Protect($pk, $entropy, 'CurrentUser')
        # CREATE_NEW: never overwrite a key the keyring pins
        $fs = [IO.File]::Open($keyFile, 'CreateNew', 'Write', 'None')
        try { $fs.Write($blob, 0, $blob.Length); $fs.Flush($true) } finally { $fs.Dispose() }
    } finally { [Array]::Clear($pk) }
}

function Open-Key {
    if (-not (Test-Path -LiteralPath $keyFile)) {
        throw "no $role update signing key at $keyFile (create one with -New, or -Import a backup)"
    }
    $pk = [Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($keyFile), $entropy, 'CurrentUser')
    try {
        $ec = [Security.Cryptography.ECDsa]::Create()
        $n = 0
        $ec.ImportPkcs8PrivateKey($pk, [ref]$n)
        if ($n -ne $pk.Length) { throw 'the protected key has trailing bytes' }
        if ($ec.KeySize -ne 256) { throw 'the update signing key is not P-256' }
        $ec
    } finally { [Array]::Clear($pk) }
}

function Key-Record([Security.Cryptography.ECDsa]$ec) {
    $q = $ec.ExportParameters($false).Q
    [pscustomobject]@{ Id = (Hex (Sha (Join2 $keyDomain (Join2 $q.X $q.Y)))); X = (Hex $q.X); Y = (Hex $q.Y) }
}

function Record-Lines($r) {
    "key.N.id=$($r.Id)"
    "key.N.role=$role"
    "key.N.x=$($r.X)"
    "key.N.y=$($r.Y)"
    'key.N.trust_epoch=1'
    'key.N.not_before_sequence=1'
    'key.N.not_after_sequence=18446744073709551615'
}

function Read-Lines([string]$path, [int]$max) {
    $b = [IO.File]::ReadAllBytes([IO.Path]::GetFullPath($path))
    if ($b.Length -lt 4 -or $b.Length -gt $max -or $b[0] -eq 0xef) { throw "$path`: empty, too large or has a BOM" }
    foreach ($c in $b) { if ($c -gt 0x7e -or ($c -lt 0x20 -and $c -ne 0x0a)) { throw "$path`: not plain ASCII LF text" } }
    $t = [Text.Encoding]::ASCII.GetString($b)
    if ($t -cnotmatch '\A(?:[a-z0-9_.]+=[^\n]+\n)+\z') { throw "$path`: not key=value lines with one terminal LF" }
    , ($t.Substring(0, $t.Length - 1).Split("`n") | ForEach-Object {
            $k, $v = $_.Split('=', 2)
            if ($v.Trim() -cne $v) { throw "$path`: padded value in $k" }
            [pscustomobject]@{ K = $k; V = $v }
        })
}

function Read-Keyring([string]$path) {
    $ls = Read-Lines $path 16384
    if ($ls.Count -lt 2 -or $ls[0].K -cne 'schema' -or $ls[0].V -cne '1' -or $ls[1].K -cne 'key_count' -or $ls[1].V -cnotmatch '^[1-9][0-9]?$') { throw "$path`: bad keyring header" }
    $count = [int]$ls[1].V
    if ($ls.Count -ne 2 + 7 * $count) { throw "$path`: key_count does not match the records" }
    $names = 'id', 'role', 'x', 'y', 'trust_epoch', 'not_before_sequence', 'not_after_sequence'
    for ($i = 0; $i -lt $count; $i++) {
        $r = [ordered]@{}
        for ($j = 0; $j -lt 7; $j++) {
            $l = $ls[2 + 7 * $i + $j]
            if ($l.K -cne "key.$i.$($names[$j])") { throw "$path`: record $i out of order at $($l.K)" }
            $r[$names[$j]] = $l.V
        }
        if ($r.id -cnotmatch '^[0-9a-f]{64}$' -or $r.x -cnotmatch '^[0-9a-f]{64}$' -or $r.y -cnotmatch '^[0-9a-f]{64}$' -or
            $r.role -cnotin 'active', 'standby', 'retired', 'revoked' -or $r.trust_epoch -cnotmatch '^[1-9][0-9]*$' -or
            $r.not_before_sequence -cnotmatch '^[1-9][0-9]*$' -or $r.not_after_sequence -cnotmatch '^[1-9][0-9]*$' -or
            [UInt64]$r.not_after_sequence -lt [UInt64]$r.not_before_sequence) { throw "$path`: record $i is malformed" }
        $id = Hex (Sha (Join2 $keyDomain (Join2 ([Convert]::FromHexString($r.x)) ([Convert]::FromHexString($r.y)))))
        if ($id -cne $r.id) { throw "$path`: record $i's id does not match its point" }
        [pscustomobject]$r
    }
}

function Read-Manifest([string]$path) {
    $ls = Read-Lines $path 4096
    if ($ls.Count -ne $fields.Count) { throw "$path`: not the $($fields.Count) manifest fields" }
    $m = [ordered]@{}
    for ($i = 0; $i -lt $fields.Count; $i++) {
        if ($ls[$i].K -cne $fields[$i]) { throw "$path`: field $i is $($ls[$i].K), not $($fields[$i])" }
        $m[$fields[$i]] = $ls[$i].V
    }
    if ($m.trust_epoch -cnotmatch '^[1-9][0-9]*$' -or $m.release_sequence -cnotmatch '^[1-9][0-9]*$') { throw "$path`: bad trust_epoch or release_sequence" }
    $m
}

function Read-Password([string]$prompt) {
    $s = Read-Host -AsSecureString $prompt
    [Net.NetworkCredential]::new('', $s).Password
}

if ($New) {
    if (Test-Path -LiteralPath $keyFile) { throw "$keyFile exists: a pinned key is never replaced (rotate by adding one to the keyring)" }
    $ec = [Security.Cryptography.ECDsa]::Create([Security.Cryptography.ECCurve+NamedCurves]::nistP256)
    Save-Key $ec
    "created $keyFile ($role)"
    'add this record to gui\update-signing\public-keys-v1.txt (N = the next index, bump key_count):'
    Record-Lines (Key-Record $ec)
    "then back it up: pwsh -File scripts\update-key.ps1 -Export <file>$(if ($Standby) { ' -Standby' })"
} elseif ($Show) {
    Record-Lines (Key-Record (Open-Key))
} elseif ($Export) {
    $ec = Open-Key
    $p1 = Read-Password "backup password ($role key)"
    $p2 = Read-Password 'again'
    if ($p1 -ne $p2) { throw 'the passwords differ' }
    if ($p1.Length -lt 12) { throw 'use at least 12 characters' }
    $pb = [Security.Cryptography.PbeParameters]::new('Aes256Cbc', 'SHA256', 600000)
    $fs = [IO.File]::Open([IO.Path]::GetFullPath($Export), 'CreateNew', 'Write', 'None')
    try { $b = $ec.ExportEncryptedPkcs8PrivateKey($p1, $pb); $fs.Write($b, 0, $b.Length) } finally { $fs.Dispose() }
    "wrote $Export ($role $((Key-Record $ec).Id)); keep it and the password apart, off this PC"
} elseif ($Import) {
    if (Test-Path -LiteralPath $keyFile) { throw "$keyFile exists" }
    $ec = [Security.Cryptography.ECDsa]::Create()
    $n = 0
    $ec.ImportEncryptedPkcs8PrivateKey((Read-Password "backup password ($role key)"), [IO.File]::ReadAllBytes($Import), [ref]$n)
    if ($ec.KeySize -ne 256) { throw 'the backup is not a P-256 key' }
    Save-Key $ec
    "imported $role $((Key-Record $ec).Id) into $keyFile"
} elseif ($Sign) {
    if (-not $Keyring) { throw '-Sign needs -Keyring <gui\update-signing\public-keys-v1.txt>' }
    $path = [IO.Path]::GetFullPath($Sign)
    $m = Read-Manifest $path
    $ec = Open-Key
    $me = Key-Record $ec
    $rec = @(Read-Keyring $Keyring | Where-Object { $_.id -ceq $me.Id })
    if ($rec.Count -ne 1) { throw "the $role key $($me.Id) is not in ${Keyring}: the GUI would refuse this manifest" }
    $rec = $rec[0]
    if ($rec.role -cnotin 'active', 'standby') { throw "the keyring lists $($me.Id) as $($rec.role)" }
    if ($m.trust_epoch -cne $rec.trust_epoch -or [UInt64]$m.release_sequence -lt [UInt64]$rec.not_before_sequence -or
        [UInt64]$m.release_sequence -gt [UInt64]$rec.not_after_sequence) { throw "release_sequence $($m.release_sequence) / epoch $($m.trust_epoch) is outside the key's window" }
    $bytes = [IO.File]::ReadAllBytes($path)
    $digest = Sha (Join2 $sigDomain $bytes)
    $sig = $ec.SignHash($digest, $p1363)
    if ($sig.Length -ne 64) { throw 'the signature is not P1363 r || s' }
    # verify the way the GUI will: the keyring's public point only
    $pub = [Security.Cryptography.ECParameters]::new()
    $pub.Curve = [Security.Cryptography.ECCurve+NamedCurves]::nistP256
    $pub.Q = [Security.Cryptography.ECPoint]@{ X = [Convert]::FromHexString($rec.x); Y = [Convert]::FromHexString($rec.y) }
    if (-not [Security.Cryptography.ECDsa]::Create($pub).VerifyHash($digest, $sig, $p1363)) { throw 'the manifest signature does not verify against the keyring' }
    $envelope = "schema=1`nalgorithm=ecdsa-p256-sha256-p1363`nmanifest_sha256=$(Hex (Sha $bytes))`nsignature_count=1`nsignature.0=$($me.Id):$(Hex $sig)`n"
    $out = Join-Path (Split-Path -Parent $path) 'release-manifest-v2.sig'
    $tmp = "$out.$PID.tmp"
    try { [IO.File]::WriteAllText($tmp, $envelope, [Text.Encoding]::ASCII); [IO.File]::Move($tmp, $out, $true) }
    finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
    "signed $Sign with the $role key $($me.Id)"
} else {
    throw 'use -New, -Show, -Export <file>, -Import <file> or -Sign <manifest> -Keyring <keyring> (each with -Standby for the standby key)'
}
