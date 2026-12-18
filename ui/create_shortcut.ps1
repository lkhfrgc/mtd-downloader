# Recreate desktop and Start Menu shortcuts for the downloader UI.
# Run: powershell -NoProfile -ExecutionPolicy Bypass -File "create_shortcut.ps1"
# Kept ASCII-only so Windows PowerShell 5.1 (ANSI script decoding) cannot mangle it.

$ErrorActionPreference = "Stop"
$uiDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$gui = Join-Path $uiDir "downloader_gui.py"
if (-not (Test-Path $gui)) { throw "UI file not found: $gui" }

$pythonw = (Get-Command pythonw.exe -ErrorAction Stop).Source
$shell = New-Object -ComObject WScript.Shell
# "duo xian cheng xia zai qi" (multithread downloader) via code points.
$appName = (-join @(
    [char]0x591A, [char]0x7EBF, [char]0x7A0B,
    [char]0x4E0B, [char]0x8F7D, [char]0x5668
)) + ".lnk"

function New-Shortcut([string]$Path) {
    $shortcut = $shell.CreateShortcut($Path)
    $shortcut.TargetPath = $pythonw
    $shortcut.Arguments = '"' + $gui + '"'
    $shortcut.WorkingDirectory = $uiDir
    $shortcut.IconLocation = "$env:SystemRoot\System32\shell32.dll,12"
    $shortcut.Description = "Multithread resumable downloader UI"
    $shortcut.Save()
    Write-Output ("Created: " + $Path)
}

$desktop = [Environment]::GetFolderPath("Desktop")
$programs = [Environment]::GetFolderPath("Programs")
New-Shortcut (Join-Path $desktop $appName)
New-Shortcut (Join-Path $programs $appName)
