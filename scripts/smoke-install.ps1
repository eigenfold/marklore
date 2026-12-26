# Install, launch and uninstall smoke test for the packaged Windows release assets.
# Installs the NSIS setup silently into a per-run folder and checks what
# installer\marklore.nsi lays down (files, Start menu shortcut, HKCU uninstall
# entry); starts the installed app and the unzipped portable app on a fixture note
# with a fresh MARKLORE_DATA_DIR until the first frame is presented, then quits
# each through the single-instance pipe (--quit) and expects a clean exit; then
# runs the registered quiet uninstall and checks the folder, shortcut and entry are
# gone. Last, it installs over stand-ins for the older versions and checks that
# they go and what a person keeps in their folders stays. It changes the current
# user's Start menu, HKCU and %LOCALAPPDATA%\Programs, so it is meant for a
# throwaway machine (the release workflow's runner) and refuses to run where any
# version of Marklore is already installed.
# Usage:
#   pwsh -File scripts\smoke-install.ps1 [-OutDir <dir>] [-WorkDir <dir>] [-LaunchTimeoutSec <n>] [-QuitTimeoutSec <n>]
param(
    [string]$OutDir = "",
    [string]$WorkDir = "",
    [int]$LaunchTimeoutSec = 90,
    [int]$QuitTimeoutSec = 30
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
if (-not $OutDir) { $OutDir = Join-Path $root "target\dist" }
$OutDir = [IO.Path]::GetFullPath($OutDir)

$cargoToml = [IO.File]::ReadAllText((Join-Path $root "Cargo.toml"))
$pkgMatch = [regex]::Match($cargoToml, '\[workspace\.package\]([\s\S]*?)(?:\r?\n\[|\z)')
if (-not $pkgMatch.Success) { throw "Missing [workspace.package] in Cargo.toml" }
$verMatch = [regex]::Match($pkgMatch.Groups[1].Value, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $verMatch.Success) { throw "Missing version in [workspace.package]" }
$version = $verMatch.Groups[1].Value

$setupPath = Join-Path $OutDir "Marklore-Setup-v$version-x64.exe"
$zipPath = Join-Path $OutDir "Marklore-v$version-win-x64-portable.zip"
foreach ($p in @($setupPath, $zipPath)) {
    if (-not (Test-Path -LiteralPath $p)) { throw "Missing release asset: $p" }
}

# Names written by installer\marklore.nsi.
$uninstKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Marklore'
$uninstName = 'Uninstall Marklore.exe'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Marklore.lnk'
$defaultDir = Join-Path $env:LOCALAPPDATA 'Programs\Marklore'
# Names written by the older versions: installer\older-versions.nsh.
$previewKey = "${uninstKey}Preview"
$previewShortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Marklore Preview.lnk'
$previewDefaultDir = "$defaultDir Preview"
$electronGuid = '141e9914-4e3c-5a33-98bc-ed8108bef26b'
$electronKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$electronGuid"
$electronAppKey = "HKCU:\Software\$electronGuid"
$markdownKey = 'HKCU:\Software\Classes\Marklore.Markdown'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
foreach ($path in $uninstKey, $previewKey, $electronKey, $electronAppKey, $markdownKey, $shortcut, $previewShortcut, $defaultDir, $previewDefaultDir) {
    if (Test-Path -LiteralPath $path) {
        throw "Marklore is already installed for this user ($path); run this only on a throwaway machine."
    }
}

$workBase = if ($WorkDir) {
    $WorkDir
} elseif ($env:RUNNER_TEMP) {
    $env:RUNNER_TEMP
} else {
    [IO.Path]::GetTempPath()
}
$workBase = [IO.Path]::GetFullPath($workBase)
$runDir = Join-Path $workBase ("marklore-smoke-" + [Guid]::NewGuid().ToString("N"))
if (Test-Path -LiteralPath $runDir) { throw "Smoke test run folder already exists: $runDir" }
[void][IO.Directory]::CreateDirectory($runDir)
# A space in the folder name: /D= is not quoted.
$instDir = Join-Path $runDir "Marklore app"

$failed = 0
function Check([string]$name, [bool]$ok, [string]$detail = "") {
    if ($ok) {
        Write-Host "PASS  $name"
    } else {
        $script:failed++
        Write-Host ($(if ($detail) { "FAIL  $name ($detail)" } else { "FAIL  $name" }))
    }
}

function Read-Shared([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return "" }
    $fs = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)
    try { return (New-Object IO.StreamReader($fs)).ReadToEnd() } finally { $fs.Dispose() }
}

function Wait-Until([int]$seconds, [scriptblock]$cond) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if (& $cond) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return [bool](& $cond)
}

