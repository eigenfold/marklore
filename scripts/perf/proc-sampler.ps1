<#
.SYNOPSIS
  Process-tree sampler, CSV writer, and summary formatter for scripts/perf-stress.ps1.
#>

Set-StrictMode -Version Latest

$Script:Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-StressUtf8Lf([string]$Path, [string]$Text) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
    [System.IO.File]::WriteAllText($Path, $Text.Replace("`r`n", "`n"), $Script:Utf8NoBom)
}

function Read-StressUtf8Lines([string]$Path) {
    if (-not (Test-Path $Path)) { return @() }
    $fs = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    try {
        $sr = New-Object System.IO.StreamReader($fs, $Script:Utf8NoBom)
        try {
            $list = New-Object System.Collections.Generic.List[string]
            while ($null -ne ($line = $sr.ReadLine())) {
                $list.Add($line)
            }
            return $list.ToArray()
        } finally {
            $sr.Dispose()
        }
    } finally {
        $fs.Dispose()
    }
}

function New-ProcessTreeTracker([int]$RootPid) {
    return [pscustomobject]@{
        RootPid        = $RootPid
        LastCpuByPid   = @{}
        RetiredCpuSecs = 0.0
        LivePidsPrev   = @()
    }
}

function Get-ProcessTreePids([int]$RootPid) {
    $byParent = @{}
    $exists = @{}
    $procs = Get-CimInstance -ClassName Win32_Process -Property ProcessId, ParentProcessId -ErrorAction SilentlyContinue
    foreach ($p in $procs) {
        $pidVal = [int]$p.ProcessId
        $ppidVal = [int]$p.ParentProcessId
        $exists[$pidVal] = $true
        if (-not $byParent.ContainsKey($ppidVal)) {
            $byParent[$ppidVal] = New-Object System.Collections.Generic.List[int]
        }
        $byParent[$ppidVal].Add($pidVal)
    }
    if (-not $exists.ContainsKey($RootPid)) {
        return @()
    }
    $result = New-Object System.Collections.Generic.List[int]
    $seen = @{}
    $queue = New-Object System.Collections.Generic.Queue[int]
    $queue.Enqueue($RootPid)
    $seen[$RootPid] = $true
    while ($queue.Count -gt 0) {
        $cur = $queue.Dequeue()
        $result.Add($cur)
        if ($byParent.ContainsKey($cur)) {
            foreach ($child in $byParent[$cur]) {
                if (-not $seen.ContainsKey($child)) {
                    $seen[$child] = $true
                    $queue.Enqueue($child)
                }
            }
        }
    }
    return $result.ToArray()
}

