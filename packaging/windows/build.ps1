param(
    [Parameter(Mandatory = $true)]
    [string]$AppExe,
    [string]$BridgeExe = "",
    [string]$ExtensionDir = "",
    [string]$Output = ""
)

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = (Resolve-Path (Join-Path $here "..\..")).Path

function Get-RelativePath([string]$FromDirectory, [string]$ToPath) {
    $base = New-Object System.Uri(($FromDirectory.TrimEnd('\') + '\'))
    $target = New-Object System.Uri($ToPath)
    if ($base.Scheme -ne $target.Scheme -or $base.Host -ne $target.Host) {
        return $ToPath
    }
    return [System.Uri]::UnescapeDataString($base.MakeRelativeUri($target).ToString()).Replace('/', '\')
}

if (-not $Output) {
    $Output = Join-Path $repo "dist\MTD-Setup-2.1.0-x64.exe"
}
$resolvedExe = (Resolve-Path -LiteralPath $AppExe).Path
if (-not $BridgeExe) {
    $BridgeExe = Join-Path (Split-Path -Parent $resolvedExe) "mtd-bridge.exe"
}
if (-not (Test-Path -LiteralPath $BridgeExe)) {
    throw "mtd-bridge.exe not found next to the desktop app. Build it first or pass -BridgeExe."
}
$resolvedBridge = (Resolve-Path -LiteralPath $BridgeExe).Path
if (-not $ExtensionDir) {
    $ExtensionDir = Join-Path $repo "extension"
}
if (-not (Test-Path -LiteralPath (Join-Path $ExtensionDir "manifest.json"))) {
    throw "The browser extension directory is missing manifest.json."
}
$resolvedExtension = (Resolve-Path -LiteralPath $ExtensionDir).Path

$candidates = @()
if ($env:MTD_MAKENSIS) { $candidates += $env:MTD_MAKENSIS }
if ($env:LOCALAPPDATA) {
    $candidates += (Join-Path $env:LOCALAPPDATA "tauri\NSIS-3.13\Bin\makensis.exe")
}
$candidates += "makensis.exe"

$makensis = $null
foreach ($candidate in $candidates) {
    $command = Get-Command $candidate -ErrorAction SilentlyContinue
    if ($command) {
        $makensis = $command.Source
        break
    }
}
if (-not $makensis) {
    throw "NSIS 3 makensis.exe not found. Set MTD_MAKENSIS to its full path."
}

$outDir = Split-Path -Parent $Output
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$resolvedOut = Join-Path (Resolve-Path -LiteralPath $outDir).Path (Split-Path -Leaf $Output)

# Keep command-line /D values relative to this script's directory. NSIS reads
# them using the process's legacy code page; relative paths keep a workspace
# whose ancestors contain non-ASCII characters from being mangled.
$relativeExe = Get-RelativePath $here $resolvedExe
$relativeBridge = Get-RelativePath $here $resolvedBridge
$relativeExtension = Get-RelativePath $here $resolvedExtension
$relativeOut = Get-RelativePath $here $resolvedOut

Push-Location $here
try {
    & $makensis "/INPUTCHARSET" "UTF8" "/DAPP_EXE=$relativeExe" "/DBRIDGE_EXE=$relativeBridge" "/DEXTENSION_DIR=$relativeExtension" "/DOUTFILE=$relativeOut" "installer.nsi"
    if ($LASTEXITCODE -ne 0) {
        throw "makensis failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}
Write-Output "Installer: $resolvedOut"