# Starts $exe on a fixture note with a fresh data folder, waits for the first
# presented frame in its log, asks it to quit through its single-instance pipe
# and expects it to exit with code 0 within the timeouts.
function Test-Launch([string]$label, [string]$exe) {
    $data = Join-Path $runDir "data-$label"
    New-Item -ItemType Directory -Force $data | Out-Null
    $note = Join-Path $runDir "note-$label.md"
    [IO.File]::WriteAllText($note, "# Smoke test`n`nThe $label copy opens this note.`n")
    $log = Join-Path $data "marklore-gate.log"
    $env:MARKLORE_DATA_DIR = $data
    try {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $app = Start-Process -FilePath $exe -ArgumentList "`"$note`"" -PassThru
        $null = $app.Handle  # keeps ExitCode readable after the process ends
        $framed = Wait-Until $LaunchTimeoutSec { $app.HasExited -or ((Read-Shared $log) -match 'startup first frame presented') }
        $text = Read-Shared $log
        $firstFrame = [regex]::Match($text, 'startup first frame presented: ([\d.]+) ms')
        Check "$label app presents its first frame within ${LaunchTimeoutSec}s" ($framed -and $firstFrame.Success -and -not $app.HasExited) $(if ($app.HasExited) { "exited early with code $($app.ExitCode)" } elseif (-not $framed) { "timed out" } else { "" })
        if ($firstFrame.Success) { Write-Host ("      first frame after {0} ms in the app, {1:N1} s wall clock" -f $firstFrame.Groups[1].Value, $sw.Elapsed.TotalSeconds) }
        Check "$label app opened the fixture note" ($text -match [regex]::Escape("note: $note"))
        if (-not $app.HasExited) {
            $quit = Start-Process -FilePath $exe -ArgumentList "--quit" -PassThru
            $null = $quit.Handle
            $quitDone = $quit.WaitForExit($QuitTimeoutSec * 1000)
            Check "$label --quit request returns" $quitDone
            if (-not $quitDone) { Stop-Process -Id $quit.Id -Force -ErrorAction SilentlyContinue }
            $exited = $app.WaitForExit($QuitTimeoutSec * 1000)
            Check "$label app exits within ${QuitTimeoutSec}s of --quit" $exited
            if ($exited) {
                Check "$label app exit code 0" ($app.ExitCode -eq 0) "code $($app.ExitCode)"
            } else {
                Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue
                [void]$app.WaitForExit(10000)
            }
        }
        $text = Read-Shared $log
        Check "$label log has no panic or window error" (-not ($text -match 'PANIC|open_window failed'))
        Write-Host "      --- $label marklore-gate.log ---"
        foreach ($line in ($text -split "`r?`n" | Where-Object { $_ })) { Write-Host "      $line" }
    }
    finally {
        Remove-Item Env:MARKLORE_DATA_DIR -ErrorAction SilentlyContinue
    }
}

function Start-McpProcess([string]$exe, [string]$dataDir) {
    New-Item -ItemType Directory -Force $dataDir | Out-Null
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $exe
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
    $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables['MARKLORE_DATA_DIR'] = $dataDir
    $psi.EnvironmentVariables.Remove('FOLIO_DATA_DIR')
    $psi.EnvironmentVariables.Remove('MARKLORE_RUN')
    $proc = New-Object Diagnostics.Process
    $proc.StartInfo = $psi
    [void]$proc.Start()
    return $proc
}

function Send-McpInitialize([Diagnostics.Process]$proc, [string]$label) {
    $req = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"smoke-test","version":"1.0"}}}'
    $proc.StandardInput.WriteLine($req)
    $proc.StandardInput.Flush()
    $readTask = $proc.StandardOutput.ReadLineAsync()
    $got = $readTask.Wait(15000)
    Check "$label marklore-mcp answers initialize" ($got -and -not [string]::IsNullOrEmpty($readTask.Result))
    if (-not $got -or -not $readTask.Result) { throw "$label initialize failed" }
    $resp = $readTask.Result | ConvertFrom-Json
    Check "$label marklore-mcp serverInfo matches app" ($resp.result.serverInfo.name -eq 'marklore' -and $resp.result.serverInfo.version -eq $version) ($readTask.Result)
}

function Test-McpInitialize([string]$label, [string]$exe) {
    $data = Join-Path $runDir "mcp-$label"
    $libraryName = "Notes-$label"
    $library = Join-Path $runDir $libraryName
    $store = Join-Path $data 'marklore-gate.ai'
    New-Item -ItemType Directory -Force -Path $store, $library | Out-Null
    [IO.File]::WriteAllText((Join-Path $library 'Test.md'), '# Test')
    $access = @{ libraries = @(@{ path = $library }); excluded = @() } | ConvertTo-Json -Depth 4
    [IO.File]::WriteAllText((Join-Path $store 'access.json'), $access)
    $proc = Start-McpProcess $exe $data
    try {
        Send-McpInitialize $proc $label
        $proc.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
        $proc.StandardInput.WriteLine('{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_libraries","arguments":{}}}')
        $proc.StandardInput.Flush()
        $reply = $proc.StandardOutput.ReadLineAsync()
        if (-not $reply.Wait(15000) -or -not $reply.Result) { throw "$label list_libraries failed" }
        $response = $reply.Result | ConvertFrom-Json
        if ($response.id -ne 2 -or $response.error -or $response.result.isError -or
            $response.result.content[0].type -ne 'text') {
            throw "$label list_libraries returned an error"
        }
        $libraries = $response.result.content[0].text | ConvertFrom-Json
        Check "$label list_libraries returns only the authorized folder" (@($libraries).Count -eq 1 -and
            $libraries[0].library -ceq $libraryName -and $libraries[0].folder -ieq $library)
        $proc.StandardInput.Close()
        $exited = $proc.WaitForExit(10000)
        Check "$label marklore-mcp exits after stdin closes" $exited
        if ($exited) {
            Check "$label marklore-mcp exit code 0" ($proc.ExitCode -eq 0) "code $($proc.ExitCode)"
        }
        else {
            $proc.Kill()
            if (-not $proc.WaitForExit(5000)) { throw "Timed out stopping $label marklore-mcp" }
        }
        $err = $proc.StandardError.ReadToEnd()
        Check "$label marklore-mcp stderr is empty" ([string]::IsNullOrEmpty($err)) $err
    }
    finally {
        if (-not $proc.HasExited) {
            try { $proc.Kill() } catch {}
            [void]$proc.WaitForExit(5000)
        }
        $proc.Dispose()
    }
}

function Test-InstalledHashes([string]$label) {
    Check "$label Marklore.exe matches the package" ((Get-FileHash -LiteralPath $installedExe).Hash -eq $appHash)
    Check "$label marklore-mcp.exe matches the package" ((Get-FileHash -LiteralPath $installedMcp).Hash -eq $mcpHash)
}

function Set-PreviousPrograms {
    # A byte after the PE image changes its hash while keeping the MCP runnable.
    foreach ($path in @($installedExe, $installedMcp)) {
        $stream = [IO.File]::Open($path, 'Append', 'Write', 'None')
        try { $stream.WriteByte(1) } finally { $stream.Dispose() }
    }
    Check "previous app differs from the package" ((Get-FileHash -LiteralPath $installedExe).Hash -ne $appHash)
    Check "previous MCP differs from the package" ((Get-FileHash -LiteralPath $installedMcp).Hash -ne $mcpHash)
}

# Another file at the same path has another id, even with the same content.
function Get-FileId([string]$path) {
    $text = (& fsutil file queryFileID $path) -join ' '
    if ($LASTEXITCODE -ne 0) { throw "fsutil queryFileID failed: $text" }
    $id = [regex]::Match($text, '0x[0-9a-fA-F]+')
    if (-not $id.Success) { throw "fsutil queryFileID gave no id: $text" }
    return $id.Value
}

# The uninstallers of the older versions, as small NSIS programs. Electron's
# takes the folder from its key, whatever _?= says, and deletes all of it.
function New-OldUninstaller([string]$name, [string]$oldVersion, [string]$body) {
    $makensis = if ($env:MAKENSIS) { $env:MAKENSIS } else { (Get-Command makensis.exe).Source }
    $base = Join-Path $runDir $name
    $script = @'
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "Old version"
OutFile "@BASE@-build.exe"
VIProductVersion "@VERSION@.0"
VIAddVersionKey "FileVersion" "@VERSION@"
Section
  WriteUninstaller "@BASE@.exe"
SectionEnd
Section "Uninstall"
  SetOutPath "$TEMP"
@BODY@
SectionEnd
'@
    [IO.File]::WriteAllText("$base.nsi", $script.Replace('@BASE@', $base).Replace('@VERSION@', $oldVersion).Replace('@BODY@', $body))
    & $makensis /V2 "$base.nsi" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "makensis failed for $name" }
    Start-Process -FilePath "$base-build.exe" -Wait
    if (-not (Test-Path -LiteralPath "$base.exe")) { throw "no uninstaller for $name" }
    return "$base.exe"
}

# What a person keeps in the folder of a program.
$ownFiles = 'data', 'data\note.md', 'my file.txt'
function Set-OldFiles([string]$dir, [string[]]$names, [string]$uninstaller) {
    foreach ($name in $names + 'data\note.md' + 'my file.txt') {
        $path = Join-Path $dir $name
        [void][IO.Directory]::CreateDirectory((Split-Path $path -Parent))
        [IO.File]::WriteAllText($path, "old $name")
    }
    # It waits on its input, so it can also stand for an old copy that runs.
    Copy-Item -LiteralPath $portMcp -Destination (Join-Path $dir 'Marklore.exe')
    Copy-Item -LiteralPath $uninstaller -Destination (Join-Path $dir $uninstName)
}

function Set-Link([string]$path, [string]$target) {
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($path)
    $link.TargetPath = $target
    $link.Save()
}

function New-Preview([string]$dir) {
    Set-OldFiles $dir @('marklore-mcp.exe', 'LICENSE', 'THIRD-PARTY-NOTICES.txt') $previewUninstaller
    [void](New-Item -Path $previewKey -Force)
    Set-ItemProperty -LiteralPath $previewKey -Name DisplayName -Value 'Marklore Preview'
    Set-ItemProperty -LiteralPath $previewKey -Name InstallLocation -Value $dir
    Set-Link $previewShortcut (Join-Path $dir 'Marklore.exe')
}

function New-Electron([string]$dir) {
    Set-OldFiles $dir @('LICENSE', 'THIRD-PARTY-NOTICES.txt', 'README.md', 'resources.pak', 'ffmpeg.dll', 'locales\en-US.pak',
        'resources\app.asar', 'resources\app.asar.unpacked\native\index\marklore-index.win32-x64.node') $electronUninstaller
    foreach ($key in $electronKey, $electronAppKey) { [void](New-Item -Path $key -Force) }
    Set-ItemProperty -LiteralPath $electronKey -Name UninstallString -Value "`"$(Join-Path $dir $uninstName)`" /currentuser"
    Set-ItemProperty -LiteralPath $electronAppKey -Name InstallLocation -Value $dir
    Set-Link $shortcut (Join-Path $dir 'Marklore.exe')
}

# "Open with" for Markdown and the start at sign-in, as the settings write them.
function Set-Registrations([string]$dir) {
    if (-not (Test-Path -LiteralPath $runKey)) { [void](New-Item -Path $runKey -Force) }
    foreach ($key in 'DefaultIcon', 'shell\open\command') { [void](New-Item -Path "$markdownKey\$key" -Force) }
    Set-ItemProperty -LiteralPath "$markdownKey\DefaultIcon" -Name '(default)' -Value "`"$dir\Marklore.exe`",0"
    Set-ItemProperty -LiteralPath "$markdownKey\shell\open\command" -Name '(default)' -Value "`"$dir\Marklore.exe`" `"%1`""
    Set-ItemProperty -LiteralPath $runKey -Name Marklore -Value "`"$dir\Marklore.exe`" --background"
}

function Get-Registrations {
    foreach ($key in 'DefaultIcon', 'shell\open\command') {
        (Get-ItemProperty -LiteralPath "$markdownKey\$key" -ErrorAction SilentlyContinue).'(default)'
    }
    (Get-ItemProperty -LiteralPath $runKey -Name Marklore -ErrorAction SilentlyContinue).Marklore
}

function Clear-Versions {
    foreach ($path in $uninstKey, $previewKey, $electronKey, $electronAppKey, $markdownKey, $shortcut, $previewShortcut, $defaultDir, $previewDefaultDir) {
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Recurse -Force }
    }
    Remove-ItemProperty -LiteralPath $runKey -Name Marklore -ErrorAction SilentlyContinue
}

function Invoke-Setup([string[]]$options) {
    $setup = Start-Process -FilePath $setupPath -ArgumentList $options -PassThru
    $null = $setup.Handle
    if (-not $setup.WaitForExit(180000)) {
        $setup.Kill()
        throw "$case`: setup $options did not end"
    }
    return $setup.ExitCode
}