function Sample-ProcessTree($Tracker, [string]$ScenarioId, [DateTime]$ScenarioStartUtc) {
    $now = [DateTime]::UtcNow
    $pids = @(Get-ProcessTreePids $Tracker.RootPid)
    $liveSet = @{}
    foreach ($procId in $pids) { $liveSet[$procId] = $true }

    # Account for any child process that exited since the previous sample so cumulative CPU stays monotonic.
    foreach ($prevPid in $Tracker.LivePidsPrev) {
        if (-not $liveSet.ContainsKey($prevPid) -and $Tracker.LastCpuByPid.ContainsKey($prevPid)) {
            $Tracker.RetiredCpuSecs += [double]$Tracker.LastCpuByPid[$prevPid]
            $Tracker.LastCpuByPid.Remove($prevPid)
        }
    }

    if ($pids.Count -eq 0) {
        $Tracker.LivePidsPrev = @()
        return [pscustomobject]@{
            timestamp_utc     = $now.ToString("o")
            elapsed_s         = [Math]::Round(($now - $ScenarioStartUtc).TotalSeconds, 3)
            scenario          = $ScenarioId
            proc_count        = 0
            private_bytes     = [long]0
            working_set_bytes = [long]0
            cpu_seconds       = [Math]::Round($Tracker.RetiredCpuSecs, 4)
            handle_count      = 0
            alive             = $false
        }
    }

    $priv = [long]0
    $ws = [long]0
    $liveCpu = 0.0
    $handles = 0
    $aliveCount = 0
    $nextLive = New-Object System.Collections.Generic.List[int]

    foreach ($procId in $pids) {
        try {
            $proc = [System.Diagnostics.Process]::GetProcessById($procId)
            try {
                if ($proc.HasExited) { continue }
                $priv += [long]$proc.PrivateMemorySize64
                $ws += [long]$proc.WorkingSet64
                $c = $proc.TotalProcessorTime.TotalSeconds
                $liveCpu += $c
                $handles += [int]$proc.HandleCount
                $Tracker.LastCpuByPid[$procId] = $c
                $nextLive.Add($procId)
                $aliveCount++
            } finally {
                $proc.Dispose()
            }
        } catch {
            # Transient child may have exited between CIM enumeration and GetProcessById.
        }
    }

    $Tracker.LivePidsPrev = $nextLive.ToArray()
    $totalCpu = $Tracker.RetiredCpuSecs + $liveCpu

    return [pscustomobject]@{
        timestamp_utc     = $now.ToString("o")
        elapsed_s         = [Math]::Round(($now - $ScenarioStartUtc).TotalSeconds, 3)
        scenario          = $ScenarioId
        proc_count        = $aliveCount
        private_bytes     = $priv
        working_set_bytes = $ws
        cpu_seconds       = [Math]::Round($totalCpu, 4)
        handle_count      = $handles
        alive             = ($aliveCount -gt 0)
    }
}

function Stop-ProcessTree([int]$RootPid) {
    $pids = @(Get-ProcessTreePids $RootPid)
    # Kill children before root
    [array]::Reverse($pids)
    foreach ($procId in $pids) {
        try {
            $p = [System.Diagnostics.Process]::GetProcessById($procId)
            try {
                if (-not $p.HasExited) {
                    $p.Kill()
                    $p.WaitForExit(3000) | Out-Null
                }
            } finally {
                $p.Dispose()
            }
        } catch {}
    }
}

