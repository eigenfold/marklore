<#
.SYNOPSIS
  Benchmark marklore-gate (release-like --profile gate + --features shot exe)
  on generated 1M-char big.md (549 chapters) and 15,000-note lib15k.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/perf-bench.ps1 `
    -Exe .\target\x86_64-pc-windows-msvc\gate\marklore-gate.exe `
    -ReleaseExe .\target\x86_64-pc-windows-msvc\dist\marklore-gate.exe `
    -OutJson .\target\perfbench-scratch\gate-results.json
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,
    [string]$ReleaseExe = "",
    [string]$ScratchDir = "",
    [int]$StartupRuns = 5,
    [int]$CpuSeconds = 60,
    [int]$IdleSeconds = 600,
    [switch]$SkipGenerate,
    [string]$OutJson = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Exe = (Resolve-Path $Exe).Path
if ($ReleaseExe -ne "") {
    $ReleaseExe = (Resolve-Path $ReleaseExe).Path
}

function Assert-SafeBenchPath([string]$TargetPath) {
    $full = [System.IO.Path]::GetFullPath($TargetPath).TrimEnd('\', '/')
    $blocked = @(
        $env:APPDATA,
        $env:LOCALAPPDATA,
        $(if ($env:USERPROFILE) { Join-Path $env:USERPROFILE "Documents" } else { "" })
    )
    foreach ($raw in $blocked) {
        if (-not $raw) { continue }
        $b = [System.IO.Path]::GetFullPath($raw).TrimEnd('\', '/')
        if ($full.Equals($b, [System.StringComparison]::OrdinalIgnoreCase) -or
            $full.StartsWith($b + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to write benchmark scratch/data inside user profile path '$b': '$full'"
        }
    }
    if ($full -match '(?i)\\OneDrive(\\|$)') {
        throw "Refusing to write benchmark scratch/data inside OneDrive: '$full'"
    }
}

if ($ScratchDir -eq "") {
    $ScratchDir = Join-Path (Split-Path -Parent $PSScriptRoot) "target\perfbench-scratch"
}
Assert-SafeBenchPath $ScratchDir
if ($OutJson -ne "") {
    Assert-SafeBenchPath $OutJson
}
New-Item -ItemType Directory -Force -Path $ScratchDir | Out-Null
$ScratchDir = (Resolve-Path $ScratchDir).Path

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-Utf8Lf([string]$Path, [string]$Text) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
    [System.IO.File]::WriteAllText($Path, $Text.Replace("`r`n", "`n"), $Utf8NoBom)
}