function Get-Tree([string]$dir) {
    return @(Get-ChildItem -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName.Substring($dir.Length + 1) } | Sort-Object) -join '|'
}

function Test-Hash([string]$path, [string]$hash) {
    return (Get-FileHash -LiteralPath $path -ErrorAction SilentlyContinue).Hash -eq $hash
}

# One version is left: the new one in $dir, beside the files in $kept.
function Test-OnlyNewVersion([string]$case, [string]$dir, [string[]]$kept) {
    Check "$case`: programs are the new ones" ((Test-Hash (Join-Path $dir 'Marklore.exe') $appHash) -and (Test-Hash (Join-Path $dir 'marklore-mcp.exe') $mcpHash))
    $want = @($expectedFiles + $kept | Sort-Object) -join '|'
    $got = Get-Tree $dir
    Check "$case`: folder holds the new version and what a person kept there" ($got -eq $want) "got $got, want $want"
    $entry = Get-ItemProperty -LiteralPath $uninstKey -ErrorAction SilentlyContinue
    Check "$case`: entry is for the new version" ($entry.InstallLocation -ieq $dir -and $entry.DisplayVersion -eq $version) "$($entry.InstallLocation)"
    $left = @($previewKey, $electronKey, $electronAppKey, $previewShortcut | Where-Object { Test-Path -LiteralPath $_ })
    Check "$case`: no entry and shortcut of an older version" ($left.Count -eq 0) ($left -join ', ')
    $target = if (Test-Path -LiteralPath $shortcut) { (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath } else { 'none' }
    Check "$case`: shortcut starts the new version" ($target -ieq (Join-Path $dir 'Marklore.exe')) $target
}

try {
    $portDir = Join-Path $runDir "portable"
    Expand-Archive -LiteralPath $zipPath -DestinationPath $portDir
    $portExe = Join-Path $portDir 'Marklore.exe'
    $portMcp = Join-Path $portDir 'marklore-mcp.exe'
    $appHash = (Get-FileHash -LiteralPath $portExe).Hash
    $mcpHash = (Get-FileHash -LiteralPath $portMcp).Hash

    # 1. Silent install into the per-run folder (/D= must come last and is not quoted).
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $setup = Start-Process -FilePath $setupPath -ArgumentList "/S", "/D=$instDir" -PassThru -Wait
    Check "setup /S exit code 0" ($setup.ExitCode -eq 0) "code $($setup.ExitCode)"
    Write-Host ("      install took {0:N1} s" -f $sw.Elapsed.TotalSeconds)

    $expectedFiles = @('LICENSE', 'Marklore.exe', 'marklore-mcp.exe', 'THIRD-PARTY-NOTICES.txt', $uninstName) | Sort-Object
    $actualFiles = @(Get-ChildItem -LiteralPath $instDir -Force -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name | Sort-Object)
    Check "install folder holds exactly the installed files" (($actualFiles -join '|') -eq ($expectedFiles -join '|')) ($actualFiles -join ', ')
    $empty = @($expectedFiles | Where-Object { -not (Test-Path -LiteralPath (Join-Path $instDir $_)) -or (Get-Item -LiteralPath (Join-Path $instDir $_)).Length -le 0 })
    Check "installed files are non-empty" ($empty.Count -eq 0) ($empty -join ', ')
    $installedExe = Join-Path $instDir 'Marklore.exe'
    $installedMcp = Join-Path $instDir 'marklore-mcp.exe'
    if (Test-Path -LiteralPath $installedExe) {
        Check "installed Marklore.exe matches the portable one" ((Get-FileHash -LiteralPath $installedExe).Hash -eq (Get-FileHash -LiteralPath (Join-Path $portDir 'Marklore.exe')).Hash)
    }
    if ((Test-Path -LiteralPath $installedExe) -and (Test-Path -LiteralPath $installedMcp)) {
        $appVer = [Diagnostics.FileVersionInfo]::GetVersionInfo($installedExe)
        $mcpVer = [Diagnostics.FileVersionInfo]::GetVersionInfo($installedMcp)
        Check "installed marklore-mcp.exe matches app version and description" ($mcpVer.ProductVersion -eq $version -and $mcpVer.FileVersion -eq $appVer.FileVersion -and $mcpVer.ProductName -eq 'Marklore' -and $mcpVer.FileDescription -eq 'Marklore AI connection') "ver='$($mcpVer.ProductVersion)' fileVer='$($mcpVer.FileVersion)' desc='$($mcpVer.FileDescription)'"
    }

    Check "Start menu shortcut exists" (Test-Path -LiteralPath $shortcut) $shortcut
    if (Test-Path -LiteralPath $shortcut) {
        $target = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
        Check "Start menu shortcut targets the installed exe" ($target -ieq $installedExe) $target
    }

    $reg = Get-ItemProperty -LiteralPath $uninstKey -ErrorAction SilentlyContinue
    Check "HKCU uninstall entry exists" ($null -ne $reg) $uninstKey
    $uninstExe = Join-Path $instDir $uninstName
    if ($reg) {
        $want = [ordered]@{
            DisplayName          = 'Marklore'
            DisplayVersion       = $version
            Publisher            = 'eigenfold'
            DisplayIcon          = "`"$installedExe`",0"
            InstallLocation      = $instDir
            UninstallString      = "`"$uninstExe`""
            QuietUninstallString = "`"$uninstExe`" /S"
            NoModify             = 1
            NoRepair             = 1
        }
        foreach ($k in $want.Keys) {
            Check "uninstall entry $k" ("$($reg.$k)" -ieq "$($want[$k])") "got '$($reg.$k)', want '$($want[$k])'"
        }
        Check "uninstall entry EstimatedSize > 0" ([int]$reg.EstimatedSize -gt 0) "$($reg.EstimatedSize)"
    }

    # 2. Launch the installed copy and verify marklore-mcp.exe.
    if (Test-Path -LiteralPath $installedExe) { Test-Launch "installed" $installedExe }
    if (Test-Path -LiteralPath $installedMcp) { Test-McpInitialize "installed" $installedMcp }
    $afterRun = @(Get-ChildItem -LiteralPath $instDir -Force -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name | Sort-Object)
    Check "installed app wrote nothing into the install folder" (($afterRun -join '|') -eq ($expectedFiles -join '|')) ($afterRun -join ', ')

    # 2b. Both targets must be replaceable before setup changes either one.
    Test-InstalledHashes "first install"
    Set-PreviousPrograms
    $prevAppHash = (Get-FileHash -LiteralPath $installedExe).Hash
    $prevMcpHash = (Get-FileHash -LiteralPath $installedMcp).Hash
    # Run a copy with _?= so the exit code belongs to the actual uninstaller.
    $uninstallCopy = Join-Path $runDir $uninstName
    Copy-Item -LiteralPath $uninstExe -Destination $uninstallCopy
    (Get-Item -LiteralPath $installedExe).IsReadOnly = $true
    (Get-Item -LiteralPath $uninstExe).IsReadOnly = $true
    $locked = [IO.File]::Open($installedMcp, 'Open', 'Read', 'None')
    try {
        $blocked = Start-Process -FilePath $setupPath -ArgumentList "/S", "/D=$instDir" -PassThru -Wait
        Check "setup stops when marklore-mcp.exe stays locked" ($blocked.ExitCode -ne 0)
        Check "blocked setup leaves the app intact" ((Get-FileHash -LiteralPath $installedExe).Hash -eq $prevAppHash)
        Check "blocked setup restores the read-only app" (Get-Item -LiteralPath $installedExe).IsReadOnly
        Check "blocked setup restores the read-only uninstaller" (Get-Item -LiteralPath $uninstExe).IsReadOnly
        $blocked = Start-Process -FilePath $uninstallCopy -ArgumentList "/S", "_?=$instDir" -PassThru -Wait
        Check "uninstall stops when marklore-mcp.exe stays locked" ($blocked.ExitCode -ne 0)
        Check "blocked uninstall restores the read-only app" (Get-Item -LiteralPath $installedExe).IsReadOnly
        Check "blocked uninstall restores the read-only uninstaller" (Get-Item -LiteralPath $uninstExe).IsReadOnly
    }
    finally { $locked.Dispose() }
    Check "blocked setup and uninstall preserve both programs" (((Get-FileHash -LiteralPath $installedExe).Hash -eq $prevAppHash) -and ((Get-FileHash -LiteralPath $installedMcp).Hash -eq $prevMcpHash))
    Check "blocked setup and uninstall keep the uninstall entry" ((Test-Path -LiteralPath $uninstExe) -and ((Get-ItemProperty -LiteralPath $uninstKey).QuietUninstallString -eq $reg.QuietUninstallString))

    # Once setup has passed its probes and copies files beside the live names,
    # keep marklore-mcp.exe from being replaced. It comes after the app. A setup
    # that was faster than the lock succeeds: start again from the old programs.
    # Without an uninstaller the folder looks like a portable copy. An installed
    # copy gets its new uninstaller before anything else. A killed copy starts
    # from what a setup killed between the two programs leaves: the new app, and
    # the old one in the copy that setup keeps.
    $texts = @('LICENSE', 'THIRD-PARTY-NOTICES.txt') | ForEach-Object { Join-Path $instDir $_ }
    $textHashes = @($texts | ForEach-Object { (Get-FileHash -LiteralPath $_).Hash })
    $uninstHash = (Get-FileHash -LiteralPath $uninstallCopy).Hash
    $setupFile = Join-Path $instDir 'marklore-setup'
    foreach ($copy in 'portable', 'installed', 'killed') {
        $stopped = $false
        for ($try = 1; $try -le 5 -and -not $stopped; $try++) {
            if ($try -gt 1) { Set-PreviousPrograms }
            Remove-Item -LiteralPath $uninstExe -Force -ErrorAction SilentlyContinue
            if ($copy -ne 'portable') { [IO.File]::WriteAllText($uninstExe, 'previous file') }
            foreach ($path in $texts) { [IO.File]::WriteAllText($path, 'previous file') }
            if ($copy -eq 'killed') {
                $prevAppHash = (Get-FileHash -LiteralPath $installedExe).Hash
                $prevMcpHash = (Get-FileHash -LiteralPath $installedMcp).Hash
                [IO.File]::Move($installedExe, "$setupFile-old-app.tmp")
                Copy-Item -LiteralPath $portExe -Destination $installedExe
                Copy-Item -LiteralPath $portMcp -Destination "$setupFile-new-mcp.tmp"
                foreach ($name in 'part', 'new-license', 'new-notices') { [IO.File]::WriteAllText("$setupFile-$name.tmp", 'killed setup') }
                foreach ($name in 'old-app', 'part') { (Get-Item -LiteralPath "$setupFile-$name.tmp").IsReadOnly = $true }
            }
            # The file that setup finds, and the copy that it puts back first.
            $prevAppIds = @($installedExe, "$setupFile-old-app.tmp") | Where-Object { Test-Path -LiteralPath $_ } | ForEach-Object { Get-FileId $_ }
            $setup = Start-Process -FilePath $setupPath -ArgumentList "/S", "/D=$instDir" -PassThru
            $null = $setup.Handle
            $locked = $null
            try {
                $clock = [Diagnostics.Stopwatch]::StartNew()
                while (-not $setup.HasExited -and $clock.Elapsed.TotalSeconds -lt 120 -and -not [IO.File]::Exists("$setupFile-new-app.tmp")) { Start-Sleep -Milliseconds 1 }
                try { $locked = [IO.File]::Open($installedMcp, 'Open', 'Read', 'Read') } catch {}
                if (-not $setup.WaitForExit(120000)) {
                    $setup.Kill()
                    throw "setup with a locked marklore-mcp.exe did not end"
                }
            }
            finally { if ($locked) { $locked.Dispose() } }
            $stopped = $setup.ExitCode -ne 0
        }
        Check "setup of a $copy copy reports that marklore-mcp.exe could not be replaced" $stopped "code $($setup.ExitCode) after $($try - 1) tries"
        Check "stopped setup of a $copy copy had replaced the app and puts it back" ((Get-FileHash -LiteralPath $installedExe).Hash -eq $prevAppHash -and $prevAppIds -notcontains (Get-FileId $installedExe))
        Check "stopped setup of a $copy copy leaves marklore-mcp.exe intact" ((Get-FileHash -LiteralPath $installedMcp).Hash -eq $prevMcpHash)
        Check "stopped setup of a $copy copy leaves the license texts intact" (@($texts | Where-Object { [IO.File]::ReadAllText($_) -ne 'previous file' }).Count -eq 0)
        $afterStop = @(Get-ChildItem -LiteralPath $instDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
        $wantFiles = @($expectedFiles | Where-Object { $copy -ne 'portable' -or $_ -ne $uninstName })
        Check "stopped setup of a $copy copy leaves no temporary files" (($afterStop -join '|') -eq ($wantFiles -join '|')) ($afterStop -join ', ')
    }
    Check "stopped setup of an installed copy had written the new uninstaller" ((Get-FileHash -LiteralPath $uninstExe).Hash -eq $uninstHash)

    # A folder in the place of LICENSE, made after the probes, stops setup once
    # both programs are there. They go again where nothing could uninstall them,
    # so a watcher keeps note that they had their names. A file that was there
    # before a first setup comes back.
    foreach ($copy in 'new', 'installed') {
        $otherDir = Join-Path $runDir "stopped-$copy"
        $blocker = Join-Path $otherDir 'LICENSE'
        $programs = 'Marklore.exe', 'marklore-mcp.exe'
        $stopped = $false
        for ($try = 1; $try -le 5 -and -not $stopped; $try++) {
            if (Test-Path -LiteralPath $otherDir) { Remove-Item -LiteralPath $otherDir -Recurse -Force }
            [void][IO.Directory]::CreateDirectory($otherDir)
            $before = Join-Path $otherDir $(if ($copy -eq 'installed') { $uninstName } else { 'marklore-mcp.exe' })
            [IO.File]::WriteAllText($before, 'previous file')
            $named = @()
            $watcher = New-Object IO.FileSystemWatcher $otherDir
            $watcher.NotifyFilter = [IO.NotifyFilters]::FileName
            Register-ObjectEvent -InputObject $watcher -EventName Renamed -SourceIdentifier smoke-named
            try {
                $watcher.EnableRaisingEvents = $true
                $setup = Start-Process -FilePath $setupPath -ArgumentList "/S", "/D=$otherDir" -PassThru
                $null = $setup.Handle
                $clock = [Diagnostics.Stopwatch]::StartNew()
                while (-not $setup.HasExited -and $clock.Elapsed.TotalSeconds -lt 120 -and -not [IO.File]::Exists((Join-Path $otherDir 'marklore-setup-new-app.tmp'))) { Start-Sleep -Milliseconds 1 }
                try { [void][IO.Directory]::CreateDirectory($blocker) } catch {}
                if (-not $setup.WaitForExit(120000)) {
                    $setup.Kill()
                    throw "setup with a folder named LICENSE did not end"
                }
                # The notes can come a moment after the end of setup.
                $clock.Restart()
                do {
                    Start-Sleep -Milliseconds 50
                    $named = @(Get-Event -SourceIdentifier smoke-named -ErrorAction SilentlyContinue | ForEach-Object { $_.SourceEventArgs.Name })
                    $missing = @($programs | Where-Object { $named -notcontains $_ })
                } while ($missing.Count -gt 0 -and $clock.Elapsed.TotalSeconds -lt 5)
            }
            finally {
                Unregister-Event -SourceIdentifier smoke-named
                Get-Event -SourceIdentifier smoke-named -ErrorAction SilentlyContinue | Remove-Event
                $watcher.Dispose()
            }
            $stopped = $setup.ExitCode -ne 0 -and $missing.Count -eq 0 -and (Test-Path -LiteralPath $blocker -PathType Container)
        }
        Check "setup of a $copy copy writes both programs and reports that LICENSE could not be written" $stopped "code $($setup.ExitCode) after $($try - 1) tries, named: $($named -join ', ')"
        $left = @(Get-ChildItem -LiteralPath $otherDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
        $wantLeft = @(if ($copy -eq 'installed') { @('LICENSE', 'Marklore.exe', 'marklore-mcp.exe', $uninstName) | Sort-Object } else { 'LICENSE', 'marklore-mcp.exe' })
        Check "setup of a $copy copy stopped at LICENSE leaves the right files" (($left -join '|') -eq ($wantLeft -join '|')) ($left -join ', ')
        if ($copy -eq 'new') { Check "stopped first setup puts back the file it replaced" ([IO.File]::ReadAllText($before) -eq 'previous file') }
    }

    foreach ($path in @($uninstExe) + $texts) {
        (Get-Item -LiteralPath $path).IsReadOnly = $false
        [IO.File]::WriteAllText($path, 'previous file')
    }
    foreach ($path in @($installedExe, $installedMcp, $uninstExe) + $texts) {
        (Get-Item -LiteralPath $path).IsReadOnly = $true
    }
    $reinstall = Start-Process -FilePath $setupPath -ArgumentList "/S", "/D=$instDir" -PassThru -Wait
    Check "reinstall replaces read-only programs and uninstaller" ($reinstall.ExitCode -eq 0 -and -not (Get-Item -LiteralPath $installedExe).IsReadOnly -and -not (Get-Item -LiteralPath $installedMcp).IsReadOnly -and -not (Get-Item -LiteralPath $uninstExe).IsReadOnly)
    Test-InstalledHashes "read-only reinstall"
    Check "read-only reinstall writes a new uninstaller" ((Get-FileHash -LiteralPath $uninstExe).Hash -eq $uninstHash)
    Check "read-only reinstall writes new license texts" ((@($texts | ForEach-Object { (Get-FileHash -LiteralPath $_).Hash }) -join '|') -eq ($textHashes -join '|') -and @($texts | Where-Object { (Get-Item -LiteralPath $_).IsReadOnly }).Count -eq 0)
    $afterReinstall = @(Get-ChildItem -LiteralPath $instDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
    Check "reinstall leaves no temporary files" (($afterReinstall -join '|') -eq ($expectedFiles -join '|')) ($afterReinstall -join ', ')

    # 2c. Reinstall silently while marklore-mcp.exe is running with open stdin.
    if (Test-Path -LiteralPath $installedMcp) {
        Set-PreviousPrograms
        $busyProc = Start-McpProcess $installedMcp (Join-Path $runDir "mcp-reinstall")
        try {
            Send-McpInitialize $busyProc "reinstall"
            $reinstall = Start-Process -FilePath $setupPath -ArgumentList "/S", "/D=$instDir" -PassThru -Wait
            Check "reinstall /S over running marklore-mcp.exe exit code 0" ($reinstall.ExitCode -eq 0) "code $($reinstall.ExitCode)"
            $closed = $busyProc.WaitForExit(15000)
            Check "reinstall stopped running marklore-mcp.exe" $closed
            Check "marklore-mcp.exe intact after reinstall" ((Test-Path -LiteralPath $installedMcp) -and (Get-Item -LiteralPath $installedMcp).Length -gt 0)
            Test-InstalledHashes "running MCP reinstall"
        }
        finally {
            if (-not $busyProc.HasExited) {
                try { $busyProc.Kill() } catch {}
                [void]$busyProc.WaitForExit(5000)
            }
            $busyProc.Dispose()
        }
    }

    # 3. Launch both unpacked portable executables the same way.
    $portFiles = @(Get-ChildItem -LiteralPath $portDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
    Check "portable zip unpacks Marklore.exe and marklore-mcp.exe" ((Test-Path -LiteralPath $portExe) -and (Test-Path -LiteralPath $portMcp)) ($portFiles -join ', ')
    if (Test-Path -LiteralPath $portExe) { Test-Launch "portable" $portExe }
    if (Test-Path -LiteralPath $portMcp) { Test-McpInitialize "portable" $portMcp }
    $portAfter = @(Get-ChildItem -LiteralPath $portDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
    Check "portable app wrote nothing beside its exe" (($portAfter -join '|') -eq ($portFiles -join '|')) ($portAfter -join ', ')

    # 4. Silent uninstall through the registered QuietUninstallString. The NSIS
    # uninstaller copies itself to %TEMP% and returns at once, so wait for its effects.
    $quiet = if ($reg) { [regex]::Match("$($reg.QuietUninstallString)", '^"([^"]+)" /S$') } else { $null }
    if ($quiet -and $quiet.Success -and (Test-Path -LiteralPath $quiet.Groups[1].Value)) {
        $updateDir = Join-Path $instDir 'marklore-gate-update'
        New-Item -ItemType Directory -Path $updateDir | Out-Null
        $backup = Join-Path $updateDir 'previous-mcp-123-1.exe'
        Copy-Item -LiteralPath $installedMcp -Destination $backup
        [IO.File]::WriteAllText((Join-Path $updateDir 'previous-123.exe'), "old program")
        $pending = Join-Path $updateDir 'pending'
        # The list names all but previous-123.exe, which only the record names.
        [IO.File]::WriteAllText($pending, "$version`n$('0' * 64)`n`nprevious-123.exe`nunchanged`nMarklore.exe`n`n`n")
        $updateList = Join-Path $updateDir 'marklore-update-files.txt'
        [IO.File]::WriteAllText($updateList, "previous-mcp-123-1.exe`nnew.exe`nnew-mcp.exe`npending.next`n")
        foreach ($file in @('new.exe', 'new-mcp.exe', 'pending.next')) {
            [IO.File]::WriteAllText((Join-Path $updateDir $file), "staged file")
        }
        [IO.File]::WriteAllText((Join-Path $updateDir 'update.lock'), "")
        (Get-Item -LiteralPath $backup).IsReadOnly = $true
        (Get-Item -LiteralPath $uninstExe).IsReadOnly = $true
        $locked = [IO.File]::Open($pending, 'Open', 'Read', 'None')
        try {
            $blocked = Start-Process -FilePath $uninstallCopy -ArgumentList "/S", "_?=$instDir" -PassThru -Wait
            Check "locked record stops uninstall" ($blocked.ExitCode -ne 0)
            Check "blocked uninstall keeps the backup read-only" (Get-Item -LiteralPath $backup).IsReadOnly
            Check "blocked uninstall keeps the uninstaller read-only" (Get-Item -LiteralPath $uninstExe).IsReadOnly
            Check "blocked uninstall keeps registration" ((Test-Path -LiteralPath $uninstKey) -and (Test-Path -LiteralPath $uninstExe))
            Test-InstalledHashes "blocked uninstall"
        }
        finally { $locked.Dispose() }
        (Get-Item -LiteralPath $backup).IsReadOnly = $false
        $renamedProc = $null
        $oldProc = Start-McpProcess $backup (Join-Path $runDir "mcp-backup")
        try {
            Send-McpInitialize $oldProc "update backup"
            $renamedProc = Start-McpProcess $installedMcp (Join-Path $runDir "mcp-renamed")
            Send-McpInitialize $renamedProc "before rename"
            $renamedBackup = Join-Path $updateDir "previous-mcp-$($renamedProc.Id).exe"
            [IO.File]::AppendAllText($updateList, "previous-mcp-$($renamedProc.Id).exe`n")
            [IO.File]::Move($installedMcp, $renamedBackup)
            Copy-Item -LiteralPath $portMcp -Destination $installedMcp
            foreach ($path in @($installedExe, $installedMcp, $uninstExe) + $texts) {
                (Get-Item -LiteralPath $path).IsReadOnly = $true
            }
            # What a setup killed after both programs leaves goes with the rest.
            foreach ($name in 'old-app', 'new-license', 'new-notices') { [IO.File]::WriteAllText("$setupFile-$name.tmp", 'killed setup') }
            (Get-Item -LiteralPath "$setupFile-old-app.tmp").IsReadOnly = $true
            Check "renamed MCP still running before uninstall" (-not $renamedProc.HasExited -and (Test-Path -LiteralPath $renamedBackup))
            $sw = [Diagnostics.Stopwatch]::StartNew()
            $un = Start-Process -FilePath $quiet.Groups[1].Value -ArgumentList "/S" -PassThru -Wait
            Check "uninstaller /S exit code 0" ($un.ExitCode -eq 0) "code $($un.ExitCode)"
            Check "uninstall stops the running update backup" ($oldProc.WaitForExit(15000))
            Check "uninstall stops MCP renamed after launch" ($renamedProc.WaitForExit(15000))
        }
        finally {
            if ($renamedProc) {
                if (-not $renamedProc.HasExited) {
                    try { $renamedProc.Kill() } catch {}
                    [void]$renamedProc.WaitForExit(5000)
                }
                $renamedProc.Dispose()
            }
            if (-not $oldProc.HasExited) {
                try { $oldProc.Kill() } catch {}
                [void]$oldProc.WaitForExit(5000)
            }
            $oldProc.Dispose()
        }
        $gone = Wait-Until 60 { -not (Test-Path -LiteralPath $instDir) -and -not (Test-Path -LiteralPath $uninstKey) }
        Write-Host ("      uninstall took {0:N1} s" -f $sw.Elapsed.TotalSeconds)
        $left = @(Get-ChildItem -LiteralPath $instDir -Force -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name)
        Check "uninstall removed the update backups" (-not (Test-Path -LiteralPath $updateDir))
        Check "uninstall removed both read-only programs and uninstaller" (-not (Test-Path -LiteralPath $installedExe) -and -not (Test-Path -LiteralPath $installedMcp) -and -not (Test-Path -LiteralPath $uninstExe))
        Check "install folder removed" (-not (Test-Path -LiteralPath $instDir)) ($left -join ', ')
        Check "HKCU uninstall entry removed" (-not (Test-Path -LiteralPath $uninstKey))
        Check "Start menu shortcut removed" (-not (Test-Path -LiteralPath $shortcut))
        if (-not $gone) { Write-Host "      uninstall did not finish within 60 s" }

        # 5. Files that no update made stay, whatever their names. The exit code
        # says nothing here: the uninstall entry is gone already.
        $otherUpdate = Join-Path $runDir 'other files\marklore-gate-update'
        [void][IO.Directory]::CreateDirectory($otherUpdate)
        $others = @('new.exe', 'pending', 'previous-7.exe', 'previous-mcp-9.exe', 'update.lock')
        foreach ($file in $others + 'previous-8.exe') {
            [IO.File]::WriteAllText((Join-Path $otherUpdate $file), "other file")
        }
        # The last line was cut short, so no update made that file.
        [IO.File]::WriteAllText((Join-Path $otherUpdate 'marklore-update-files.txt'), "previous-8.exe`nprevious-mcp-9.exe")
        [void](Start-Process -FilePath $uninstallCopy -ArgumentList "/S", "_?=$(Split-Path $otherUpdate -Parent)" -PassThru -Wait)
        $kept = @(Get-ChildItem -LiteralPath $otherUpdate -Force -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name | Sort-Object)
        Check "uninstall keeps files that no update made" (($kept -join '|') -eq ($others -join '|')) ($kept -join ', ')
    } else {
        Check "registered quiet uninstaller found" $false "$($reg.QuietUninstallString)"
    }

    # 6. The older versions. Each case starts without any version.
    $previewUninstaller = New-OldUninstaller 'old-preview' '0.7.0' @'
  ReadRegStr $1 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Marklore"
  StrCmp $1 '"$INSTDIR\Marklore.exe" --background' 0 +2
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Marklore"
  Delete "$SMPROGRAMS\Marklore Preview.lnk"
  Delete "$INSTDIR\Marklore.exe"
  Delete "$INSTDIR\marklore-mcp.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\Uninstall Marklore.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\MarklorePreview"
'@
    $electronUninstaller = New-OldUninstaller 'old-electron' '0.6.8' (@'
  ReadRegStr $1 HKCU "Software\@GUID@" "InstallLocation"
  StrCmp $1 "" +2
    StrCpy $INSTDIR $1
  RMDir /r "$INSTDIR"
  Delete "$SMPROGRAMS\Marklore.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\@GUID@"
  DeleteRegKey HKCU "Software\@GUID@"
'@).Replace('@GUID@', $electronGuid)
    $newRegistrations = { param($dir) "`"$dir\Marklore.exe`",0|`"$dir\Marklore.exe`" `"%1`"|`"$dir\Marklore.exe`" --background" }

    $case = 'preview in the old default folder'
    Clear-Versions
    New-Preview $previewDefaultDir
    Set-Registrations $previewDefaultDir
    $settings = 'marklore.data', 'marklore-gate.settings', 'fonts'
    foreach ($name in $settings) { [IO.File]::WriteAllText((Join-Path $previewDefaultDir $name), "own $name") }
    $code = Invoke-Setup '/S'
    Check "$case`: exit code 0" ($code -eq 0) "code $code"
    Test-OnlyNewVersion $case $defaultDir $settings
    Check "$case`: settings beside the program are unchanged" (@($settings | Where-Object { (Get-Content -LiteralPath (Join-Path $defaultDir $_) -ErrorAction SilentlyContinue) -ne "own $_" }).Count -eq 0)
    Check "$case`: old folder keeps only what a person kept there" ((Get-Tree $previewDefaultDir) -eq ($ownFiles -join '|')) (Get-Tree $previewDefaultDir)
    $got = @(Get-Registrations) -join '|'
    Check "$case`: Open with and the start at sign-in name the new program" ($got -eq (& $newRegistrations $defaultDir)) $got

    $case = 'preview in a chosen folder'
    Clear-Versions
    $dir = Join-Path $runDir 'chosen preview'
    New-Preview $dir
    [IO.File]::WriteAllText((Join-Path $dir 'marklore-gate.settings'), 'own settings')
    $code = Invoke-Setup '/S'
    Check "$case`: exit code 0" ($code -eq 0) "code $code"
    Test-OnlyNewVersion $case $dir ($ownFiles + 'marklore-gate.settings')
    Check "$case`: default folder is not used" (-not (Test-Path -LiteralPath $defaultDir))
    $got = @(Get-Registrations | Where-Object { $_ }) -join '|'
    Check "$case`: Open with and the start at sign-in stay off" ($got -eq '') $got

    $case = 'update by Electron itself'
    Clear-Versions
    $dir = Join-Path $runDir 'chosen electron'
    New-Electron $dir
    Set-Registrations $dir
    $code = Invoke-Setup '/S', '/currentuser', '--updated', "/D=$dir"
    Check "$case`: exit code 0" ($code -eq 0) "code $code"
    Test-OnlyNewVersion $case $dir $ownFiles
    $got = @(Get-Registrations) -join '|'
    Check "$case`: Open with and the start at sign-in stay on" ($got -eq (& $newRegistrations $dir)) $got

    $case = 'Electron in its default folder'
    Clear-Versions
    New-Electron $defaultDir
    $code = Invoke-Setup '/S'
    Check "$case`: exit code 0" ($code -eq 0) "code $code"
    Test-OnlyNewVersion $case $defaultDir $ownFiles

    $case = 'Electron in a chosen folder and a preview'
    Clear-Versions
    $dir = Join-Path $runDir 'both electron'
    New-Electron $dir
    New-Preview $previewDefaultDir
    $code = Invoke-Setup '/S'
    Check "$case`: exit code 0" ($code -eq 0) "code $code"
    Test-OnlyNewVersion $case $dir $ownFiles
    Check "$case`: old folder of the preview keeps only what a person kept there" ((Get-Tree $previewDefaultDir) -eq ($ownFiles -join '|')) (Get-Tree $previewDefaultDir)

    # A silent setup stops no program of an older version: it waits, then gives up.
    foreach ($old in 'Electron', 'preview') {
        $case = "running $old in another folder"
        Clear-Versions
        $dir = Join-Path $runDir "running $old"
        $newDir = Join-Path $runDir "beside $old"
        & "New-$old" $dir
        Set-Registrations $dir
        $before = Get-Tree $dir
        $running = Start-McpProcess (Join-Path $dir 'Marklore.exe') (Join-Path $runDir "running-data-$old")
        try {
            $code = Invoke-Setup '/S', "/D=$newDir"
            Check "$case`: exit code 2" ($code -eq 2) "code $code"
            Check "$case`: it still runs" (-not $running.HasExited)
        }
        finally {
            if (-not $running.HasExited) { $running.Kill() }
            [void]$running.WaitForExit(5000)
            $running.Dispose()
        }
        $oldKey = if ($old -eq 'Electron') { $electronKey } else { $previewKey }
        Check "$case`: nothing changed" ((Get-Tree $dir) -eq $before -and (Test-Path -LiteralPath $oldKey) -and
            -not (Test-Path -LiteralPath $uninstKey) -and -not (Test-Path -LiteralPath $newDir)) (Get-Tree $dir)
        $code = Invoke-Setup '/S', "/D=$newDir"
        Check "$case`: exit code 0 once it is closed" ($code -eq 0) "code $code"
        Test-OnlyNewVersion $case $newDir @()
        Check "$case`: old folder keeps only what a person kept there" ((Get-Tree $dir) -eq ($ownFiles -join '|')) (Get-Tree $dir)
        $got = @(Get-Registrations) -join '|'
        Check "$case`: Open with and the start at sign-in name the new program" ($got -eq (& $newRegistrations $newDir)) $got
    }

    $case = 'second run after a file of Electron was in use'
    Clear-Versions
    $dir = Join-Path $runDir 'locked electron'
    New-Electron $dir
    $locked = [IO.File]::Open((Join-Path $dir 'resources\app.asar'), 'Open', 'Read', 'None')
    try { $code = Invoke-Setup '/S', "/D=$dir" } finally { $locked.Dispose() }
    Check "$case`: first run says that an older version is left" ($code -eq 3) "code $code"
    Check "$case`: first run leaves the new program" ((Test-Hash (Join-Path $dir 'Marklore.exe') $appHash) -and (Test-Path -LiteralPath $uninstKey))
    Check "$case`: first run deletes nothing of a person" ((Get-Content -LiteralPath (Join-Path $dir 'data\note.md') -ErrorAction SilentlyContinue) -eq 'old data\note.md')
    $code = Invoke-Setup '/S'
    Check "$case`: exit code 0" ($code -eq 0) "code $code"
    Test-OnlyNewVersion $case $dir $ownFiles

    # What a setup killed among the files of Electron leaves, finished by a
    # setup into the same folder and by one into another.
    foreach ($where in 'same', 'another') {
        $case = "second run into $where folder after a killed setup"
        Clear-Versions
        $dir = Join-Path $runDir "killed electron $where"
        New-Electron $dir
        $setupFile = Join-Path $dir 'marklore-setup-old-electron'
        Move-Item -LiteralPath (Join-Path $dir $uninstName) -Destination "$setupFile.tmp"
        Copy-Item -LiteralPath $uninstallCopy -Destination (Join-Path $dir $uninstName)
        Copy-Item -LiteralPath $portExe -Destination (Join-Path $dir 'Marklore.exe') -Force
        Copy-Item -LiteralPath $portMcp -Destination (Join-Path $dir 'marklore-mcp.exe')
        [void][IO.Directory]::CreateDirectory("$setupFile\resources")
        [IO.File]::Move((Join-Path $dir 'resources.pak'), "$setupFile\resources.pak")
        [IO.File]::Move((Join-Path $dir 'resources\app.asar'), "$setupFile\resources\app.asar")
        $newDir = if ($where -eq 'same') { $dir } else { Join-Path $runDir 'after killed' }
        $code = Invoke-Setup '/S', "/D=$newDir"
        Check "$case`: exit code 0" ($code -eq 0) "code $code"
        if ($where -eq 'same') {
            Test-OnlyNewVersion $case $dir $ownFiles
        } else {
            Test-OnlyNewVersion $case $newDir @()
            Check "$case`: old folder keeps only what a person kept there" ((Get-Tree $dir) -eq ($ownFiles -join '|')) (Get-Tree $dir)
        }
    }

    $case = 'preview installed over Electron'
    Clear-Versions
    $dir = Join-Path $runDir 'mixed'
    New-Electron $dir
    New-Preview $dir
    $code = Invoke-Setup '/S', "/D=$dir"
    Check "$case`: setup says that an older version is left" ($code -eq 3) "code $code"
    Check "$case`: new program is installed" (Test-Hash (Join-Path $dir 'Marklore.exe') $appHash)
    Check "$case`: no file is deleted by an uninstaller that is not Electron's" ((Test-Path -LiteralPath (Join-Path $dir 'resources\app.asar')) -and (Test-Path -LiteralPath (Join-Path $dir 'my file.txt')))

    $case = 'uninstall of a copy that another one replaced'
    Clear-Versions
    $first = Join-Path $runDir 'first copy'
    $second = Join-Path $runDir 'second copy'
    foreach ($dir in $first, $second) {
        $code = Invoke-Setup '/S', "/D=$dir"
        Check "$case`: setup exit code 0" ($code -eq 0) "code $code"
    }
    $un = Start-Process -FilePath $uninstallCopy -ArgumentList "/S", "_?=$first" -PassThru -Wait
    Check "$case`: exit code 0" ($un.ExitCode -eq 0) "code $($un.ExitCode)"
    Check "$case`: its folder is gone" (-not (Test-Path -LiteralPath $first)) (Get-Tree $first)
    Test-OnlyNewVersion $case $second @()
    Clear-Versions
}
finally {
    Remove-Item -LiteralPath $runDir -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ("summary: {0} failed" -f $failed)
if ($failed -gt 0) { exit 1 }
