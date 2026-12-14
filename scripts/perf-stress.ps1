<#
.SYNOPSIS
  Stress benchmark runner (T232/T255) for marklore-gate, Electron Marklore, and Quiet.md.

.DESCRIPTION
  Runs four stress scenarios against a deterministic ~1000-note library + ~3 MB note:
    S1: Open the 1000-note library, wait for index and backlinks to settle.
    S2: Open 20+ tabs from that library (math-, image-, table-, code-, and link-heavy).
    S3: Open the multi-MB note (big-3mb.md) and scroll to the end.
    S4: Idle after S1-S3 (default 600 s; configurable via -IdleSeconds).

  Samples the entire process tree at -SampleIntervalSec (private bytes, working set,
  cumulative CPU seconds, handle count, process count), writes one CSV per scenario,
  and emits a Markdown + JSON summary (start, peak, end, delta).

  Always isolates app data into scratch folders (MARKLORE_DATA_DIR + FOLIO_DATA_DIR
  for gate, FOLIO_DATA_DIR for Electron, QUIET_MD_HOME for Quiet.md). Never touches
  %APPDATA%\Marklore, %APPDATA%\Marklore-Electron, or personal notes.

.EXAMPLE
  # Gate smoke run (60 s idle, 1 s sampling, hidden --script window)
  powershell -ExecutionPolicy Bypass -File scripts/perf-stress.ps1 `
    -App gate `
    -Exe .\target\x86_64-pc-windows-msvc\gate\marklore-gate.exe `
    -ScratchDir <scratch-dir> `
    -IdleSeconds 60 -SampleIntervalSec 1 -Smoke `
    -SummaryOut <scratch-dir>\smoke-summary.md
#>
[CmdletBinding()]
param(
    [ValidateSet("gate", "electron", "quiet")]
    [string]$App = "gate",
    [string]$Exe = "",
    [string]$ElectronAppDir = "",
    [string]$QuietCli = "",
    [Parameter(Mandatory = $true)]
    [string]$ScratchDir,
    [string]$LibraryDir = "",
    [string]$OutDir = "",
    [string]$SummaryOut = "",
    [double]$SampleIntervalSec = 1.0,
    [int]$IdleSeconds = 600,
    [int]$TabCount = 24,
    [string]$WindowSize = "1000x780",
    [int]$Seed = 20261209,
    [int]$ExternalPhaseSeconds = 20,
    [switch]$ManualCheckpoints,
    [switch]$SkipGenerate,
    [switch]$Smoke,
    [switch]$PrintCommandOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($SampleIntervalSec -lt 0.2) {
    throw "SampleIntervalSec must be >= 0.2 (got $SampleIntervalSec)."
}
if ($IdleSeconds -lt 5) {
    throw "IdleSeconds must be >= 5 (got $IdleSeconds)."
}
if ($TabCount -lt 1) {
    throw "TabCount must be >= 1 (got $TabCount)."
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$GenScript = Join-Path $PSScriptRoot "perf\gen-stress-library.ps1"
$SamplerScript = Join-Path $PSScriptRoot "perf\proc-sampler.ps1"

if (-not (Test-Path $GenScript)) { throw "Missing generator script: $GenScript" }
if (-not (Test-Path $SamplerScript)) { throw "Missing sampler helper: $SamplerScript" }

. $SamplerScript

function Normalize-StressPath([string]$Path) {
    return [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
}

function Assert-SafeOutputPath([string]$TargetPath, [string]$RepoPath) {
    $full = Normalize-StressPath $TargetPath
    $repo = Normalize-StressPath $RepoPath
    $blocked = @(
        $repo,
        (Normalize-StressPath $env:APPDATA),
        (Normalize-StressPath $env:LOCALAPPDATA),
        (Normalize-StressPath (Join-Path $env:USERPROFILE "Documents"))
    )
    foreach ($b in $blocked) {
        if (-not $b) { continue }
        if ($full.Equals($b, [System.StringComparison]::OrdinalIgnoreCase) -or
            $full.StartsWith($b + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to write scratch/output inside protected path '$b': '$full'"
        }
    }
    if ($full -match '(?i)\\OneDrive(\\|$)') {
        throw "Refusing to write scratch/output inside OneDrive: '$full'"
    }
}

Assert-SafeOutputPath $ScratchDir $RepoRoot
$ScratchDirFull = Normalize-StressPath $ScratchDir
if ($LibraryDir -eq "") {
    $LibraryDirFull = Join-Path $ScratchDirFull "lib-1k"
} else {
    Assert-SafeOutputPath $LibraryDir $RepoRoot
    $LibraryDirFull = Normalize-StressPath $LibraryDir
}
if ($OutDir -eq "") {
    $OutDirFull = Join-Path $ScratchDirFull ("stress-" + $App)
} else {
    Assert-SafeOutputPath $OutDir $RepoRoot
    $OutDirFull = Normalize-StressPath $OutDir
}
if ($SummaryOut -eq "") {
    $SummaryOutFull = Join-Path $OutDirFull "summary.md"
} else {
    Assert-SafeOutputPath $SummaryOut $RepoRoot
    $SummaryOutFull = Normalize-StressPath $SummaryOut
}

$ManifestPath = $LibraryDirFull + ".manifest.json"

function Get-GitShortRev([string]$RepoPath) {
    try {
        $rev = & git -C $RepoPath rev-parse --short HEAD 2>$null
        if ($LASTEXITCODE -eq 0 -and $rev) { return $rev.Trim() }
    } catch {}
    return ""
}

function Write-ElectronSessionFile([string]$Path, [string]$LibRoot, [string[]]$TabRels) {
    $tabsArr = New-Object System.Collections.Generic.List[object]
    $i = 1
    foreach ($rel in $TabRels) {
        $fullPath = Join-Path $LibRoot ($rel.Replace('/', '\'))
        $tabsArr.Add([pscustomobject]@{
            id      = "stress-tab-$i"
            fileId  = $fullPath
            name    = [System.IO.Path]::GetFileName($fullPath)
            mode    = "read"
            groupId = $null
            pane    = "primary"
        })
        $i++
    }
    $sessionObj = [pscustomobject]@{
        roots  = @($LibRoot)
        active = if ($tabsArr.Count -gt 0) { $tabsArr[$tabsArr.Count - 1].id } else { $null }
        tabs   = $tabsArr
    }
    Write-StressUtf8Lf $Path ($sessionObj | ConvertTo-Json -Depth 6)
}

# Print exact launch lines & data-dir configuration without starting any app
if ($PrintCommandOnly) {
    $dataDir = Join-Path $OutDirFull ("data-" + $App)
    switch ($App) {
        "gate" {
            $exeShow = if ($Exe -ne "") { $Exe } else { "<PATH_TO_MARKLORE_GATE_EXE>" }
            Write-Output "App: gate"
            Write-Output "Env: MARKLORE_DATA_DIR=$dataDir; FOLIO_DATA_DIR=$dataDir"
            Write-Output "Launch: Start-Process -FilePath '$exeShow' -ArgumentList @('--script', '<steps.txt>', '--size', '$WindowSize', '$LibraryDirFull') -PassThru -WindowStyle Hidden"
        }
        "electron" {
            $exeShow = if ($Exe -ne "") { $Exe } else { "<PATH_TO_MARKLORE_ELECTRON_EXE>" }
            $argLine = if ($ElectronAppDir -ne "") { "'$ElectronAppDir', '$LibraryDirFull'" } else { "'$LibraryDirFull'" }
            Write-Output "App: electron"
            Write-Output "Env: FOLIO_DATA_DIR=$dataDir"
            Write-Output "Session (optional S2 restore): $dataDir\session.json"
            Write-Output "Launch: Start-Process -FilePath '$exeShow' -ArgumentList @($argLine) -PassThru"
        }
        "quiet" {
            $exeShow = if ($Exe -ne "") { $Exe } else { "<PATH_TO_QUIET_MD_EXE>" }
            $cliShow = if ($QuietCli -ne "") { $QuietCli } else { "<PATH_TO_QUIET_CLI_EXE>" }
            Write-Output "App: quiet"
            Write-Output "Env: QUIET_MD_HOME=$dataDir"
            Write-Output "Prep CLI: & '$cliShow' folders add '$LibraryDirFull'"
            Write-Output "Launch: Start-Process -FilePath '$exeShow' -WindowStyle Minimized -PassThru"
        }
    }
    exit 0
}

if ($Exe -eq "") {
    throw "Parameter -Exe is required unless -PrintCommandOnly is specified."
}
$ExeFull = (Resolve-Path $Exe).Path

New-Item -ItemType Directory -Force -Path $ScratchDirFull | Out-Null
New-Item -ItemType Directory -Force -Path $OutDirFull | Out-Null

# Ensure deterministic stress library exists
if (-not $SkipGenerate -or -not (Test-Path $LibraryDirFull) -or -not (Test-Path $ManifestPath)) {
    Write-Host "Generating deterministic stress library under $LibraryDirFull (seed=$Seed)..."
    $manifest = & $GenScript -OutDir $LibraryDirFull -ManifestOut $ManifestPath -Seed $Seed -RepoRoot $RepoRoot
} else {
    Write-Host "Reusing existing stress library at $LibraryDirFull..."
    $manifest = (Get-Content -Raw -Encoding UTF8 $ManifestPath) | ConvertFrom-Json
}

$tabRels = @($manifest.tab_candidates | Select-Object -First $TabCount)
if ($tabRels.Count -lt $TabCount) {
    throw "Manifest only provides $($tabRels.Count) tab candidates, requested $TabCount."
}
$bigNoteRel = [string]$manifest.big_note_rel
$bigNoteFull = Join-Path $LibraryDirFull ($bigNoteRel.Replace('/', '\'))

$scenarioDefs = @(
    @{ Id = "S1"; File = "s1-open-library.csv";    Desc = "Open 1000-note library, index & backlinks settle" },
    @{ Id = "S2"; File = "s2-open-tabs.csv";       Desc = "Open $($tabRels.Count) tabs (math, image, table, code, links)" },
    @{ Id = "S3"; File = "s3-big-note-scroll.csv"; Desc = "Open multi-MB note ($bigNoteRel) & scroll to end" },
    @{ Id = "S4"; File = "s4-idle.csv";            Desc = "Idle ${IdleSeconds}s after S1-S3" }
)

$samplesByScenario = [ordered]@{
    S1 = New-Object System.Collections.Generic.List[object]
    S2 = New-Object System.Collections.Generic.List[object]
    S3 = New-Object System.Collections.Generic.List[object]
    S4 = New-Object System.Collections.Generic.List[object]
}

$diagNotes = New-Object System.Collections.Generic.List[string]
$gitRev = Get-GitShortRev $RepoRoot

if ($App -eq "gate") {
    $dataDir = Join-Path $OutDirFull "data-gate"
    $runDir  = Join-Path $OutDirFull ("run-gate-" + $PID)
    if (Test-Path $dataDir) { Remove-Item -Recurse -Force $dataDir }
    if (Test-Path $runDir)  { Remove-Item -Recurse -Force $runDir }
    New-Item -ItemType Directory -Force -Path $dataDir | Out-Null
    New-Item -ItemType Directory -Force -Path $runDir  | Out-Null

    $runExe = Join-Path $runDir "marklore-gate.exe"
    Copy-Item -Force $ExeFull $runExe

    $stepsPath = Join-Path $OutDirFull "gate-stress-steps.txt"
    $stepsSb = New-Object System.Text.StringBuilder
    [void]$stepsSb.Append("# Stress scenarios S1 -> S2 -> S3 -> S4 (generated by scripts/perf-stress.ps1)`n")
    [void]$stepsSb.Append("refresh off`n")
    # S1: open 1000-note library, wait for tree + library index/backlinks + motion idle
    [void]$stepsSb.Append("library-idle`n")
    [void]$stepsSb.Append("backlinks-wait`n")
    [void]$stepsSb.Append("motion-idle`n")
    [void]$stepsSb.Append("mem-stats s1-done`n")

    # S2: open 20+ diverse tabs from the library (refresh on so visible images decode)
    [void]$stepsSb.Append("refresh on`n")
    foreach ($rel in $tabRels) {
        [void]$stepsSb.Append("open-tab $rel`n")
        [void]$stepsSb.Append("wait 32`n")
        [void]$stepsSb.Append("wait-images`n")
    }
    [void]$stepsSb.Append("tab-state`n")
    [void]$stepsSb.Append("refresh off`n")
    [void]$stepsSb.Append("motion-idle`n")
    [void]$stepsSb.Append("mem-stats s2-done`n")

    # S3: open multi-MB note and scroll to end
    [void]$stepsSb.Append("refresh on`n")
    [void]$stepsSb.Append("open-tab $bigNoteRel`n")
    [void]$stepsSb.Append("wait 32`n")
    [void]$stepsSb.Append("wait-images`n")
    [void]$stepsSb.Append("scrollbar`n")
    [void]$stepsSb.Append("key ctrl-end`n")
    [void]$stepsSb.Append("wait 300`n")
    [void]$stepsSb.Append("refresh off`n")
    [void]$stepsSb.Append("motion-idle`n")
    [void]$stepsSb.Append("scrollbar`n")
    [void]$stepsSb.Append("state`n")
    [void]$stepsSb.Append("mem-stats s3-done`n")

    # S4: idle after S1-S3
    $idleMs = [long]$IdleSeconds * 1000
    [void]$stepsSb.Append("sleep $idleMs`n")
    [void]$stepsSb.Append("mem-stats s4-done`n")
    [void]$stepsSb.Append("close-window`n")

    Write-StressUtf8Lf $stepsPath $stepsSb.ToString()

    $prevMarkloreData = $env:MARKLORE_DATA_DIR
    $prevFolioData = $env:FOLIO_DATA_DIR
    $env:MARKLORE_DATA_DIR = $dataDir
    $env:FOLIO_DATA_DIR = $dataDir

    $logPath = Join-Path $dataDir "marklore-gate.log"
    $proc = $null
    try {
        Write-Host "Starting marklore-gate hidden (--script, --size $WindowSize, idle=${IdleSeconds}s, interval=${SampleIntervalSec}s)..."
        $proc = Start-Process -FilePath $runExe `
            -ArgumentList @("--script", $stepsPath, "--size", $WindowSize, $LibraryDirFull) `
            -PassThru -WindowStyle Hidden

        $tracker = New-ProcessTreeTracker $proc.Id
        $phaseOrder = @("S1", "S2", "S3", "S4")
        $phaseMarkers = @{
            S1 = "mem-stats s1-done"
            S2 = "mem-stats s2-done"
            S3 = "mem-stats s3-done"
            S4 = "mem-stats s4-done"
        }
        $phaseIdx = 0
        $curPhase = $phaseOrder[$phaseIdx]
        $phaseStartUtc = [DateTime]::UtcNow
        $lastSampleUtc = [DateTime]::MinValue
        $seenLines = 0
        $overallDeadline = [DateTime]::UtcNow.AddSeconds($IdleSeconds + 420)

        # Capture immediate S1 start sample
        $s0 = Sample-ProcessTree $tracker $curPhase $phaseStartUtc
        $samplesByScenario[$curPhase].Add($s0)
        $lastSampleUtc = [DateTime]::UtcNow

        while ($phaseIdx -lt $phaseOrder.Count) {
            if ([DateTime]::UtcNow -gt $overallDeadline) {
                throw "Timed out waiting for gate stress script to finish (stuck in $curPhase)."
            }

            $now = [DateTime]::UtcNow
            if (($now - $lastSampleUtc).TotalSeconds -ge $SampleIntervalSec) {
                $sample = Sample-ProcessTree $tracker $curPhase $phaseStartUtc
                if ($sample.alive) {
                    $samplesByScenario[$curPhase].Add($sample)
                }
                $lastSampleUtc = $now
            }

            if (Test-Path $logPath) {
                $lines = Read-StressUtf8Lines $logPath
                if ($lines.Count -gt $seenLines) {
                    for ($li = $seenLines; $li -lt $lines.Count; $li++) {
                        $ln = $lines[$li]
                        if ($phaseIdx -lt $phaseOrder.Count) {
                            $wanted = $phaseMarkers[$curPhase]
                            if ($ln.StartsWith($wanted)) {
                                # Boundary end sample for completed scenario
                                $endSample = Sample-ProcessTree $tracker $curPhase $phaseStartUtc
                                if ($endSample.alive) {
                                    $samplesByScenario[$curPhase].Add($endSample)
                                }
                                $lastValid = $samplesByScenario[$curPhase] | Where-Object { $_.alive } | Select-Object -Last 1
                                if ($null -ne $lastValid) {
                                    Write-Host ("Completed {0} ({1} samples, priv={2:F2} MiB, ws={3:F2} MiB, handles={4})" -f `
                                        $curPhase, $samplesByScenario[$curPhase].Count, ($lastValid.private_bytes / 1MB), ($lastValid.working_set_bytes / 1MB), $lastValid.handle_count)
                                } else {
                                    Write-Host ("Completed {0} ({1} samples)" -f $curPhase, $samplesByScenario[$curPhase].Count)
                                }
                                $phaseIdx++
                                if ($phaseIdx -lt $phaseOrder.Count) {
                                    $curPhase = $phaseOrder[$phaseIdx]
                                    $phaseStartUtc = [DateTime]::UtcNow
                                    $startNext = Sample-ProcessTree $tracker $curPhase $phaseStartUtc
                                    if ($startNext.alive) {
                                        $samplesByScenario[$curPhase].Add($startNext)
                                    }
                                    $lastSampleUtc = $phaseStartUtc
                                }
                            }
                        }
                    }
                    $seenLines = $lines.Count
                }
            }

            if ($proc.HasExited -and $phaseIdx -lt $phaseOrder.Count) {
                # Process exited before we observed the last marker; do one final log pass
                if (Test-Path $logPath) {
                    $lines = Read-StressUtf8Lines $logPath
                    for ($li = $seenLines; $li -lt $lines.Count; $li++) {
                        $ln = $lines[$li]
                        if ($phaseIdx -lt $phaseOrder.Count -and $ln.StartsWith($phaseMarkers[$curPhase])) {
                            $phaseIdx++
                            if ($phaseIdx -lt $phaseOrder.Count) { $curPhase = $phaseOrder[$phaseIdx] }
                        }
                    }
                }
                if ($phaseIdx -lt $phaseOrder.Count) {
                    throw "Gate process exited early during $curPhase (exit code $($proc.ExitCode)). Check $logPath."
                }
            }

            Start-Sleep -Milliseconds 100
        }

        if (-not $proc.HasExited) {
            $proc.WaitForExit(10000) | Out-Null
            if (-not $proc.HasExited) {
                Stop-ProcessTree $proc.Id
            }
        }

        # Preserve gate log copy and extract diagnostics before cleaning runtime data dir
        if (Test-Path $logPath) {
            $savedLog = Join-Path $OutDirFull "gate-run.log"
            Copy-Item -Force $logPath $savedLog
            $allLogLines = Read-StressUtf8Lines $savedLog
            foreach ($pat in @('^data_dir:', '^library-idle ', '^backlinks-wait ', '^tab-state ', '^scrollbar ', '^state ', '^mem-stats s[1-4]-done ', '^MEM_BREAKDOWN s[2-4]-done (images|index|docs_undo):')) {
                foreach ($m in ($allLogLines | Where-Object { $_ -match $pat })) {
                    $diagNotes.Add("``$m``")
                }
            }
            $errorLines = @($allLogLines | Where-Object { $_ -match 'ERROR' })
            if ($errorLines.Count -gt 0) {
                $diagNotes.Add("Script warnings/errors observed: $($errorLines.Count) (see ``$savedLog``)")
            }
        }
        $diagNotes.Add("Gate idle (S4) uses ``refresh off`` + ``sleep`` under ``--script`` (hidden window; does not pump OS WM_PAINT frames) and ``--features shot`` (includes tagged allocator instrumentation).")
        $diagNotes.Add("Gate data dir was isolated via ``MARKLORE_DATA_DIR`` + ``FOLIO_DATA_DIR`` under scratch (never touched ``%APPDATA%\Marklore``).")
    } finally {
        if ($null -ne $proc -and -not $proc.HasExited) {
            Stop-ProcessTree $proc.Id
        }
        if ($null -eq $prevMarkloreData) { Remove-Item Env:MARKLORE_DATA_DIR -ErrorAction SilentlyContinue } else { $env:MARKLORE_DATA_DIR = $prevMarkloreData }
        if ($null -eq $prevFolioData)    { Remove-Item Env:FOLIO_DATA_DIR    -ErrorAction SilentlyContinue } else { $env:FOLIO_DATA_DIR    = $prevFolioData }
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $runDir
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dataDir
    }
} elseif ($App -eq "electron" -or $App -eq "quiet") {
    # External desktop apps (Electron Marklore / Quiet.md) do not expose gate's --script runner.
    # The coordinator runs this mode on a quiet machine with -ManualCheckpoints (recommended)
    # or timed -ExternalPhaseSeconds windows.
    $dataDir = Join-Path $OutDirFull ("data-" + $App)
    if (Test-Path $dataDir) { Remove-Item -Recurse -Force $dataDir }
    New-Item -ItemType Directory -Force -Path $dataDir | Out-Null

    $savedEnv = @{}
    foreach ($k in @("FOLIO_DATA_DIR", "MARKLORE_DATA_DIR", "QUIET_MD_HOME")) {
        $savedEnv[$k] = [System.Environment]::GetEnvironmentVariable($k, "Process")
    }

    $proc = $null
    try {
        if ($App -eq "electron") {
            $env:FOLIO_DATA_DIR = $dataDir
            $env:MARKLORE_DATA_DIR = $dataDir
            $sessionTemplate = Join-Path $OutDirFull "electron-s2-session.json"
            Write-ElectronSessionFile $sessionTemplate $LibraryDirFull $tabRels
            $diagNotes.Add("Electron isolated via ``FOLIO_DATA_DIR=$dataDir``. Prepared S2 session template written to ``$sessionTemplate`` (copy to ``$dataDir\session.json`` if measuring session-restore S2).")
            $launchArgs = if ($ElectronAppDir -ne "") { @($ElectronAppDir, $LibraryDirFull) } else { @($LibraryDirFull) }
            $proc = Start-Process -FilePath $ExeFull -ArgumentList $launchArgs -PassThru
        } else {
            $env:QUIET_MD_HOME = $dataDir
            $cliExe = if ($QuietCli -ne "") { (Resolve-Path $QuietCli).Path } else { Join-Path (Split-Path -Parent $ExeFull) "quiet.exe" }
            if (Test-Path $cliExe) {
                & $cliExe folders add $LibraryDirFull | Out-Null
            }
            $diagNotes.Add("Quiet.md isolated via ``QUIET_MD_HOME=$dataDir`` and library registered with ``quiet.exe folders add``.")
            $proc = Start-Process -FilePath $ExeFull -ArgumentList @() -WindowStyle Minimized -PassThru
        }

        $tracker = New-ProcessTreeTracker $proc.Id

        function Sample-ExternalPhase([string]$PhaseId, [string]$Instruction, [int]$TimedSeconds, [bool]$WaitForEnter) {
            $phaseStart = [DateTime]::UtcNow
            Write-Host "[$PhaseId] $Instruction"
            $samplesByScenario[$PhaseId].Add((Sample-ProcessTree $tracker $PhaseId $phaseStart))
            if ($WaitForEnter) {
                Write-Host "Sampling $PhaseId every ${SampleIntervalSec}s. Press [Enter] when $PhaseId is complete..."
                while ($true) {
                    if ($proc.HasExited) { throw "$App exited during $PhaseId." }
                    $samplesByScenario[$PhaseId].Add((Sample-ProcessTree $tracker $PhaseId $phaseStart))
                    $waitUntil = [DateTime]::UtcNow.AddSeconds($SampleIntervalSec)
                    while ([DateTime]::UtcNow -lt $waitUntil) {
                        if ([Console]::KeyAvailable) {
                            $key = [Console]::ReadKey($true)
                            if ($key.Key -eq [ConsoleKey]::Enter) {
                                $samplesByScenario[$PhaseId].Add((Sample-ProcessTree $tracker $PhaseId $phaseStart))
                                return
                            }
                        }
                        Start-Sleep -Milliseconds 100
                    }
                }
            } else {
                $deadline = $phaseStart.AddSeconds($TimedSeconds)
                while ([DateTime]::UtcNow -lt $deadline) {
                    if ($proc.HasExited) { throw "$App exited during $PhaseId." }
                    Start-Sleep -Milliseconds ([int]([Math]::Max(200, $SampleIntervalSec * 1000)))
                    $samplesByScenario[$PhaseId].Add((Sample-ProcessTree $tracker $PhaseId $phaseStart))
                }
            }
        }

        Sample-ExternalPhase "S1" "Wait for 1000-note library index and backlinks to settle." $ExternalPhaseSeconds $ManualCheckpoints.IsPresent
        Sample-ExternalPhase "S2" "Open $($tabRels.Count) tabs from manifest ($ManifestPath)." $ExternalPhaseSeconds $ManualCheckpoints.IsPresent
        Sample-ExternalPhase "S3" "Open $bigNoteFull and scroll to STRESS_DOC_END_MARKER." $ExternalPhaseSeconds $ManualCheckpoints.IsPresent
        Sample-ExternalPhase "S4" "Idle for ${IdleSeconds}s (no input)." $IdleSeconds $false
    } finally {
        if ($null -ne $proc -and -not $proc.HasExited) {
            Stop-ProcessTree $proc.Id
        }
        foreach ($k in $savedEnv.Keys) {
            if ($null -eq $savedEnv[$k]) {
                Remove-Item ("Env:" + $k) -ErrorAction SilentlyContinue
            } else {
                [System.Environment]::SetEnvironmentVariable($k, $savedEnv[$k], "Process")
            }
        }
    }
}

# Export one CSV per scenario and build summaries
$summaries = New-Object System.Collections.Generic.List[object]
foreach ($def in $scenarioDefs) {
    $sid = $def.Id
    $csvPath = Join-Path $OutDirFull $def.File
    $list = $samplesByScenario[$sid].ToArray()
    Export-ScenarioCsv $csvPath $list
    $summaries.Add((Summarize-ScenarioSamples $sid $def.Desc $list $csvPath))
}

$meta = [pscustomobject]@{
    app               = $App
    exe               = $ExeFull
    git_rev           = $gitRev
    timestamp_utc     = [DateTime]::UtcNow.ToString("o")
    is_smoke          = $Smoke.IsPresent
    seed              = [int]$manifest.seed
    note_count        = [int]$manifest.note_count
    big_note_rel      = $bigNoteRel
    big_note_mb       = [Math]::Round(([long]$manifest.big_note_bytes) / 1MB, 2)
    tree_sha256       = [string]$manifest.tree_sha256
    tab_count         = $tabRels.Count
    window_size       = $WindowSize
    sample_interval_s = $SampleIntervalSec
    idle_seconds      = $IdleSeconds
    cpu_count         = [Environment]::ProcessorCount
    os                = [System.Environment]::OSVersion.VersionString
}

$md = Format-StressSummaryMarkdown $meta $summaries.ToArray() $diagNotes.ToArray()
Write-StressUtf8Lf $SummaryOutFull $md

$jsonOut = Join-Path $OutDirFull "summary.json"
$jsonPayload = [pscustomobject]@{
    meta      = $meta
    scenarios = $summaries.ToArray()
    notes     = $diagNotes.ToArray()
}
Write-StressUtf8Lf $jsonOut ($jsonPayload | ConvertTo-Json -Depth 8)

Write-Host "Wrote stress summary to $SummaryOutFull"
Write-Host "Wrote stress JSON to $jsonOut"
