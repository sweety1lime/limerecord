# Builds both programs and packs them into target\LimeRecord-<version>-setup.exe.
param(
    # Pack what has been built already.
    [switch]$SkipBuild,
    # Pack in seconds instead of minutes, into a file twice as large. For trying things out.
    [switch]$Fast
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$root = Split-Path $PSScriptRoot
$release = Join-Path $root "target\release"
$work = Join-Path $root "target\installer"
$files = Join-Path $work "files"
$tools = Join-Path $root "deps\installer"
$utf8 = New-Object System.Text.UTF8Encoding $true

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program ended with code $LASTEXITCODE" }
}

function Get-Tools {
    New-Item -ItemType Directory -Force $tools | Out-Null
    $nsis = Join-Path $tools "nsis-3.11"
    if (-not (Test-Path "$nsis\makensis.exe")) {
        $zip = Join-Path $tools "nsis.zip"
        # The copy that Tauri keeps: SourceForge sends scripts to a page with a mirror.
        Invoke-WebRequest -UseBasicParsing -OutFile $zip "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.11/nsis-3.11.zip"
        if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne "C7D27F780DDB6CFFB4730138CD1591E841F4B7EDB155856901CDF5F214394FA1") {
            throw "nsis.zip is not the file it should be"
        }
        Expand-Archive $zip $tools
        Remove-Item $zip
    }
    # Microsoft's own installer of WebView2; it is renewed now and then, so its signature counts.
    $webview = Join-Path $tools "MicrosoftEdgeWebview2Setup.exe"
    if (-not (Test-Path $webview)) {
        Invoke-WebRequest -UseBasicParsing -OutFile $webview "https://go.microsoft.com/fwlink/p/?LinkId=2124703"
    }
    $signature = Get-AuthenticodeSignature $webview
    if ($signature.Status -ne "Valid" -or $signature.SignerCertificate.Subject -notlike "*O=Microsoft Corporation*") {
        Remove-Item $webview
        throw "the installer of WebView2 is not signed by Microsoft"
    }
    return "$nsis\makensis.exe", $webview
}

# The licences of the Rust libraries inside the programs ask to be passed on with them.
function Get-Licenses($Metadata) {
    $tree = cargo tree --manifest-path "$root\Cargo.toml" -p limerecord -p limerecord-window -e normal --target x86_64-pc-windows-msvc --prefix none --format "{p}" --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo tree failed" }
    $used = $tree | Where-Object { $_ } | ForEach-Object { ($_ -split " ")[0, 1] -join " " } | Sort-Object -Unique
    foreach ($package in $Metadata.packages | Sort-Object name, version) {
        if (-not $package.source -or $used -notcontains "$($package.name) v$($package.version)") { continue }
        "=" * 80
        "$($package.name) $($package.version), $($package.license)"
        $package.repository
        ""
        Get-ChildItem (Split-Path $package.manifest_path) -File |
            Where-Object { $_.Name -match "^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)" } |
            ForEach-Object { [System.IO.File]::ReadAllText($_.FullName).Trim(); "" }
    }
}

Push-Location $root
try {
    if (-not $SkipBuild) {
        Invoke-Checked cargo @("build", "--release", "--locked", "-p", "limerecord", "-p", "limerecord-window")
    }
    [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
    $metadata = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object { $_.name -eq "limerecord" }).version
    $makensis, $webview = Get-Tools

    if (Test-Path $work) { Remove-Item -Recurse -Force $work }
    New-Item -ItemType Directory $files | Out-Null
    $ffmpeg = if ($env:FFMPEG_DIR) { $env:FFMPEG_DIR } else { Join-Path $root "deps\ffmpeg" }
    Copy-Item "$release\limerecord.exe", "$release\limerecord-window.exe" $files
    Copy-Item "$ffmpeg\bin\*.dll", "$ffmpeg\bin\ffmpeg.exe", "$ffmpeg\bin\ffprobe.exe" $files
    Copy-Item "$root\LICENSE" "$files\LICENSE.txt"
    Copy-Item "$ffmpeg\LICENSE.txt" "$files\LICENSE-FFmpeg.txt"
    # The fonts are inside the window, and their licences have to go with them.
    foreach ($font in Get-ChildItem "$root\crates\window\ui\fonts\*-LICENSE.txt") {
        Copy-Item $font.FullName "$files\LICENSE-$($font.Name -replace '-LICENSE')"
    }
    [System.IO.File]::WriteAllLines("$files\LICENSES-libraries.txt", [string[]](Get-Licenses $metadata), $utf8)

    # A computer without the Visual C++ redistributable would not start such a program, and the ones
    # it is built on have it.
    foreach ($program in "limerecord.exe", "limerecord-window.exe") {
        $text = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes("$files\$program"))
        if ($text -match "(VCRUNTIME|MSVCP)140\w*\.dll") { throw "$program needs $($Matches[0])" }
    }

    $remove = Get-ChildItem $files -File | ForEach-Object { "Delete `"`$INSTDIR\$($_.Name)`"" }
    [System.IO.File]::WriteAllLines("$work\remove.nsh", [string[]]$remove, $utf8)

    $out = Join-Path $root "target\LimeRecord-$version-setup.exe"
    $compressor = if ($Fast) { "zlib" } else { "/SOLID lzma" }
    Invoke-Checked $makensis @(
        "/V2", "/WX", "/XSetCompressor $compressor", "/INPUTCHARSET", "UTF8",
        "/DVERSION=$version", "/DOUT=$out", "/DFILES=$files", "/DREMOVE=$work\remove.nsh",
        "/DWEBVIEW2=$webview", "/DICON=$root\crates\window\icons\icon.ico",
        "$root\installer\limerecord.nsi"
    )
    Write-Host ("{0}, {1:N0} MB" -f $out, ((Get-Item $out).Length / 1MB))
}
finally {
    Pop-Location
}
