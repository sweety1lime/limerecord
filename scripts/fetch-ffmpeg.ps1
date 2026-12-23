# Downloads a shared LGPL build of FFmpeg from BtbN/FFmpeg-Builds into deps/ffmpeg:
# bin/ holds the DLLs, include/ the headers, lib/ the import libraries for the MSVC linker.
param(
    [string]$Branch = "9.1",
    [string]$Destination = (Join-Path $PSScriptRoot "..\deps\ffmpeg")
)

$ErrorActionPreference = "Stop"
# Without this, Windows PowerShell 5.1 redraws the progress bar for every chunk and downloads several times slower.
$ProgressPreference = "SilentlyContinue"

$name = "ffmpeg-n$Branch-latest-win64-lgpl-shared-$Branch"
$url = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/$name.zip"
$staging = Join-Path ([System.IO.Path]::GetTempPath()) ("limerecord-ffmpeg-" + [guid]::NewGuid())

New-Item -ItemType Directory $staging | Out-Null
try {
    $zip = Join-Path $staging "$name.zip"
    Write-Host "Downloading $url"
    Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
    Write-Host ("SHA-256: " + (Get-FileHash $zip -Algorithm SHA256).Hash)
    Expand-Archive -Path $zip -DestinationPath $staging

    if (Test-Path $Destination) {
        Remove-Item -Recurse -Force $Destination
    }
    New-Item -ItemType Directory -Force (Split-Path $Destination) | Out-Null
    Move-Item (Join-Path $staging $name) $Destination
    Write-Host "FFmpeg is in $((Resolve-Path $Destination).Path)"
}
finally {
    Remove-Item -Recurse -Force $staging
}