function Read-Utf8Lines([string]$Path) {
    if (-not (Test-Path $Path)) { return @() }
    $fs = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    try {
        $sr = New-Object System.IO.StreamReader($fs, $Utf8NoBom)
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

function Get-Stats([double[]]$Values) {
    if (-not $Values -or $Values.Count -eq 0) {
        return $null
    }
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    $p50 = if ($n % 2 -eq 1) {
        $sorted[[int](($n - 1) / 2)]
    } else {
        ($sorted[$n / 2 - 1] + $sorted[$n / 2]) / 2.0
    }
    $p95Idx = [Math]::Min($n - 1, [int][Math]::Floor($n * 0.95))
    [pscustomobject]@{
        n   = $n
        min = [Math]::Round($sorted[0], 3)
        p50 = [Math]::Round($p50, 3)
        p95 = [Math]::Round($sorted[$p95Idx], 3)
        max = [Math]::Round($sorted[$n - 1], 3)
        raw = @($Values | ForEach-Object { [Math]::Round($_, 3) })
    }
}

function Start-IsolatedGate {
    param(
        [string]$FilePath,
        [string[]]$ArgumentList,
        [string]$DataDir,
        [switch]$Wait,
        [switch]$Trace
    )
    if (-not (Test-Path -LiteralPath $DataDir)) {
        New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
    }
    $prevMarklore = $env:MARKLORE_DATA_DIR
    $prevFolio = $env:FOLIO_DATA_DIR
    $prevTrace = $env:MARKLORE_TRACE
    $env:MARKLORE_DATA_DIR = $DataDir
    $env:FOLIO_DATA_DIR = $DataDir
    if ($Trace) { $env:MARKLORE_TRACE = "1" }
    try {
        if ($Wait) {
            return Start-Process -FilePath $FilePath -ArgumentList $ArgumentList -PassThru -Wait -WindowStyle Hidden
        }
        return Start-Process -FilePath $FilePath -ArgumentList $ArgumentList -PassThru -WindowStyle Hidden
    } finally {
        if ($null -eq $prevMarklore) { Remove-Item Env:MARKLORE_DATA_DIR -ErrorAction SilentlyContinue } else { $env:MARKLORE_DATA_DIR = $prevMarklore }
        if ($null -eq $prevFolio)    { Remove-Item Env:FOLIO_DATA_DIR    -ErrorAction SilentlyContinue } else { $env:FOLIO_DATA_DIR    = $prevFolio }
        if ($Trace) {
            if ($null -eq $prevTrace) { Remove-Item Env:MARKLORE_TRACE -ErrorAction SilentlyContinue } else { $env:MARKLORE_TRACE = $prevTrace }
        }
    }
}

function Generate-BigMd([string]$Path) {
    Write-Host "Generating $Path (~1,000,000 chars, 549 chapters)..."
    $sb = New-Object System.Text.StringBuilder(1100000)
    [void]$sb.Append("# Perf Bench Million-Character Note`n`n")
    [void]$sb.Append("BENCH_TYPING_ANCHOR 中文与英文性能基准测试起点：Lorem ipsum **dolor** sit *amet*, `inline_code`, `$E = mc^2$`, and `$\alpha + \beta = \gamma$`. This opening paragraph anchors typing and backspace measurements near the top of the note.`n`n")

    $chapters = 549
    for ($i = 1; $i -le $chapters; $i++) {
        [void]$sb.Append("## 第 $i 章 Chapter $i`: 性能测试与混排文档结构`n`n")
        [void]$sb.Append("第 $i 节混合正文包含 **加粗强调**、*斜体术语*、`symbol_$i` 行内代码以及行内数学公式 `$\sum_{k=1}^{$i} \frac{1}{k^2} \approx 1.6449$`。In English prose, paragraph $i tests incremental layout, text shaping across CJK and Latin scripts, and block height caching across long scrolling distances with steady frame budgets.`n`n")
        [void]$sb.Append("第二段补充说明在长文档中保持稳定帧率的重要性：当用户连续键入字符或快速滚动页面时，仅重排可见区域及其邻近块可以避免 `O(N)` 全局开销，同时保持 `$f(x) = e^{-x^2} + \sin($i x)$` 等公式的清晰排版与快速重绘。`n`n")
        [void]$sb.Append("- [x] 已完成任务 $i`: 验证中文与英文混排、行内公式 `$a^2 + b^2 = c^2$` 及任务列表状态`n")
        [void]$sb.Append("- [ ] 待测项目 $i`: 检查滚动条估算与可见块缓存命中率`n")
        [void]$sb.Append("  - 子项 $i.1`: 嵌套缩进、链接校验与局部重绘测试`n`n")

        if ($i % 4 -eq 0) {
            [void]$sb.Append("| 指标 Metric | 公式 Formula | 数值 Value |`n")
            [void]$sb.Append("| :--- | :---: | ---: |`n")
            [void]$sb.Append("| 章节 $i 延迟 | `$\Delta t_{$i}$` | $([Math]::Round(1.0 + ($i % 9) * 0.25, 2)) ms |`n")
            [void]$sb.Append("| 内存占用 | `$M_{$i}$` | $(120 + ($i % 40)) MB |`n`n")
        }
        if ($i % 5 -eq 0) {
            [void]$sb.Append("``````rust`nfn chapter_$i(n: usize) -> usize {`n    let mut acc = $i;`n    for k in 0..n { acc = acc.wrapping_add(k * 3 + 1); }`n    acc`n}`n```````n`n")
        }
        if ($i % 6 -eq 0) {
            [void]$sb.Append("`$`$`n\int_0^{\infty} e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}, \quad \text{chapter} = $i`n`$`$`n`n")
        }
        # Extra prose filler so total character count lands close to 1,000,000
        [void]$sb.Append("补充段落 $i`: We measure typing, deletion, scrolling, cold and warm first-frame startup, initial and ten-minute idle memory footprint, and steady-state background CPU utilization under controlled conditions without foreground interference. 持续记录帧耗时分布（P50、P95 与最大值）有助于定位渲染、布局、大纲提取与段落重排中的瓶颈模块。`n`n")
        [void]$sb.Append("扩展正文 $i`: In a million-character Markdown workspace spanning 549 chapters, incremental block measurement, scroll-layer compositing, outline diffing, and line layout caching decide whether typing and wheel scrolling stay inside an 8.3 ms frame budget. 我们通过可重复生成的双语长文档对每一项编辑与滚动路径进行定量采样，避免依赖私有笔记并确保跨版本对比的一致性与可追溯性。`n`n")
        [void]$sb.Append("技术细节 $i`: When paragraph edits mutate inline spans or formulas like `$E_n = \hbar \omega (n + 1/2)$` and **structured markers**, only touched blocks should re-shape while offscreen chapters remain cached in memory without triggering whole-document passes on every keystroke. 长文档中的表格、代码块与显示公式同样需要按需渲染，防止滚动过程中出现卡顿或内存持续增长。性能采样对比需区分首次冷启动、热启动以及稳态交互帧耗时。`n`n")
        if ($i % 2 -eq 1) {
            [void]$sb.Append("附加测试文本 $i`: Additional bilingual benchmark filler sentence ensuring realistic paragraph wrapping across 1000x780 logical viewport lines, mixed punctuation, `$x_{i} + y_{i} = z_{i}$`, **bold tokens**, and `code_frag_$i` inline runs. 这里再补充一段中文语料用于覆盖多行软折行与字体回退路径的真实开销，确保字符总量稳定在一百万字左右。`n`n")
        }
    }

    $text = $sb.ToString()
    Write-Utf8Lf $Path $text
    return $text
}

function Generate-Lib15k([string]$RootDir) {
    Write-Host "Generating $RootDir (15,000 notes, depth up to 4, folder sizes 5-300, 0.5-8 KB each)..."
    if (Test-Path $RootDir) {
        Remove-Item -Recurse -Force $RootDir
    }
    New-Item -ItemType Directory -Force -Path $RootDir | Out-Null

    # Deterministic folder plan totaling 15,000 notes across depths 1..4, each folder having 5..300 notes
    $rng = New-Object System.Random(20261204)
    $folders = New-Object System.Collections.Generic.List[object]

    # Top-level root gets 12 notes (within 5..300)
    $folders.Add([pscustomobject]@{ Rel = ""; Count = 12; Depth = 0 })

    # Create 10 top-level folders (depth 1), each with subfolders down to depth 4
    $targetTotal = 15000
    $assigned = 12
    $candidates = New-Object System.Collections.Generic.List[string]
    for ($a = 1; $a -le 10; $a++) {
        $d1 = ("area_{0:D2}" -f $a)
        $candidates.Add($d1)
        for ($b = 1; $b -le 4; $b++) {
            $d2 = "$d1/topic_{0:D2}" -f $b
            $candidates.Add($d2)
            for ($c = 1; $c -le 3; $c++) {
                $d3 = "$d2/group_{0:D2}" -f $c
                $candidates.Add($d3)
                if ($b -le 2 -and $c -le 2) {
                    for ($d = 1; $d -le 2; $d++) {
                        $d4 = "$d3/leaf_{0:D2}" -f $d
                        $candidates.Add($d4)
                    }
                }
            }
        }
    }
    # 10 + 40 + 120 + 80 = 250 subfolders -> average ~60 notes/folder, all within 5..300
    $remaining = $targetTotal - $assigned
    $folderCount = $candidates.Count
    $counts = New-Object int[] $folderCount
    for ($i = 0; $i -lt $folderCount; $i++) {
        $counts[$i] = 5
        $remaining -= 5
    }
    for ($i = 0; $i -lt $folderCount; $i++) {
        if ($remaining -le 0) { break }
        $leftFolders = $folderCount - $i - 1
        $maxAdd = [Math]::Min(295, $remaining)
        $minAdd = [Math]::Max(0, $remaining - $leftFolders * 295)
        $add = if ($i -eq $folderCount - 1) {
            $remaining
        } else {
            $hi = [Math]::Min($maxAdd, [int]($remaining / [Math]::Max(1, $leftFolders + 1) * 2))
            if ($hi -lt $minAdd) { $hi = $minAdd }
            $rng.Next($minAdd, $hi + 1)
        }
        $counts[$i] += $add
        $remaining -= $add
    }
    for ($i = 0; $i -lt $folderCount; $i++) {
        $depth = ($candidates[$i].Split('/').Count)
        $folders.Add([pscustomobject]@{ Rel = $candidates[$i]; Count = $counts[$i]; Depth = $depth })
    }

    # Precompute note paths so every note can link to real peer notes
    $allNotes = New-Object System.Collections.Generic.List[string]
    $noteId = 1
    foreach ($f in $folders) {
        $relDir = $f.Rel
        if ($relDir -ne "") {
            New-Item -ItemType Directory -Force -Path (Join-Path $RootDir $relDir) | Out-Null
        }
        for ($k = 1; $k -le $f.Count; $k++) {
            $name = "note_{0:D5}.md" -f $noteId
            $rel = if ($relDir -eq "") { $name } else { "$relDir/$name" }
            $allNotes.Add($rel)
            $noteId++
        }
    }

    $fillerUnit = "知识库检索与反向链接测试文本：This generated note participates in directory tree enumeration, backlink graph extraction, and full-text search indexing across 15,000 nested Markdown files. 保持文件大小分布在 0.5 KB 至 8 KB 之间并包含真实链接。`n`n"
    $minBytes = [int]::MaxValue
    $maxBytes = 0
    $maxDepthSeen = 0

    for ($idx = 0; $idx -lt $allNotes.Count; $idx++) {
        $rel = $allNotes[$idx]
        $depth = $rel.Split('/').Count - 1
        if ($depth -gt $maxDepthSeen) { $maxDepthSeen = $depth }

        $link1 = $allNotes[($idx + 17) % $allNotes.Count]
        $link2 = $allNotes[($idx + 313) % $allNotes.Count]
        $wiki1 = [System.IO.Path]::GetFileNameWithoutExtension($link1)
        $wiki2 = [System.IO.Path]::GetFileNameWithoutExtension($link2)
        $prefix = "../" * $depth
        $relLink1 = "$prefix$link1"
        $relLink2 = "$prefix$link2"

        $targetBytes = 820 + (($idx * 487) % 6980) # ~820 to ~7800 bytes (within 0.5-8 KB)
        $sb = New-Object System.Text.StringBuilder(4096)
        [void]$sb.Append("# Note $($idx + 1) ($rel)`n`n")
        [void]$sb.Append("Related notes: [[$wiki1]], [[$wiki2]], [peer A]($relLink1), and [peer B]($relLink2).`n`n")
        [void]$sb.Append("- Tag: `#bench-$($idx % 50)` · Folder depth: $depth · Index key: `k_$($idx + 1)``n`n")
        while ($Utf8NoBom.GetByteCount($sb.ToString()) + 200 -lt $targetBytes) {
            [void]$sb.Append($fillerUnit)
        }
        $content = $sb.ToString()
        $bytes = $Utf8NoBom.GetByteCount($content)
        if ($bytes -lt $minBytes) { $minBytes = $bytes }
        if ($bytes -gt $maxBytes) { $maxBytes = $bytes }
        [System.IO.File]::WriteAllText((Join-Path $RootDir ($rel.Replace('/', '\'))), $content, $Utf8NoBom)
    }

    return [pscustomobject]@{
        files       = $allNotes.Count
        folders     = $folders.Count
        max_depth   = $maxDepthSeen
        min_bytes   = $minBytes
        max_bytes   = $maxBytes
        folder_min  = ($folders | Measure-Object -Property Count -Minimum).Minimum
        folder_max  = ($folders | Measure-Object -Property Count -Maximum).Maximum
    }
}

$bigMdPath = Join-Path $ScratchDir "big.md"
$lib15kDir = Join-Path $ScratchDir "lib15k"

if (-not $SkipGenerate -or -not (Test-Path $bigMdPath)) {
    $bigText = Generate-BigMd $bigMdPath
    $bigChars = $bigText.Length
    $bigChapters = ([regex]::Matches($bigText, '(?m)^## ')).Count
} else {
    $bigText = [System.IO.File]::ReadAllText($bigMdPath, $Utf8NoBom)
    $bigChars = $bigText.Length
    $bigChapters = ([regex]::Matches($bigText, '(?m)^## ')).Count
}
$bigBytes = (Get-Item $bigMdPath).Length
Write-Host "big.md: $bigChars chars, $bigBytes bytes, $bigChapters chapters"

if (-not $SkipGenerate -or -not (Test-Path $lib15kDir)) {
    $libStats = Generate-Lib15k $lib15kDir
} else {
    $allFiles = @(Get-ChildItem -Path $lib15kDir -Recurse -Filter *.md -File)
    $libStats = [pscustomobject]@{
        files      = $allFiles.Count
        min_bytes  = ($allFiles | Measure-Object -Property Length -Minimum).Minimum
        max_bytes  = ($allFiles | Measure-Object -Property Length -Maximum).Maximum
    }
}
Write-Host ("lib15k: " + ($libStats | ConvertTo-Json -Compress))

# --- Size ---
$sizeExePath = if ($ReleaseExe -ne "") { $ReleaseExe } else { $Exe }
$sizeExeBytes = (Get-Item $sizeExePath).Length
$shotExeBytes = (Get-Item $Exe).Length
$tmpZip = Join-Path $ScratchDir ("tmp-gate-" + [guid]::NewGuid().ToString("N") + ".zip")
if (Test-Path $tmpZip) { Remove-Item -Force $tmpZip }
Compress-Archive -Path $sizeExePath -DestinationPath $tmpZip -CompressionLevel Optimal
$sizeZipBytes = (Get-Item $tmpZip).Length
Remove-Item -Force $tmpZip
Write-Host ("Size: exe={0:N0} B ({1:F2} MiB), zip={2:N0} B ({3:F2} MiB)" -f $sizeExeBytes, ($sizeExeBytes / 1MB), $sizeZipBytes, ($sizeZipBytes / 1MB))

$workRoot = Join-Path $ScratchDir ("run-gate-" + $PID)
New-Item -ItemType Directory -Force -Path $workRoot | Out-Null

try {
    # --- Startup ---
    $startupStepsPath = Join-Path $workRoot "startup-steps.txt"
    Write-Utf8Lf $startupStepsPath "# startup timing: draws three frames and quits`n"

    function Measure-Startup([string]$TargetPath, [string]$Label, [string]$Mode) {
        $ffList = New-Object System.Collections.Generic.List[double]
        $wallList = New-Object System.Collections.Generic.List[double]
        $notePaintedList = New-Object System.Collections.Generic.List[double]
        $runsDetail = New-Object System.Collections.Generic.List[object]

        $warmDir = Join-Path $workRoot "startup-$Label-$Mode-warm"
        if ($Mode -eq "warm") {
            New-Item -ItemType Directory -Force -Path $warmDir | Out-Null
            Copy-Item -Force $Exe (Join-Path $warmDir "marklore-gate.exe")
        }

        for ($r = 1; $r -le $StartupRuns; $r++) {
            if ($Mode -eq "cold") {
                $runDir = Join-Path $workRoot "startup-$Label-cold-$r"
                New-Item -ItemType Directory -Force -Path $runDir | Out-Null
                Copy-Item -Force $Exe (Join-Path $runDir "marklore-gate.exe")
                $dataDir = Join-Path $runDir "data"
            } else {
                $runDir = $warmDir
                $dataDir = Join-Path $warmDir "data-$r"
            }
            New-Item -ItemType Directory -Force -Path $dataDir | Out-Null
            $exeCopy = Join-Path $runDir "marklore-gate.exe"
            $sw = [System.Diagnostics.Stopwatch]::StartNew()
            $p = Start-IsolatedGate -FilePath $exeCopy -ArgumentList @("--script", $startupStepsPath, "--size", "1000x780", $TargetPath) -DataDir $dataDir -Wait
            $sw.Stop()
            $logPath = Join-Path $dataDir "marklore-gate.log"
            $logLines = Read-Utf8Lines $logPath
            $milestones = @{}
            foreach ($ln in $logLines) {
                if ($ln -match '^startup ([^:]+): ([0-9.]+) ms$') {
                    $milestones[$matches[1]] = [double]$matches[2]
                }
            }
            if ($milestones.ContainsKey("first frame presented")) {
                $ffList.Add($milestones["first frame presented"])
            }
            if ($milestones.ContainsKey("note text painted")) {
                $notePaintedList.Add($milestones["note text painted"])
            }
            $wallMs = $sw.Elapsed.TotalMilliseconds
            $wallList.Add($wallMs)
            $runsDetail.Add([pscustomobject]@{
                run        = $r
                exit_code  = $p.ExitCode
                wall_ms    = [Math]::Round($wallMs, 2)
                milestones = $milestones
            })
            if ($Mode -eq "cold") {
                Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $runDir
            } else {
                Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dataDir
            }
        }
        if ($Mode -eq "warm") {
            Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $warmDir
        }
        return [pscustomobject]@{
            first_frame_ms  = Get-Stats $ffList.ToArray()
            note_painted_ms = Get-Stats $notePaintedList.ToArray()
            wall_ms         = Get-Stats $wallList.ToArray()
            runs            = $runsDetail
        }
    }

    Write-Host "Measuring startup (big.md cold & warm, lib15k cold & warm)..."
    $startupBigCold = Measure-Startup $bigMdPath "big" "cold"
    $startupBigWarm = Measure-Startup $bigMdPath "big" "warm"
    $startupLibCold = Measure-Startup $lib15kDir "lib15k" "cold"
    $startupLibWarm = Measure-Startup $lib15kDir "lib15k" "warm"

    # --- Interaction (big.md) ---
    Write-Host "Measuring interaction (100 type, 100 backspace, 100 scroll, 20 enter, 10x20-line paste on big.md)..."
    $interDir = Join-Path $workRoot "interact"
    $interDataDir = Join-Path $interDir "data"
    New-Item -ItemType Directory -Force -Path $interDataDir | Out-Null
    $interExe = Join-Path $interDir "marklore-gate.exe"
    Copy-Item -Force $Exe $interExe
    $interStepsPath = Join-Path $workRoot "interact-steps.txt"
    $pasteLine = (1..20 | ForEach-Object { 'Pasted paragraph line ' + $_ + ' with **bold** and $x_' + $_ + ' + y_' + $_ + '$ math.' }) -join '\n\n'
    $interBody = @'
refresh off
caret-after BENCH_TYPING_ANCHOR
bench-op 100 type x
bench-op 100 key backspace
scrollbar
bench-op 100 scroll -120
scrollbar
caret-after BENCH_TYPING_ANCHOR
bench-op 20 key enter
'@ + "`nbench-op 10 paste $pasteLine`n"
    Write-Utf8Lf $interStepsPath $interBody
    $null = Start-IsolatedGate -FilePath $interExe -ArgumentList @("--script", $interStepsPath, "--size", "1000x780", $bigMdPath) -DataDir $interDataDir -Wait -Trace
    $interLogPath = Join-Path $interDataDir "marklore-gate.log"
    $interLog = Read-Utf8Lines $interLogPath

    $phases = New-Object System.Collections.Generic.List[object]
    $curPhase = $null
    $scrollbars = New-Object System.Collections.Generic.List[string]
    foreach ($ln in $interLog) {
        if ($ln -match '^scrollbar → (.+)$') {
            $scrollbars.Add($matches[1])
        } elseif ($ln -match '^BENCH_OP (\d+) (\S+)$') {
            $curPhase = [pscustomobject]@{
                op      = $matches[2]
                count   = [int]$matches[1]
                metrics = @{}
                extra   = New-Object System.Collections.Generic.List[string]
            }
            $phases.Add($curPhase)
        } elseif ($null -ne $curPhase -and $ln -match '^TRACE_SUMMARY (.+)$') {
            $body = $matches[1]
            if ($body -match '^(.+?): n=(\d+) total=([0-9.]+)ms avg=([0-9.]+)us p50=(\d+)us p95=(\d+)us max=([0-9.]+)us$') {
                $curPhase.metrics[$matches[1]] = [pscustomobject]@{
                    n        = [int]$matches[2]
                    total_ms = [double]$matches[3]
                    avg_us   = [double]$matches[4]
                    p50_ms   = [Math]::Round(([double]$matches[5]) / 1000.0, 3)
                    p95_ms   = [Math]::Round(([double]$matches[6]) / 1000.0, 3)
                    max_ms   = [Math]::Round(([double]$matches[7]) / 1000.0, 3)
                }
            } else {
                $curPhase.extra.Add($body)
            }
        } elseif (-not $ln.StartsWith("TRACE ")) {
            $curPhase = $null
        }
    }
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $interDir

    # --- Link Preview (270 KB cold & warm) ---
    Write-Host "Measuring link preview (270 KB cold & warm)..."
    $prevDir = Join-Path $workRoot "preview"
    $prevDataDir = Join-Path $prevDir "data"
    New-Item -ItemType Directory -Force -Path $prevDataDir | Out-Null
    $prevExe = Join-Path $prevDir "marklore-gate.exe"
    Copy-Item -Force $Exe $prevExe
    $prevTargetPath = Join-Path $prevDir "preview-target-270k.md"
    $prevHostPath = Join-Path $prevDir "preview-host.md"
    $psb = New-Object System.Text.StringBuilder(285000)
    [void]$psb.Append("# Preview Target 270KB`n`n")
    for ($k = 1; $k -le 2000; $k++) {
        [void]$psb.Append("Paragraph $k filler text for cold link preview measurement with mixed Latin and 中文 words, keeping document parsing representative of a large vault note.`n`n")
    }
    [void]$psb.Append("<a id=`"sec-end`"></a>`n`n## End Heading Target`n`nTarget body content after heading.`n")
    $prevTargetText = $psb.ToString()
    Write-Utf8Lf $prevTargetPath $prevTargetText
    Write-Utf8Lf $prevHostPath "# Preview Host`n`n- [ColdHeading](preview-target-270k.md#end-heading-target)`n- [WarmAnchor](preview-target-270k.md#sec-end)`n"
    $prevStepsPath = Join-Path $workRoot "preview-steps.txt"
    Write-Utf8Lf $prevStepsPath @"
wait 150
preview-land-trace ColdHeading
wait 250
hover-link Preview
wait 300
preview-land-trace WarmAnchor
close-window
"@
    $null = Start-IsolatedGate -FilePath $prevExe -ArgumentList @("--script", $prevStepsPath, "--size", "1000x780", $prevHostPath) -DataDir $prevDataDir -Wait
    $prevLog = Read-Utf8Lines (Join-Path $prevDataDir "marklore-gate.log")
    $previewCases = [ordered]@{}
    foreach ($ln in $prevLog) {
        if ($ln -match '^preview-land-trace (\S+) → (.+)$') {
            $cname = $matches[1]
            $body = $matches[2]
            $vis = if ($body -match 'visible_ms=([0-9.]+)') { [double]$matches[1] } else { $null }
            $ld = if ($body -match 'loaded_ms=([0-9.]+)') { [double]$matches[1] } else { $null }
            $tgt = if ($body -match 'target_ms=([0-9.]+)') { [double]$matches[1] } else { $null }
            $loadMs = if ($null -ne $vis -and $null -ne $tgt) { [Math]::Round($tgt - $vis, 1) } else { $null }
            $previewCases[$cname] = [pscustomobject]@{
                visible_ms     = $vis
                loaded_ms      = $ld
                target_ms      = $tgt
                load_ms        = $loadMs
                loading_frames = if ($body -match 'loading_frames=(\d+)') { [int]$matches[1] } else { $null }
                wrong_frames   = if ($body -match 'wrong_frames=(\d+)') { [int]$matches[1] } else { $null }
                parse_ms       = if ($body -match 'parse=([0-9.]+)ms') { [double]$matches[1] } else { $null }
                resolve_ms     = if ($body -match 'resolve=([0-9.]+)ms') { [double]$matches[1] } else { $null }
                hints_ms       = if ($body -match 'hints=([0-9.]+)ms') { [double]$matches[1] } else { $null }
                ui_ms          = if ($body -match 'ui=([0-9.]+)ms') { [double]$matches[1] } else { $null }
                raw            = $ln
            }
        }
    }
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $prevDir

    # --- Idle Memory & CPU ---
    function Measure-Idle([string]$TargetPath, [string]$Label, [bool]$IsLibrary) {
        Write-Host "Measuring memory & idle CPU for $Label ($IdleSeconds s idle)..."
        $dir = Join-Path $workRoot "idle-$Label"
        $dataDir = Join-Path $dir "data"
        New-Item -ItemType Directory -Force -Path $dataDir | Out-Null
        $exeCopy = Join-Path $dir "marklore-gate.exe"
        Copy-Item -Force $Exe $exeCopy
        $stepsPath = Join-Path $workRoot "idle-$Label-steps.txt"
        $sleepMs = ($IdleSeconds + 120) * 1000
        if ($IsLibrary) {
            Write-Utf8Lf $stepsPath @"
refresh off
library-idle
backlinks-wait
motion-idle
sleep $sleepMs
"@
        } else {
            Write-Utf8Lf $stepsPath @"
refresh off
state
motion-idle
scrollbar
sleep $sleepMs
"@
        }

        $proc = $null
        try {
            $proc = Start-IsolatedGate -FilePath $exeCopy -ArgumentList @("--script", $stepsPath, "--size", "1000x780", $TargetPath) -DataDir $dataDir
            $logPath = Join-Path $dataDir "marklore-gate.log"
            $openMarker = if ($IsLibrary) { "library-idle →" } else { "state →" }

            $openPrivate = $null
            $openWs = $null
            $afterIdxPrivate = $null
            $afterIdxWs = $null
            $libraryIdleLine = ""
            $backlinksLine = ""
            $motionIdleLine = ""
            $scrollbarIdleLine = ""
            $openTime = $null

            $deadline = [DateTime]::UtcNow.AddSeconds(180)
            while ([DateTime]::UtcNow -lt $deadline) {
                if ($proc.HasExited) { throw "Gate process exited unexpectedly during $Label setup (code $($proc.ExitCode))" }
                if (Test-Path $logPath) {
                    $lines = Read-Utf8Lines $logPath
                    foreach ($ln in $lines) {
                        if ($null -eq $openTime -and $ln.StartsWith($openMarker)) {
                            $proc.Refresh()
                            $openPrivate = $proc.PrivateMemorySize64
                            $openWs = $proc.WorkingSet64
                            $openTime = [DateTime]::UtcNow
                            if ($IsLibrary) { $libraryIdleLine = $ln }
                        }
                        if ($IsLibrary -and $backlinksLine -eq "" -and $ln.StartsWith("backlinks-wait →")) {
                            $proc.Refresh()
                            $afterIdxPrivate = $proc.PrivateMemorySize64
                            $afterIdxWs = $proc.WorkingSet64
                            $backlinksLine = $ln
                        }
                        if ($motionIdleLine -eq "" -and $ln.StartsWith("motion-idle ")) {
                            $motionIdleLine = $ln
                        }
                        if (-not $IsLibrary -and $scrollbarIdleLine -eq "" -and $ln.StartsWith("scrollbar →")) {
                            $scrollbarIdleLine = $ln
                        }
                    }
                    if ($null -ne $openTime -and $motionIdleLine -ne "" -and ($IsLibrary -or $scrollbarIdleLine -ne "") -and (-not $IsLibrary -or $backlinksLine -ne "")) {
                        break
                    }
                }
                Start-Sleep -Milliseconds 100
            }
            if ($null -eq $openTime -or $motionIdleLine -eq "") {
                throw "Timed out waiting for open/motion-idle markers in $Label"
            }

            # Initial 60s Idle CPU window
            $proc.Refresh()
            $cpu0 = $proc.TotalProcessorTime.TotalSeconds
            $t0 = [DateTime]::UtcNow
            Start-Sleep -Seconds $CpuSeconds
            $proc.Refresh()
            $cpu1 = $proc.TotalProcessorTime.TotalSeconds
            $t1 = [DateTime]::UtcNow
            $wall1 = ($t1 - $t0).TotalSeconds
            $cpuPct1 = 100.0 * ($cpu1 - $cpu0) / $wall1

            # Wait until IdleSeconds - CpuSeconds, then measure steady-state CPU for final CpuSeconds
            $steadyStart = $openTime.AddSeconds([Math]::Max(0, $IdleSeconds - $CpuSeconds))
            $remPre = ($steadyStart - [DateTime]::UtcNow).TotalSeconds
            if ($remPre -gt 0.5) {
                Start-Sleep -Milliseconds ([int]($remPre * 1000))
            }
            $proc.Refresh()
            $cpuS0 = $proc.TotalProcessorTime.TotalSeconds
            $ts0 = [DateTime]::UtcNow
            $targetEnd = $openTime.AddSeconds($IdleSeconds)
            $remSteady = ($targetEnd - [DateTime]::UtcNow).TotalSeconds
            if ($remSteady -gt 0.5) {
                Start-Sleep -Milliseconds ([int]($remSteady * 1000))
            }
            $proc.Refresh()
            $cpuS1 = $proc.TotalProcessorTime.TotalSeconds
            $ts1 = [DateTime]::UtcNow
            $wallSteady = ($ts1 - $ts0).TotalSeconds
            $cpuPctSteady = if ($wallSteady -gt 0.05) { [Math]::Round(100.0 * ($cpuS1 - $cpuS0) / $wallSteady, 3) } else { $null }

            $idle10mPrivate = $proc.PrivateMemorySize64
            $idle10mWs = $proc.WorkingSet64
        } finally {
            if ($null -ne $proc -and -not $proc.HasExited) {
                try {
                    $proc.Kill()
                    $proc.WaitForExit(5000) | Out-Null
                } catch {}
            }
            Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dir
        }

        return [pscustomobject]@{
            open_private_bytes       = $openPrivate
            open_working_set_bytes   = $openWs
            after_index_private_bytes = $afterIdxPrivate
            after_index_working_set_bytes = $afterIdxWs
            idle10m_private_bytes    = $idle10mPrivate
            idle10m_working_set_bytes = $idle10mWs
            idle_cpu_initial_pct_1core = [Math]::Round($cpuPct1, 3)
            idle_cpu_initial_s       = [Math]::Round($cpu1 - $cpu0, 3)
            idle_cpu_initial_wall_s  = [Math]::Round($wall1, 2)
            idle_cpu_steady_pct_1core = $cpuPctSteady
            idle_cpu_steady_s        = [Math]::Round($cpuS1 - $cpuS0, 3)
            idle_cpu_steady_wall_s   = [Math]::Round($wallSteady, 2)
            library_idle             = $libraryIdleLine
            backlinks_wait           = $backlinksLine
            motion_idle              = $motionIdleLine
            scrollbar_after_idle     = $scrollbarIdleLine
        }
    }

    $idleBig = Measure-Idle $bigMdPath "big" $false
    $idleLib = Measure-Idle $lib15kDir "lib15k" $true

    $result = [pscustomobject]@{
        machine = [pscustomobject]@{
            cpu_count = [Environment]::ProcessorCount
            os        = [System.Environment]::OSVersion.VersionString
        }
        data = [pscustomobject]@{
            big_chars    = $bigChars
            big_bytes    = $bigBytes
            big_chapters = $bigChapters
            lib15k       = $libStats
        }
        size = [pscustomobject]@{
            release_exe_bytes = $sizeExeBytes
            release_zip_bytes = $sizeZipBytes
            shot_exe_bytes    = $shotExeBytes
        }
        startup = [pscustomobject]@{
            big_cold    = $startupBigCold
            big_warm    = $startupBigWarm
            lib15k_cold = $startupLibCold
            lib15k_warm = $startupLibWarm
        }
        interaction = [pscustomobject]@{
            scrollbars = $scrollbars
            phases     = $phases
        }
        preview = [pscustomobject]$previewCases
        idle = [pscustomobject]@{
            big    = $idleBig
            lib15k = $idleLib
        }
    }

    $json = $result | ConvertTo-Json -Depth 10
    if ($OutJson -ne "") {
        Write-Utf8Lf $OutJson $json
        Write-Host "Wrote results JSON to $OutJson"
    } else {
        Write-Output $json
    }
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $workRoot
}