function Export-ScenarioCsv([string]$Path, [object[]]$Samples) {
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append("timestamp_utc,elapsed_s,scenario,proc_count,private_bytes,working_set_bytes,cpu_seconds,handle_count`n")
    $inv = [System.Globalization.CultureInfo]::InvariantCulture
    foreach ($s in $Samples) {
        $line = "{0},{1},{2},{3},{4},{5},{6},{7}`n" -f `
            $s.timestamp_utc,
            ([double]$s.elapsed_s).ToString("0.000", $inv),
            $s.scenario,
            $s.proc_count,
            $s.private_bytes,
            $s.working_set_bytes,
            ([double]$s.cpu_seconds).ToString("0.0000", $inv),
            $s.handle_count
        [void]$sb.Append($line)
    }
    Write-StressUtf8Lf $Path $sb.ToString()
}

function Summarize-ScenarioSamples([string]$ScenarioId, [string]$Description, [object[]]$Samples, [string]$CsvFile) {
    $valid = @($Samples | Where-Object { $_.alive -and $_.proc_count -gt 0 })
    if ($valid.Count -eq 0) {
        return [pscustomobject]@{
            id           = $ScenarioId
            description  = $Description
            csv_file     = $CsvFile
            sample_count = 0
            duration_s   = 0.0
            private_mb   = $null
            ws_mb        = $null
            cpu_s        = $null
            cpu_pct_1c   = $null
            handles      = $null
            proc_count   = $null
        }
    }

    $first = $valid[0]
    $last  = $valid[$valid.Count - 1]
    $dur   = [Math]::Round([Math]::Max(0.0, [double]$last.elapsed_s - [double]$first.elapsed_s), 2)

    $privStart = [long]$first.private_bytes
    $privEnd   = [long]$last.private_bytes
    $privPeak  = [long](($valid | Measure-Object -Property private_bytes -Maximum).Maximum)

    $wsStart = [long]$first.working_set_bytes
    $wsEnd   = [long]$last.working_set_bytes
    $wsPeak  = [long](($valid | Measure-Object -Property working_set_bytes -Maximum).Maximum)

    $cpuStart = [double]$first.cpu_seconds
    $cpuEnd   = [double]$last.cpu_seconds
    $cpuPeak  = [double](($valid | Measure-Object -Property cpu_seconds -Maximum).Maximum)
    $cpuDelta = [Math]::Max(0.0, $cpuEnd - $cpuStart)
    $cpuPct   = if ($dur -gt 0.05) { [Math]::Round(100.0 * $cpuDelta / $dur, 2) } else { $null }

    $hStart = [int]$first.handle_count
    $hEnd   = [int]$last.handle_count
    $hPeak  = [int](($valid | Measure-Object -Property handle_count -Maximum).Maximum)

    $pStart = [int]$first.proc_count
    $pEnd   = [int]$last.proc_count
    $pPeak  = [int](($valid | Measure-Object -Property proc_count -Maximum).Maximum)

    return [pscustomobject]@{
        id           = $ScenarioId
        description  = $Description
        csv_file     = $CsvFile
        sample_count = $valid.Count
        duration_s   = $dur
        private_bytes = [pscustomobject]@{ start = $privStart; peak = $privPeak; end = $privEnd; delta = ($privEnd - $privStart) }
        private_mb   = [pscustomobject]@{
            start = [Math]::Round($privStart / 1MB, 2)
            peak  = [Math]::Round($privPeak / 1MB, 2)
            end   = [Math]::Round($privEnd / 1MB, 2)
            delta = [Math]::Round(($privEnd - $privStart) / 1MB, 2)
        }
        ws_bytes     = [pscustomobject]@{ start = $wsStart; peak = $wsPeak; end = $wsEnd; delta = ($wsEnd - $wsStart) }
        ws_mb        = [pscustomobject]@{
            start = [Math]::Round($wsStart / 1MB, 2)
            peak  = [Math]::Round($wsPeak / 1MB, 2)
            end   = [Math]::Round($wsEnd / 1MB, 2)
            delta = [Math]::Round(($wsEnd - $wsStart) / 1MB, 2)
        }
        cpu_s        = [pscustomobject]@{
            start = [Math]::Round($cpuStart, 3)
            peak  = [Math]::Round($cpuPeak, 3)
            end   = [Math]::Round($cpuEnd, 3)
            delta = [Math]::Round($cpuDelta, 3)
        }
        cpu_pct_1c   = $cpuPct
        handles      = [pscustomobject]@{
            start = $hStart
            peak  = $hPeak
            end   = $hEnd
            delta = ($hEnd - $hStart)
        }
        proc_count   = [pscustomobject]@{ start = $pStart; peak = $pPeak; end = $pEnd }
    }
}

function Format-Signed([double]$Value, [int]$Decimals = 2) {
    $fmt = "F$Decimals"
    if ($Value -ge 0) {
        return "+" + $Value.ToString($fmt, [System.Globalization.CultureInfo]::InvariantCulture)
    }
    return $Value.ToString($fmt, [System.Globalization.CultureInfo]::InvariantCulture)
}

function Format-StressSummaryMarkdown($Meta, [object[]]$Summaries, [string[]]$Notes) {
    $inv = [System.Globalization.CultureInfo]::InvariantCulture
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append("# Stress Benchmark Summary ($($Meta.app))`n`n")
    if ($Meta.is_smoke) {
        [void]$sb.Append("> **SMOKE RUN NOTICE:** These numbers come from a short smoke run on a busy machine and are **not for the README**. Re-run with full durations (``-IdleSeconds 600``) on a quiet machine for publication.`n`n")
    }
    [void]$sb.Append("- **Timestamp (UTC):** $($Meta.timestamp_utc)`n")
    [void]$sb.Append("- **App:** ``$($Meta.app)`` (``$($Meta.exe)``)`n")
    if ($Meta.git_rev) {
        [void]$sb.Append("- **Git revision:** ``$($Meta.git_rev)```n")
    }
    [void]$sb.Append("- **Library:** $($Meta.note_count) notes + $($Meta.big_note_rel) ($($Meta.big_note_mb) MiB), seed ``$($Meta.seed)``, tree sha256 ``$($Meta.tree_sha256)```n")
    [void]$sb.Append("- **Parameters:** tabs=$($Meta.tab_count), window=$($Meta.window_size), sample_interval=$($Meta.sample_interval_s)s, idle=$($Meta.idle_seconds)s`n")
    [void]$sb.Append("- **Machine:** $($Meta.cpu_count) logical CPUs, $($Meta.os)`n`n")

    [void]$sb.Append("## Scenario Summary (start / peak / end / delta)`n`n")
    [void]$sb.Append("| Scenario | Dur (s) | N | Procs (s/p/e) | Private MiB (start / peak / end / delta) | Working Set MiB (start / peak / end / delta) | CPU s (start / peak / end / delta; 1-core %) | Handles (start / peak / end / delta) |`n")
    [void]$sb.Append("| :--- | ---: | ---: | :---: | :--- | :--- | :--- | :--- |`n")

    foreach ($s in $Summaries) {
        if ($s.sample_count -eq 0) {
            [void]$sb.Append("| $($s.id): $($s.description) | 0 | 0 | - | no samples | no samples | no samples | no samples |`n")
            continue
        }
        $pm = $s.private_mb
        $wm = $s.ws_mb
        $cm = $s.cpu_s
        $hm = $s.handles
        $pc = $s.proc_count
        $privCell = "{0} / {1} / {2} ({3})" -f $pm.start.ToString("F2", $inv), $pm.peak.ToString("F2", $inv), $pm.end.ToString("F2", $inv), (Format-Signed $pm.delta 2)
        $wsCell   = "{0} / {1} / {2} ({3})" -f $wm.start.ToString("F2", $inv), $wm.peak.ToString("F2", $inv), $wm.end.ToString("F2", $inv), (Format-Signed $wm.delta 2)
        $pctStr   = if ($null -ne $s.cpu_pct_1c) { "$($s.cpu_pct_1c.ToString('F2', $inv))%" } else { "n/a" }
        $cpuCell  = "{0} / {1} / {2} ({3}; {4})" -f $cm.start.ToString("F3", $inv), $cm.peak.ToString("F3", $inv), $cm.end.ToString("F3", $inv), (Format-Signed $cm.delta 3), $pctStr
        $hDelta   = if ($hm.delta -ge 0) { "+$($hm.delta)" } else { "$($hm.delta)" }
        $hCell    = "$($hm.start) / $($hm.peak) / $($hm.end) ($hDelta)"
        $pCell    = "$($pc.start)/$($pc.peak)/$($pc.end)"
        [void]$sb.Append("| **$($s.id)** ($($s.description)) | $($s.duration_s.ToString('F2', $inv)) | $($s.sample_count) | $pCell | $privCell | $wsCell | $cpuCell | $hCell |`n")
    }

    [void]$sb.Append("`n## CSV Outputs`n`n")
    foreach ($s in $Summaries) {
        [void]$sb.Append("- **$($s.id)**: ``$($s.csv_file)```n")
    }

    if ($Notes -and $Notes.Count -gt 0) {
        [void]$sb.Append("`n## Notes & Diagnostics`n`n")
        foreach ($n in $Notes) {
            [void]$sb.Append("- $n`n")
        }
    }

    return $sb.ToString()
}
