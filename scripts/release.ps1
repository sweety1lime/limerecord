# Signs the installer that GitHub has built and tested, and publishes it. GitHub runs this for a tag.
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$Folder,
    # Only sign and show the notes.
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
$version = $Tag -replace "^v"
$setup = Join-Path $Folder "LimeRecord-$version-setup.exe"
# Installed copies look for the file under the name that belongs to the tag.
if (-not (Test-Path $setup)) { throw "the tag is $Tag, but the installer is $((Get-ChildItem $Folder).Name)" }

# What is new: the part of CHANGELOG.md for this version.
$changes = [IO.File]::ReadAllText((Resolve-Path (Join-Path $PSScriptRoot "..\CHANGELOG.md"))) -replace "`r"
if ($changes -notmatch "(?sm)^## $([regex]::Escape($version))\b[^`n]*`n(.+?)(?=^## |\z)") { throw "CHANGELOG.md says nothing about $version" }
$notes = Join-Path $Folder "notes.md"
[IO.File]::WriteAllText((Join-Path (Resolve-Path $Folder) "notes.md"), $Matches[1].Trim() + "`n")

& (Join-Path $PSScriptRoot "sign-update.ps1") -Setup $setup
if ($DryRun) {
    [IO.File]::ReadAllText((Resolve-Path $notes))
    exit
}
# Until all files are there the release is a draft, which nobody else sees.
gh release create $Tag $setup (Join-Path $Folder "update.txt") --verify-tag --title "LimeRecord $version" --notes-file $notes
if ($LASTEXITCODE -ne 0) { throw "gh ended with code $LASTEXITCODE" }
