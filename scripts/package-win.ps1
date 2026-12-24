# Build Marklore-Setup-v{version}-x64.exe via NSIS from the staged Linux dist
# artifacts and rewrite SHA256SUMS-v{version}.txt covering all release binaries.
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\package-win.ps1 [-OutDir <dir>] [-Makensis <path>] [-LogPath <path>]
param(
    [string]$OutDir = "",
    [string]$Makensis = "",
    [string]$LogPath = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
if (-not $OutDir) { $OutDir = Join-Path $root "target\dist" }

function Resolve-Makensis([string]$explicit) {
    $candidates = @()
    if ($explicit) { $candidates += $explicit }
    if ($env:MAKENSIS) { $candidates += $env:MAKENSIS }
    $cmd = Get-Command makensis.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    foreach ($c in $candidates) {
        if ($c -and (Test-Path -LiteralPath $c)) { return (Resolve-Path -LiteralPath $c).Path }
    }
    throw "makensis.exe not found on PATH; pass -Makensis <path> or set MAKENSIS."
}

$cargoToml = [IO.File]::ReadAllText((Join-Path $root "Cargo.toml"))
$pkgMatch = [regex]::Match($cargoToml, '\[workspace\.package\]([\s\S]*?)(?:\r?\n\[|\z)')
if (-not $pkgMatch.Success) { throw "Missing [workspace.package] in Cargo.toml" }
$verMatch = [regex]::Match($pkgMatch.Groups[1].Value, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $verMatch.Success) { throw "Missing version in [workspace.package]" }
$version = $verMatch.Groups[1].Value

$coreMatch = [regex]::Match($version, '^(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?')
if (-not $coreMatch.Success) { throw "Unsupported version format: $version" }
$b4 = if ($coreMatch.Groups[4].Success) { $coreMatch.Groups[4].Value } else { "0" }
$versionQuad = "$($coreMatch.Groups[1].Value).$($coreMatch.Groups[2].Value).$($coreMatch.Groups[3].Value).$b4"

$OutDir = [IO.Path]::GetFullPath($OutDir)
if (-not (Test-Path -LiteralPath $OutDir)) { throw "OutDir does not exist: $OutDir" }
if (-not $LogPath) {
    $LogPath = Join-Path (Split-Path $OutDir -Parent) "makensis-v4.log"
}
$LogPath = [IO.Path]::GetFullPath($LogPath)
$logDir = Split-Path $LogPath -Parent
if (-not (Test-Path -LiteralPath $logDir)) { New-Item -ItemType Directory -Force $logDir | Out-Null }

$zipName = "Marklore-v$version-win-x64-portable.zip"
$setupName = "Marklore-Setup-v$version-x64.exe"
$sumsName = "SHA256SUMS-v$version.txt"

$zipPath = Join-Path $OutDir $zipName
$setupPath = Join-Path $OutDir $setupName
$sumsPath = Join-Path $OutDir $sumsName

if (-not (Test-Path -LiteralPath $zipPath)) { throw "Missing portable zip asset: $zipPath" }

$nsisExe = Resolve-Makensis $Makensis
$licensePath = Join-Path $root "LICENSE"
$iconPath = Join-Path $root "crates\marklore-gate\assets\marklore.ico"
$nsiPath = Join-Path $root "installer\marklore.nsi"

Add-Type -AssemblyName System.IO.Compression.FileSystem
$tempDir = Join-Path ([IO.Path]::GetTempPath()) ("marklore-nsis-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force $tempDir | Out-Null

try {
    $noticesPath = Join-Path $tempDir "THIRD-PARTY-NOTICES.txt"
    $appExePath = Join-Path $tempDir "Marklore.exe"
    $mcpExePath = Join-Path $tempDir "marklore-mcp.exe"
    $zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        $entry = $zip.GetEntry("THIRD-PARTY-NOTICES.txt")
        if (-not $entry) { throw "THIRD-PARTY-NOTICES.txt not found inside $zipPath" }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $noticesPath, $true)
        $appEntry = $zip.GetEntry("Marklore.exe")
        if (-not $appEntry) { throw "Marklore.exe not found inside $zipPath" }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($appEntry, $appExePath, $true)
        $mcpEntry = $zip.GetEntry("marklore-mcp.exe")
        if (-not $mcpEntry) { throw "marklore-mcp.exe not found inside $zipPath" }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($mcpEntry, $mcpExePath, $true)
    }
    finally {
        $zip.Dispose()
    }

    $appVer = [Diagnostics.FileVersionInfo]::GetVersionInfo($appExePath)
    $mcpVer = [Diagnostics.FileVersionInfo]::GetVersionInfo($mcpExePath)
    if ($appVer.ProductVersion -ne $version -or $appVer.FileVersion -ne $versionQuad) {
        throw "Marklore.exe version mismatch: got ProductVersion='$($appVer.ProductVersion)' FileVersion='$($appVer.FileVersion)', expected '$version' / '$versionQuad'"
    }
    if ($mcpVer.ProductVersion -ne $version -or $mcpVer.FileVersion -ne $versionQuad) {
        throw "marklore-mcp.exe version mismatch: got ProductVersion='$($mcpVer.ProductVersion)' FileVersion='$($mcpVer.FileVersion)', expected '$version' / '$versionQuad'"
    }
    if ($mcpVer.ProductName -ne "Marklore" -or $mcpVer.FileDescription -ne "Marklore AI connection" -or $mcpVer.OriginalFilename -ne "marklore-mcp.exe") {
        throw "marklore-mcp.exe version metadata mismatch: ProductName='$($mcpVer.ProductName)' FileDescription='$($mcpVer.FileDescription)' OriginalFilename='$($mcpVer.OriginalFilename)'"
    }

    $nsisArgs = @(
        "/V4",
        "/WX",
        "/INPUTCHARSET", "UTF8",
        "/DAPP_VERSION=$version",
        "/DAPP_VERSION_QUAD=$versionQuad",
        "/DAPP_EXE=$appExePath",
        "/DAPP_MCP_EXE=$mcpExePath",
        "/DAPP_LICENSE=$licensePath",
        "/DAPP_NOTICES=$noticesPath",
        "/DAPP_ICON=$iconPath",
        "/DOUT_FILE=$setupPath",
        $nsiPath
    )

    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $output = & $nsisExe @nsisArgs 2>&1
    $exitCode = $LASTEXITCODE
    $ErrorActionPreference = $prevPref

    $logText = ($output | ForEach-Object { $_.ToString() }) -join "`n"
    [IO.File]::WriteAllText($LogPath, $logText + "`n", [Text.UTF8Encoding]::new($false))
    if ($exitCode -ne 0) {
        throw "makensis failed with exit code $exitCode (see $LogPath)"
    }
    if (-not (Test-Path -LiteralPath $setupPath)) {
        throw "Setup executable was not created: $setupPath"
    }
}
finally {
    if (Test-Path -LiteralPath $tempDir) { Remove-Item -Recurse -Force $tempDir }
}

$sumTargets = @($setupName, $zipName) | Sort-Object
$sumLines = foreach ($name in $sumTargets) {
    $p = Join-Path $OutDir $name
    $hash = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $name"
}
[IO.File]::WriteAllText($sumsPath, (($sumLines -join "`n") + "`n"), [Text.UTF8Encoding]::new($false))

Write-Host "Packaged assets in ${OutDir}:"
foreach ($name in @($setupName, $zipName, $sumsName)) {
    $info = Get-Item -LiteralPath (Join-Path $OutDir $name)
    $mib = [Math]::Round($info.Length / 1048576, 2)
    Write-Host ("  {0,-42} {1,10} bytes ({2:N2} MiB)" -f $name, $info.Length, $mib)
}
Write-Host "makensis /V4 log: $LogPath"
