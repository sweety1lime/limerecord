# Downloads a shared LGPL build of FFmpeg from BtbN/FFmpeg-Builds into deps/ffmpeg:
# bin/ holds the DLLs, include/ the headers, lib/ the import libraries for the MSVC linker.
param(
    [string]$Destination = (Join-Path $PSScriptRoot "..\deps\ffmpeg")
)

$ErrorActionPreference = "Stop"
# Without this, Windows PowerShell 5.1 redraws the progress bar for every chunk and downloads several times slower.
$ProgressPreference = "SilentlyContinue"

# The build LimeRecord is tested with. Builds of single days are deleted after two weeks, those of
# the last day of a month after two years.
$tested = "autobuild-2026-12-31-12-43/ffmpeg-n9.1-70-g8012bd6348-win64-lgpl-shared-9.1"
$hash = "C673EE8C24B61FCBBD7DBA23E7F18A30DD4087F995C728B647AD2E4F2FAAB6BB"
# Newer fixes for the same version. It is missing for up to an hour while it is being renewed.
$latest = "latest/ffmpeg-n9.1-latest-win64-lgpl-shared-9.1"

$staging = Join-Path ([System.IO.Path]::GetTempPath()) ("limerecord-ffmpeg-" + [guid]::NewGuid())
$zip = Join-Path $staging "ffmpeg.zip"

function Get-Build([string]$Build) {
    $url = "https://github.com/BtbN/FFmpeg-Builds/releases/download/$Build.zip"
    Write-Host "Downloading $url"
    Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
}

New-Item -ItemType Directory $staging | Out-Null
try {
    try {
        Get-Build $tested
        if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $hash) { throw "this is not the build that was tested" }
    }
    catch [System.Net.WebException] {
        Write-Host "The tested build is not to be had: $($_.Exception.Message)"
        Get-Build $latest
    }
    Write-Host ("SHA-256: " + (Get-FileHash $zip -Algorithm SHA256).Hash)
    Expand-Archive -Path $zip -DestinationPath $staging

    if (Test-Path $Destination) {
        Remove-Item -Recurse -Force $Destination
    }
    New-Item -ItemType Directory -Force (Split-Path $Destination) | Out-Null
    Move-Item (Get-ChildItem $staging -Directory).FullName $Destination
    Write-Host "FFmpeg is in $((Resolve-Path $Destination).Path)"
}
finally {
    Remove-Item -Recurse -Force $staging
}
