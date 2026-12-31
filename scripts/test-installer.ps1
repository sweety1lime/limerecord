# Installs LimeRecord for this user, updates it while it runs, uninstalls it and checks each step.
# Refuses to run where LimeRecord is installed or has been used.
param([string]$Setup)

$ErrorActionPreference = "Stop"
if (-not $Setup) {
    $Setup = (Get-ChildItem (Join-Path $PSScriptRoot "..\target\LimeRecord-*-setup.exe") | Sort-Object LastWriteTime | Select-Object -Last 1).FullName
}
$folder = "$env:LOCALAPPDATA\Programs\LimeRecord"
$key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LimeRecord"
$run = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$shortcut = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\LimeRecord.lnk"
$data = "$env:APPDATA\LimeRecord", "$env:LOCALAPPDATA\LimeRecord", "$env:LOCALAPPDATA\limerecord.window"

foreach ($path in @($folder, $key, $shortcut) + $data) {
    if (Test-Path $path) { throw "LimeRecord is in use here: $path" }
}

Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Recorder {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowW(string name, string title);
    [DllImport("user32.dll")]
    static extern IntPtr SendMessageW(IntPtr window, uint message, IntPtr first, IntPtr second);
    [DllImport("user32.dll")]
    static extern bool PostMessageW(IntPtr window, uint message, IntPtr first, IntPtr second);
    public static bool HasWindow { get { return FindWindowW("Tauri Window", "LimeRecord") != IntPtr.Zero; } }
    static IntPtr Window { get { return FindWindowW("LimeRecord", null); } }
    // The bits of `State` in crates/common/src/recorder.rs. The first one says that it runs.
    public static int State { get { return (int)SendMessageW(Window, 0x8005, IntPtr.Zero, IntPtr.Zero); } }
    public static void Close() { PostMessageW(Window, 0x10, IntPtr.Zero, IntPtr.Zero); }
}
'@

function Assert([bool]$Holds, [string]$What) {
    if (-not $Holds) { throw "failed: $What" }
    Write-Host "ok: $What"
}

function Wait-Until([scriptblock]$Condition, [int]$Seconds) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (-not (& $Condition) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 200 }
    [bool](& $Condition)
}

# Start-Process -Wait would also wait for the recorder that the installer starts.
function Invoke-Setup([string]$Program, [string[]]$Arguments) {
    $process = Start-Process $Program -ArgumentList $Arguments -PassThru
    $null = $process.Handle
    if (-not $process.WaitForExit(120000)) { throw "$Program does not end" }
    $process.ExitCode
}

New-Item -ItemType Directory $data[0] | Out-Null
# As text for the parser: no sound from this computer and no replay that writes to the disk.
"[audio]`nmicrophone = false`n[sounds]`nenabled = false`n[replay]`nminutes = 1.0" |
    Out-File -Encoding ascii "$($data[0])\settings.toml"
try {
    Assert ((Invoke-Setup $Setup "/S") -eq 0) "it installs"
    Assert (Test-Path $shortcut) "the start menu has it"
    Assert ((Get-ItemProperty $key).DisplayName -eq "LimeRecord") "Windows lists it"
    & "$folder\ffmpeg.exe" -v error -f lavfi -i "color=duration=0.1" -f null -
    Assert ($LASTEXITCODE -eq 0) "FFmpeg finds its libraries"

    Start-Process "$folder\limerecord.exe"
    Assert (Wait-Until { [Recorder]::State -band 1 } 20) "the recorder runs"
    Start-Process "$folder\limerecord-window.exe"
    Assert (Wait-Until { [Recorder]::HasWindow } 30) "the window opens"
    $window = (Get-Process limerecord-window | Sort-Object StartTime | Select-Object -First 1).Id
    $first = (Get-Process limerecord | Sort-Object StartTime | Select-Object -First 1).Id

    Assert ((Invoke-Setup $Setup "/S", "/WINDOW") -eq 0) "it updates while it runs"
    Assert (-not (Get-Process -Id $first -ErrorAction SilentlyContinue)) "the old recorder is gone"
    Assert (-not (Get-Process -Id $window -ErrorAction SilentlyContinue)) "the old window is gone"
    Assert (Wait-Until { [Recorder]::HasWindow } 30) "the window opens again"
    Assert (Wait-Until { [Recorder]::State -band 1 } 20) "the recorder runs again"

    Set-ItemProperty $run LimeRecord "`"$folder\limerecord.exe`""
    # With _?= it does not copy itself elsewhere first, so its end can be waited for.
    Assert ((Invoke-Setup "$folder\uninstall.exe" "/S", "_?=$folder") -eq 0) "it uninstalls while it runs"
    Assert (-not (Get-Process limerecord -ErrorAction SilentlyContinue)) "nothing runs"
    Assert ((Get-ChildItem $folder).Name -eq "uninstall.exe") "its files are gone"
    Assert (-not (Test-Path $shortcut) -and -not (Test-Path $key)) "Windows has forgotten it"
    Assert (-not (Get-ItemProperty $run).PSObject.Properties["LimeRecord"]) "it no longer starts with Windows"
    Assert (Test-Path "$($data[0])\settings.toml") "the settings are kept"
}
catch {
    if (Test-Path "$($data[1])\log.txt") { Get-Content "$($data[1])\log.txt" -Encoding UTF8 | Write-Host }
    throw
}
finally {
    [Recorder]::Close()
    $null = Wait-Until { -not (Get-Process limerecord -ErrorAction SilentlyContinue) } 10
    if (Test-Path "$folder\uninstall.exe") { $null = Invoke-Setup "$folder\uninstall.exe" "/S", "_?=$folder" }
    foreach ($path in @($folder) + $data) {
        # The processes of WebView2 end a little later than the window.
        $null = Wait-Until { Remove-Item -Recurse -Force $path -ErrorAction SilentlyContinue; -not (Test-Path $path) } 15
    }
}
