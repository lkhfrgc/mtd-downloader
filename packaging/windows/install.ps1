param(
    [switch]$Silent,
    [string]$Installer = ""
)

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

if (-not $Installer) {
    $Installer = Join-Path $here "..\..\dist\MTD-Setup-2.2.0-x64.exe"
}
$source = (Resolve-Path -LiteralPath $Installer).Path
$tempDir = [System.IO.Path]::GetTempPath()
$staged = Join-Path $tempDir ("MTD-Setup-" + [Guid]::NewGuid().ToString("N") + ".exe")

# NSIS needs to extract itself. Workspace folders with a "deny delete"
# ACL make it exit with code 2, so run the unchanged installer from a
# normal per-user temp directory.
Copy-Item -LiteralPath $source -Destination $staged -Force
$code = 1
try {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $staged
    $psi.Arguments = if ($Silent) { "/S" } else { "" }
    $psi.WorkingDirectory = $tempDir
    $psi.UseShellExecute = $false
    $process = [System.Diagnostics.Process]::Start($psi)
    $process.WaitForExit()
    $code = $process.ExitCode
} finally {
    Remove-Item -LiteralPath $staged -Force -ErrorAction SilentlyContinue
}

if ($code -ne 0) {
    throw "MTD installer failed with exit code $code."
}
if ($Silent) {
    Write-Output "MTD installed to $env:LOCALAPPDATA\Programs\MTD."
}
