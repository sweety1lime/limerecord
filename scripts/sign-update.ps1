# Writes update.txt, by which installed copies learn of a new version: the signature in the first
# line, and in the second what is signed. The key comes from the variable LIMERECORD_UPDATE_KEY.
# With -NewKey it makes a key instead, and shows the public part for crates/window/update-key.txt.
param(
    [string]$Setup,
    # Where to put the new key. It never belongs into the repository.
    [string]$NewKey
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Core
$private = [Security.Cryptography.CngKeyBlobFormat]::Pkcs8PrivateBlob

function Format-Hex([byte[]]$Bytes) {
    [BitConverter]::ToString($Bytes).Replace("-", "").ToLowerInvariant()
}

# The two coordinates, without the header in front of them.
function Get-PublicPart($Key) {
    $blob = $Key.Export([Security.Cryptography.CngKeyBlobFormat]::EccPublicBlob)
    Format-Hex $blob[8..71]
}

if ($NewKey) {
    if (Test-Path $NewKey) { throw "$NewKey is there already, and without it no update can be signed" }
    $how = New-Object Security.Cryptography.CngKeyCreationParameters
    $how.ExportPolicy = [Security.Cryptography.CngExportPolicies]::AllowPlaintextExport
    # Without a name it does not stay in the key store of Windows.
    $key = [Security.Cryptography.CngKey]::Create([Security.Cryptography.CngAlgorithm]::ECDsaP256, [NullString]::Value, $how)
    [IO.File]::WriteAllText($NewKey, [Convert]::ToBase64String($key.Export($private)))
    Get-PublicPart $key
    exit
}

if (-not $env:LIMERECORD_UPDATE_KEY) { throw "LIMERECORD_UPDATE_KEY is not set" }
$file = Get-Item $Setup
if ($file.Name -notmatch "^LimeRecord-(\d+\.\d+\.\d+)-setup\.exe$") { throw "what version is $($file.Name)?" }
$key = [Security.Cryptography.CngKey]::Import([Convert]::FromBase64String($env:LIMERECORD_UPDATE_KEY), $private)
$public = if ($env:LIMERECORD_PUBLIC_KEY) { $env:LIMERECORD_PUBLIC_KEY } else {
    (Get-Content (Join-Path $PSScriptRoot "..\crates\window\update-key.txt") -Raw).Trim()
}
if ((Get-PublicPart $key) -ne $public) { throw "installed copies would not accept this key" }

$hash = (Get-FileHash $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
$words = '{{"version":"{0}","size":{1},"sha256":"{2}"}}' -f $Matches[1], $file.Length, $hash
$signer = New-Object Security.Cryptography.ECDsaCng $key
$signer.HashAlgorithm = [Security.Cryptography.CngAlgorithm]::Sha256
$signature = Format-Hex $signer.SignData([Text.Encoding]::ASCII.GetBytes($words))
$out = Join-Path $file.DirectoryName "update.txt"
[IO.File]::WriteAllText($out, "$signature`n$words`n")
Write-Host "$out for version $($Matches[1])"
