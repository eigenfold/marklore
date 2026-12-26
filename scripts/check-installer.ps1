# Static verification for the NSIS installer, script safety, and packaged
# release assets. Never executes the built setup or uninstaller.
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\check-installer.ps1 [-OutDir <dir>] [-LogPath <path>]
param(
    [string]$OutDir = "",
    [string]$LogPath = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
if (-not $OutDir) { $OutDir = Join-Path $root "target\dist" }
$OutDir = [IO.Path]::GetFullPath($OutDir)
if (-not $LogPath) { $LogPath = Join-Path (Split-Path $OutDir -Parent) "makensis-v4.log" }
$LogPath = [IO.Path]::GetFullPath($LogPath)

$cargoToml = [IO.File]::ReadAllText((Join-Path $root "Cargo.toml"))
$pkgMatch = [regex]::Match($cargoToml, '\[workspace\.package\]([\s\S]*?)(?:\r?\n\[|\z)')
if (-not $pkgMatch.Success) { throw "Missing [workspace.package] in Cargo.toml" }
$verMatch = [regex]::Match($pkgMatch.Groups[1].Value, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $verMatch.Success) { throw "Missing version in [workspace.package]" }
$version = $verMatch.Groups[1].Value

$failed = 0
$results = New-Object System.Collections.Generic.List[string]
function Check([string]$name, [bool]$ok, [string]$detail = "") {
    if ($ok) {
        $script:results.Add("PASS  $name")
    } else {
        $script:failed++
        $msg = if ($detail) { "FAIL  $name ($detail)" } else { "FAIL  $name" }
        $script:results.Add($msg)
    }
}

# 1. makensis /V4 log and compiled setup checks
$hasLog = Test-Path -LiteralPath $LogPath
Check "makensis /V4 log exists" $hasLog $LogPath
if ($hasLog) {
    $logText = [IO.File]::ReadAllText($LogPath)
    $logLines = $logText -split "`r?`n"
    $warnLines = @($logLines | Where-Object { $_ -match '(?i)^\s*warning:' -or ($_ -match '(?i)\b(\d+)\s+warnings?:' -and $Matches[1] -ne '0') })
    Check "makensis 0 warnings" ($warnLines.Count -eq 0) ($warnLines -join "; ")
    Check "makensis output setup exe" ($logText -match [regex]::Escape("Marklore-Setup-v$version-x64.exe"))
    Check "Unicode installer" ($logText -match '(?m)^Unicode:\s+true\r?$')
    Check "InstallDir is per-user Marklore" ($logText -match [regex]::Escape('InstallDir: "$LOCALAPPDATA\Programs\Marklore"'))
    Check "English and SimpChinese languages" (($logText -match 'MUI_LANGUAGE.*English' -or $logText -match '2 language tables') -and ($logText -match '2 language tables'))

    $uninstKey = 'HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Marklore'
    foreach ($valName in @('DisplayName', 'DisplayVersion', 'Publisher', 'DisplayIcon', 'InstallLocation', 'EstimatedSize', 'UninstallString', 'QuietUninstallString')) {
        Check "Uninstall key writes $valName" ($logText -match [regex]::Escape("$uninstKey\$valName="))
    }
    Check "Uninstaller deletes own Uninstall key" ($logText -match ([regex]::Escape("DeleteRegKey: $uninstKey") + '\r?(\n|$)'))

    foreach ($installedFile in @('Marklore.exe', 'marklore-mcp.exe', 'LICENSE', 'THIRD-PARTY-NOTICES.txt')) {
        Check "Installer packs $installedFile" ($logText -match ('->"' + [regex]::Escape($installedFile) + '"'))
        Check "Uninstaller deletes $installedFile" ($logText -match [regex]::Escape("Delete: `"`$INSTDIR\$installedFile`""))
    }
    Check "Uninstaller executable written and deleted" (($logText -match [regex]::Escape('WriteUninstaller: "$R7"')) -and ($logText -match [regex]::Escape('Delete: "$INSTDIR\Uninstall Marklore.exe"')))
    Check "Start menu shortcut created and deleted" (($logText -match [regex]::Escape('CreateShortcut: "$SMPROGRAMS\Marklore.lnk"')) -and ($logText -match [regex]::Escape('Delete: "$SMPROGRAMS\Marklore.lnk"')))
    Check "Setup deletes the entry and the shortcut of Marklore Preview" (($logText -match [regex]::Escape("DeleteRegKey: ${uninstKey}Preview")) -and ($logText -match [regex]::Escape('Delete: "$SMPROGRAMS\Marklore Preview.lnk"')))
    Check "Uninstaller removes only empty INSTDIR" ($logText -match '(?m)^RMDir:\s+"\$INSTDIR"\r?$')
    Check "Marklore.Other uninstall removes .diff/.patch Capabilities" (($logText -match [regex]::Escape('DeleteRegValue: HKCU\Software\Marklore\Capabilities\FileAssociations\.diff')) -and ($logText -match [regex]::Escape('DeleteRegValue: HKCU\Software\Marklore\Capabilities\FileAssociations\.patch')))
}

# 2. NSIS script static safety audit (associations guard + no $APPDATA/data deletion)
$nsiFiles = Get-ChildItem (Join-Path $root "installer") -File | Where-Object { $_.Extension -in @('.nsi', '.nsh') }
Check "installer NSIS files present" ($nsiFiles.Count -ge 2)

$assocText = [IO.File]::ReadAllText((Join-Path $root "installer\associations.nsh"))
$hasForgetMacro = ($assocText -match '!macro\s+markloreForgetIfOurs\s+VALUE[\s\S]*?StrCpy\s+\$R8\s+''"\$INSTDIR\\Marklore\.exe"''[\s\S]*?StrLen\s+\$R9\s+\$R8[\s\S]*?StrCpy\s+\$R7\s+"\$\{VALUE\}"\s+\$R9')
Check "markloreForgetIfOurs checks `"`$INSTDIR\Marklore.exe`" prefix" $hasForgetMacro

$hasQuitPipe = ($assocText -match '!macro\s+markloreEnsureNotRunning[\s\S]*?--quit[\s\S]*?Start-Process')
Check "markloreEnsureNotRunning requests --quit for GUI instances" $hasQuitPipe
$hasMcpForceKill = ($assocText -match '!macro\s+markloreEnsureNotRunning[\s\S]*?--mcp[\s\S]*?/F')
Check "markloreEnsureNotRunning force-closes --mcp processes" $hasMcpForceKill
$hasMcpExeForceKill = ($assocText -match '!macro\s+markloreEnsureNotRunning[\s\S]*?marklore-mcp\.exe[\s\S]*?/F')
Check "markloreEnsureNotRunning probes and force-closes marklore-mcp.exe processes" $hasMcpExeForceKill
$hasOtherCapDelete = ($assocText -match 'Marklore\.Other\\shell\\open\\command[\s\S]*?DeleteRegValue\s+HKCU\s+"Software\\Marklore\\Capabilities\\FileAssociations"\s+"\.diff"[\s\S]*?DeleteRegValue\s+HKCU\s+"Software\\Marklore\\Capabilities\\FileAssociations"\s+"\.patch"')
Check "Marklore.Other uninstall deletes .diff/.patch Capabilities values" $hasOtherCapDelete

$nsiText = [IO.File]::ReadAllText((Join-Path $root "installer\marklore.nsi"))
Check "RequestExecutionLevel user" ($nsiText -match '(?m)^RequestExecutionLevel\s+user\r?$')

function Audit-NsisLines([string]$name, [string[]]$lines) {
    $unguarded = New-Object System.Collections.Generic.List[string]
    $unsafe = New-Object System.Collections.Generic.List[string]
    $ifStack = New-Object System.Collections.Generic.Stack[string]
    $armedForget = $false
    for ($idx = 0; $idx -lt $lines.Count; $idx++) {
        $line = $lines[$idx].Trim()
        if ($line -eq '' -or $line.StartsWith(';')) { continue }
        if ($line -match '^(?:Delete|RMDir)\b') {
            if ($line -match '(?i)\$APPDATA|Marklore-Electron|[/\\]data\b|RMDir\s+/r') {
                $unsafe.Add("${name}:$($idx+1): $line")
            }
        }
        if ($line -match '^!insertmacro\s+markloreForgetIfOurs\b') {
            $armedForget = $true
            continue
        }
        if ($line -match '^\$\{If\}\s+(.+)$') {
            $cond = $Matches[1].Trim()
            if ($armedForget -and $cond -eq '$R7 == $R8') {
                $ifStack.Push('OUR_GUARD')
            } else {
                $ifStack.Push('OTHER')
            }
            $armedForget = $false
            continue
        }
        if ($line -match '^\$\{IfNot\}(?:\s|;|$)') {
            $ifStack.Push('OTHER')
            $armedForget = $false
            continue
        }
        if ($line -match '^\$\{(?:Else|ElseIf)\}(?:\s|;|$)') {
            if ($ifStack.Count -gt 0) { [void]$ifStack.Pop() }
            $ifStack.Push('OTHER')
            $armedForget = $false
            continue
        }
        if ($line -match '^\$\{EndIf\}(?:\s|;|$)') {
            if ($ifStack.Count -gt 0) { [void]$ifStack.Pop() }
            $armedForget = $false
            continue
        }
        if ($line -match '^(?:DeleteRegKey|DeleteRegValue)\b') {
            # The last three are the entries of the older versions that setup replaces.
            $isOwnUninstall = ($line -match 'HKCU\s+"\$\{(?:UNINST_KEY|PREVIEW_KEY|ELECTRON_KEY|ELECTRON_APP_KEY)\}"')
            $insideOurGuard = ($ifStack.ToArray() -contains 'OUR_GUARD')
            if (-not ($isOwnUninstall -or $insideOurGuard)) {
                $unguarded.Add("${name}:$($idx+1): $line")
            }
        }
        $armedForget = $false
    }
    return [pscustomobject]@{
        UnguardedRegDeletes = $unguarded
        UnsafePaths         = $unsafe
    }
}

$unguardedRegDeletes = New-Object System.Collections.Generic.List[string]
$unsafePaths = New-Object System.Collections.Generic.List[string]
foreach ($f in $nsiFiles) {
    $audit = Audit-NsisLines $f.Name ([IO.File]::ReadAllLines($f.FullName))
    foreach ($item in $audit.UnguardedRegDeletes) { $unguardedRegDeletes.Add($item) }
    foreach ($item in $audit.UnsafePaths) { $unsafePaths.Add($item) }
}
$selfCheckLines = @(
    '!insertmacro markloreForgetIfOurs $R6'
    '${If} $R7 == $R8'
    '  DeleteRegValue HKCU "Software\Classes\.md\OpenWithProgids" "Marklore.Markdown"'
    '${EndIf}'
    'DeleteRegValue HKCU "Software\Classes\.md\OpenWithProgids" "Other.App"'
)
$selfCheck = Audit-NsisLines "self-check.nsh" $selfCheckLines
Check 'Static audit detects unguarded DeleteRegValue after ${EndIf}' ($selfCheck.UnguardedRegDeletes.Count -eq 1 -and $selfCheck.UnguardedRegDeletes[0] -like 'self-check.nsh:5:*') ($selfCheck.UnguardedRegDeletes -join "; ")
Check "Every DeleteRegKey/DeleteRegValue guarded by `"`$INSTDIR\Marklore.exe`" or an own or older Uninstall key" ($unguardedRegDeletes.Count -eq 0) ($unguardedRegDeletes -join "; ")
Check "No `$APPDATA, Marklore-Electron, data\, or RMDir /r deletions" ($unsafePaths.Count -eq 0) ($unsafePaths -join "; ")

# Electron's uninstaller deletes the folder that its key names, with all in it.
$oldText = [IO.File]::ReadAllText((Join-Path $root "installer\older-versions.nsh"))
$ownFolder = [regex]::Escape('WriteRegStr HKCU "${ELECTRON_APP_KEY}" "InstallLocation" "${ELECTRON_OLD}"') + '\s+' +
    [regex]::Escape('ReadRegStr $0 HKCU "${ELECTRON_APP_KEY}" "InstallLocation"') + '\s+' +
    [regex]::Escape('${If} $0 != "${ELECTRON_OLD}"') + '\s+Return\s+\$\{EndIf\}[\s\S]*?' +
    [regex]::Escape('--updated _?=${ELECTRON_OLD}''')
Check "Electron's uninstaller runs only on the folder that setup made for it" ($oldText -match $ownFolder -and
    $oldText -match [regex]::Escape('!define ELECTRON_OLD "$ElectronDir\marklore-setup-old-electron"') -and
    [regex]::Matches($oldText, '(?m)^\s*ExecWait\b').Count -eq 2)
$dataDirText = [IO.File]::ReadAllText((Join-Path $root "crates\marklore-core\src\data_dir.rs"))
$ownData = [regex]::Match($dataDirText, 'const OWN_DATA: &\[&str\] = &\[([^\]]*)\]').Groups[1].Value
$dataNames = @([regex]::Matches($ownData, '"([^"]+)"') | ForEach-Object { $_.Groups[1].Value }) +
    [regex]::Match($dataDirText, 'const DATA_MARKER: &str = "([^"]+)"').Groups[1].Value
$uninstName = [regex]::Match($dataDirText, 'pub const UNINSTALLER: &str = "([^"]+)"').Groups[1].Value
Check "Setup and data_dir.rs name the uninstaller alike" ($uninstName -and
    [IO.File]::ReadAllText((Join-Path $root "installer\marklore.nsi")).Contains("!define UNINST_EXE `"$uninstName`""))
$notMoved = @($dataNames | Where-Object { $oldText -notmatch ('!insertmacro (?:\$\{ACTION\}|markloreMoveData) "' + [regex]::Escape($_) + '"') })
Check "Setup moves all data that data_dir.rs keeps beside a program" ($dataNames.Count -ge 2 -and $notMoved.Count -eq 0) ($notMoved -join ', ')

# 3. Release assets, portable zip, and SHA256SUMS audit
$setupName = "Marklore-Setup-v$version-x64.exe"
$zipName = "Marklore-v$version-win-x64-portable.zip"
$sumsName = "SHA256SUMS-v$version.txt"
$electronZipName = "Marklore-v$version-win-x64.zip"

$actualFiles = @(Get-ChildItem -LiteralPath $OutDir -File | Select-Object -ExpandProperty Name | Sort-Object)
$expectedFiles = @($setupName, $zipName, $sumsName) | Sort-Object
Check "Exactly 3 expected release assets in OutDir" (($actualFiles -join '|') -eq ($expectedFiles -join '|')) ($actualFiles -join ', ')
Check "Electron zip name not reused" (-not (Test-Path -LiteralPath (Join-Path $OutDir $electronZipName)))

$setupPath = Join-Path $OutDir $setupName
if (Test-Path -LiteralPath $setupPath) {
    $setupBytes = [IO.File]::ReadAllBytes($setupPath)
    $zhNeedle = [Text.Encoding]::Unicode.GetBytes("安装程序")
    $hasZh = $false
    for ($i = 0; $i -le $setupBytes.Length - $zhNeedle.Length; $i++) {
        if ($setupBytes[$i] -eq $zhNeedle[0]) {
            $ok = $true
            for ($j = 1; $j -lt $zhNeedle.Length; $j++) {
                if ($setupBytes[$i + $j] -ne $zhNeedle[$j]) { $ok = $false; break }
            }
            if ($ok) { $hasZh = $true; break }
        }
    }
    Check "Setup binary contains UTF-16LE Chinese UI/version strings" $hasZh
}

$zipPath = Join-Path $OutDir $zipName
if (Test-Path -LiteralPath $zipPath) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
    $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("marklore-check-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force $tempDir | Out-Null
    try {
        $entryNames = @($zip.Entries | Select-Object -ExpandProperty FullName | Sort-Object)
        $expectedEntries = @('LICENSE', 'Marklore.exe', 'marklore-mcp.exe', 'README.txt', 'THIRD-PARTY-NOTICES.txt') | Sort-Object
        $allNonEmpty = @($zip.Entries | Where-Object { $_.Length -le 0 }).Count -eq 0
        Check "Portable zip contains exact 5 non-empty files" (($entryNames -join '|') -eq ($expectedEntries -join '|') -and $allNonEmpty) ($entryNames -join ', ')
        $appEntry = $zip.GetEntry('Marklore.exe')
        $mcpEntry = $zip.GetEntry('marklore-mcp.exe')
        if ($appEntry -and $mcpEntry) {
            $zipAppPath = Join-Path $tempDir 'Marklore.exe'
            $zipMcpPath = Join-Path $tempDir 'marklore-mcp.exe'
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($appEntry, $zipAppPath, $true)
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($mcpEntry, $zipMcpPath, $true)
            # Read the compiled NSIS payload without launching setup.
            $setupDir = Join-Path $tempDir 'setup'
            $sevenZip = (Get-Command 7z.exe -CommandType Application -ErrorAction SilentlyContinue).Source
            if (-not $sevenZip) { $sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe' }
            if (-not (Test-Path -LiteralPath $sevenZip)) { throw "7-Zip is required to inspect the NSIS installer" }
            & $sevenZip x -tNsis -y -bd "-o$setupDir" $setupPath | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Cannot extract NSIS setup (7-Zip exit code $LASTEXITCODE)" }
            $packedMcp = @(Get-ChildItem -LiteralPath $setupDir -File -Recurse -Force -Filter 'marklore-mcp.exe')
            Check "Setup contains exactly one marklore-mcp.exe matching the portable zip" ($packedMcp.Count -eq 1 -and
                (Get-FileHash -LiteralPath $packedMcp[0].FullName).Hash -eq (Get-FileHash -LiteralPath $zipMcpPath).Hash)
            $packedApp = @(Get-ChildItem -LiteralPath $setupDir -File -Recurse -Force -Filter 'Marklore.exe')
            Check "Setup contains exactly one Marklore.exe matching the portable zip" ($packedApp.Count -eq 1 -and
                (Get-FileHash -LiteralPath $packedApp[0].FullName).Hash -eq (Get-FileHash -LiteralPath $zipAppPath).Hash)
            $appVer = [Diagnostics.FileVersionInfo]::GetVersionInfo($zipAppPath)
            $mcpVer = [Diagnostics.FileVersionInfo]::GetVersionInfo($zipMcpPath)
            Check "marklore-mcp.exe ProductVersion matches workspace version" ($mcpVer.ProductVersion -eq $version) "got '$($mcpVer.ProductVersion)', want '$version'"
            Check "marklore-mcp.exe ProductVersion matches Marklore.exe" ($mcpVer.ProductVersion -eq $appVer.ProductVersion) "mcp '$($mcpVer.ProductVersion)' != app '$($appVer.ProductVersion)'"
            Check "marklore-mcp.exe FileVersion matches Marklore.exe" ($mcpVer.FileVersion -eq $appVer.FileVersion) "mcp '$($mcpVer.FileVersion)' != app '$($appVer.FileVersion)'"
            Check "marklore-mcp.exe ProductName is Marklore" ($mcpVer.ProductName -eq 'Marklore') "got '$($mcpVer.ProductName)'"
            Check "marklore-mcp.exe FileDescription is Marklore AI connection" ($mcpVer.FileDescription -eq 'Marklore AI connection') "got '$($mcpVer.FileDescription)'"
            Check "marklore-mcp.exe OriginalFilename is marklore-mcp.exe" ($mcpVer.OriginalFilename -eq 'marklore-mcp.exe') "got '$($mcpVer.OriginalFilename)'"
        }
    }
    finally {
        $zip.Dispose()
        if (Test-Path -LiteralPath $tempDir) { Remove-Item -Recurse -Force $tempDir }
    }
}

$sumsPath = Join-Path $OutDir $sumsName
if (Test-Path -LiteralPath $sumsPath) {
    $sumLines = @([IO.File]::ReadAllLines($sumsPath) | Where-Object { $_.Trim() -ne '' })
    $parsed = @{}
    $badLines = 0
    foreach ($line in $sumLines) {
        if ($line -match '^([0-9a-f]{64})\s{2}(.+)$') {
            $parsed[$Matches[2]] = $Matches[1]
        } else {
            $badLines++
        }
    }
    Check "SHA256SUMS covers setup and portable zip cleanly" ($badLines -eq 0 -and $parsed.Count -eq 2 -and $parsed.ContainsKey($setupName) -and $parsed.ContainsKey($zipName))
    $hashMismatches = New-Object System.Collections.Generic.List[string]
    foreach ($k in $parsed.Keys) {
        $p = Join-Path $OutDir $k
        if (-not (Test-Path -LiteralPath $p)) {
            $hashMismatches.Add("$k (missing)")
        } else {
            $actualHash = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualHash -ne $parsed[$k]) { $hashMismatches.Add($k) }
        }
    }
    Check "All SHA256SUMS hashes match disk files" ($hashMismatches.Count -eq 0) ($hashMismatches -join ', ')
}

$results
Write-Host ("summary: {0} passed, {1} failed" -f ($results.Count - $failed), $failed)
if ($failed -gt 0) { exit 1 }
