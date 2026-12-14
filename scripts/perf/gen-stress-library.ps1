<#
.SYNOPSIS
  Deterministic generator for the T232/T255 stress-test Markdown library.

.DESCRIPTION
  Generates a fixed-seed library under a scratch directory containing:
  - About 1000 Markdown notes in nested folders (depth 1..4) with realistic
    headings, lists, GFM tables, fenced code blocks, inline and display math,
    inter-note wiki/relative links, and reused images from repository assets/.
  - One multi-MB note (big-3mb.md, ~3.0 MB) at the library root.
  - Optional JSON manifest outside the library with selected 20+ tab candidates
    (mixing math-heavy, image-heavy, table-heavy, code-heavy, and linked notes)
    and a deterministic tree SHA-256 digest.

  Fixed seed produces byte-for-byte identical output on every run.
  Never writes into %APPDATA%, %LOCALAPPDATA%, or the repository root.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/perf/gen-stress-library.ps1 `
    -OutDir <scratch-dir>\lib-1k `
    -ManifestOut <scratch-dir>\lib-1k.manifest.json
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$OutDir,
    [string]$ManifestOut = "",
    [int]$Seed = 20261209,
    [int]$NoteCount = 1000,
    [double]$BigNoteTargetMB = 3.0,
    [string]$RepoRoot = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($NoteCount -lt 60) {
    throw "NoteCount must be at least 60 (got $NoteCount)."
}
if ($BigNoteTargetMB -lt 0.5) {
    throw "BigNoteTargetMB must be at least 0.5 (got $BigNoteTargetMB)."
}

if ($RepoRoot -eq "") {
    $RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
} else {
    $RepoRoot = (Resolve-Path $RepoRoot).Path
}

function Normalize-FullPath([string]$Path) {
    return [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
}

function Assert-SafeScratchPath([string]$TargetPath, [string]$RepoPath) {
    $full = Normalize-FullPath $TargetPath
    $repo = Normalize-FullPath $RepoPath
    $blocked = @(
        $repo,
        (Normalize-FullPath $env:APPDATA),
        (Normalize-FullPath $env:LOCALAPPDATA),
        (Normalize-FullPath (Join-Path $env:USERPROFILE "Documents"))
    )
    foreach ($b in $blocked) {
        if (-not $b) { continue }
        if ($full.Equals($b, [System.StringComparison]::OrdinalIgnoreCase) -or
            $full.StartsWith($b + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to write stress library inside protected path '$b': '$full'"
        }
    }
    if ($full -match '(?i)\\OneDrive(\\|$)') {
        throw "Refusing to write stress library inside OneDrive: '$full'"
    }
}

Assert-SafeScratchPath $OutDir $RepoRoot
$OutDirFull = Normalize-FullPath $OutDir

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-Utf8Lf([string]$Path, [string]$Text) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
    [System.IO.File]::WriteAllText($Path, $Text.Replace("`r`n", "`n"), $Utf8NoBom)
}

function From-CodePoints([int[]]$Codes) {
    $chars = New-Object char[] $Codes.Length
    for ($i = 0; $i -lt $Codes.Length; $i++) {
        $chars[$i] = [char]$Codes[$i]
    }
    return [string]::new($chars)
}

# Bilingual CJK tokens encoded via code points so this .ps1 stays 100% pure ASCII
# and parses identically on every Windows PowerShell 5.1 locale.
$CjkNoteTitle   = From-CodePoints @(0x7B14, 0x8BB0)                                     # Note
$CjkSection     = From-CodePoints @(0x7AE0, 0x8282)                                     # Section
$CjkSummary     = From-CodePoints @(0x6458, 0x8981)                                     # Summary
$CjkBacklinkTxt = From-CodePoints @(0x53CD, 0x5411, 0x94FE, 0x63A5, 0x4E0E, 0x7D22, 0x5F15, 0x6D4B, 0x8BD5) # Backlink & index test
$CjkProsePhrase = From-CodePoints @(0x957F, 0x6587, 0x6863, 0x6392, 0x7248, 0x3001, 0x6570, 0x5B66, 0x516C, 0x5F0F, 0x4E0E, 0x56FE, 0x50CF, 0x6E32, 0x67D3, 0x7A33, 0x5B9A, 0x6027, 0x538B, 0x529B, 0x6D4B, 0x8BD5) # Long-doc layout, math & image rendering stress test

# Locate reusable image assets inside repository assets/
$assetsRoot = Join-Path $RepoRoot "assets"
if (-not (Test-Path $assetsRoot)) {
    throw "Repository assets directory not found at $assetsRoot"
}

$wantedAssets = @(
    "filter-response.png",
    "sampling-aliasing.svg",
    "spectrum-overview.svg",
    "window-icon-hann.svg",
    "window-icon-rect.svg",
    "ai-conflict-guard.gif",
    "ai-mark-run.gif",
    "ai-proposal-review.gif"
)

$allAssetFiles = @(Get-ChildItem -Path $assetsRoot -Recurse -File)
$resolvedAssets = New-Object System.Collections.Generic.List[object]
foreach ($name in $wantedAssets) {
    $match = $allAssetFiles | Where-Object { $_.Name -eq $name } | Sort-Object FullName | Select-Object -First 1
    if ($null -eq $match) {
        throw "Expected reusable asset '$name' not found under $assetsRoot"
    }
    $resolvedAssets.Add([pscustomobject]@{
        Name = $name
        Src  = $match.FullName
        Rel  = "_assets/$name"
    })
}

# Prepare clean destination directory
if (Test-Path $OutDirFull) {
    Remove-Item -Recurse -Force $OutDirFull
}
New-Item -ItemType Directory -Force -Path $OutDirFull | Out-Null

$destAssetsDir = Join-Path $OutDirFull "_assets"
New-Item -ItemType Directory -Force -Path $destAssetsDir | Out-Null
foreach ($asset in $resolvedAssets) {
    Copy-Item -Force $asset.Src (Join-Path $destAssetsDir $asset.Name)
}

# Deterministic folder hierarchy (depths 1..4)
$rng = New-Object System.Random($Seed)
$domains = @("01-foundations", "02-mathematics", "03-systems", "04-experiments", "05-reading")
$folderRels = New-Object System.Collections.Generic.List[string]
$folderRels.Add("") # root folder

foreach ($dom in $domains) {
    $folderRels.Add($dom)
    for ($t = 1; $t -le 3; $t++) {
        $d2 = "$dom/topic_{0:D2}" -f $t
        $folderRels.Add($d2)
        for ($g = 1; $g -le 2; $g++) {
            $d3 = "$d2/group_{0:D2}" -f $g
            $folderRels.Add($d3)
            if ($t -eq 1 -and $g -eq 1) {
                for ($l = 1; $l -le 2; $l++) {
                    $d4 = "$d3/leaf_{0:D2}" -f $l
                    $folderRels.Add($d4)
                }
            }
        }
    }
}

# Allocate NoteCount notes deterministically across all 61 folders (min 6 each)
$folderCount = $folderRels.Count
$counts = New-Object int[] $folderCount
$minPerFolder = 6
$remaining = $NoteCount
for ($i = 0; $i -lt $folderCount; $i++) {
    $counts[$i] = $minPerFolder
    $remaining -= $minPerFolder
}
for ($i = 0; $i -lt $folderCount; $i++) {
    if ($remaining -le 0) { break }
    $left = $folderCount - $i - 1
    $maxAdd = [Math]::Min(44, $remaining)
    $minAdd = [Math]::Max(0, $remaining - $left * 44)
    if ($i -eq $folderCount - 1) {
        $add = $remaining
    } else {
        $hi = [Math]::Min($maxAdd, [int]([Math]::Ceiling($remaining / [Math]::Max(1, $left + 1) * 2.0)))
        if ($hi -lt $minAdd) { $hi = $minAdd }
        $add = $rng.Next($minAdd, $hi + 1)
    }
    $counts[$i] += $add
    $remaining -= $add
}

# Precompute note relative paths and profiles
$notes = New-Object System.Collections.Generic.List[object]
$noteNum = 1
for ($fi = 0; $fi -lt $folderCount; $fi++) {
    $relDir = $folderRels[$fi]
    if ($relDir -ne "") {
        New-Item -ItemType Directory -Force -Path (Join-Path $OutDirFull ($relDir.Replace('/', '\'))) | Out-Null
    }
    for ($k = 1; $k -le $counts[$fi]; $k++) {
        $stem = "note_{0:D4}" -f $noteNum
        $rel = if ($relDir -eq "") { "$stem.md" } else { "$relDir/$stem.md" }
        $depth = if ($relDir -eq "") { 0 } else { $relDir.Split('/').Count }
        $profile = switch ($noteNum % 10) {
            1 { "math" }
            2 { "image" }
            3 { "table" }
            4 { "code" }
            5 { "mixed" }
            6 { "math" }
            7 { "image" }
            8 { "mixed" }
            9 { "table" }
            default { "prose" }
        }
        $notes.Add([pscustomobject]@{
            Id      = $noteNum
            Stem    = $stem
            Rel     = $rel
            Depth   = $depth
            Profile = $profile
        })
        $noteNum++
    }
}

$topics = @(
    "Fourier Analysis", "Spectral Estimation", "Cache Coherence", "Incremental Layout",
    "Backlink Graphs", "Matrix Factorization", "Signal Filtering", "Concurrency Control",
    "Vector Indexing", "Document Serialization", "Differential Equations", "Storage Compaction"
)
$tags = @("math", "layout", "memory", "index", "graphics", "systems", "notes", "bench", "proof", "io")

# Build 30 deterministic tab candidates across diverse profiles and depths
$tabCandidates = New-Object System.Collections.Generic.List[string]
$profileQuotas = @(
    @{ Profile = "math";  Need = 8 },
    @{ Profile = "image"; Need = 8 },
    @{ Profile = "table"; Need = 5 },
    @{ Profile = "code";  Need = 5 },
    @{ Profile = "mixed"; Need = 4 }
)
foreach ($pq in $profileQuotas) {
    $picked = 0
    for ($i = 0; $i -lt $notes.Count -and $picked -lt $pq.Need; $i += 7) {
        if ($notes[$i].Profile -eq $pq.Profile -and -not $tabCandidates.Contains($notes[$i].Rel)) {
            $tabCandidates.Add($notes[$i].Rel)
            $picked++
        }
    }
    if ($picked -lt $pq.Need) {
        foreach ($n in $notes) {
            if ($picked -ge $pq.Need) { break }
            if ($n.Profile -eq $pq.Profile -and -not $tabCandidates.Contains($n.Rel)) {
                $tabCandidates.Add($n.Rel)
                $picked++
            }
        }
    }
}

# Write the ~1000 library notes
$totalNoteBytes = [long]0
for ($idx = 0; $idx -lt $notes.Count; $idx++) {
    $n = $notes[$idx]
    $id = $n.Id
    $prefix = "../" * $n.Depth
    $topicA = $topics[$rng.Next(0, $topics.Count)]
    $topicB = $topics[$rng.Next(0, $topics.Count)]
    $tagA = $tags[$rng.Next(0, $tags.Count)]
    $tagB = $tags[$rng.Next(0, $tags.Count)]

    # Deterministic inter-note links: hub + nearby + distant notes
    $hubIdx = ($id % 12)
    $peer1Idx = ($idx + 13) % $notes.Count
    $peer2Idx = ($idx + 197) % $notes.Count
    $peer3Idx = ($idx + 509) % $notes.Count
    $hub   = $notes[$hubIdx]
    $peer1 = $notes[$peer1Idx]
    $peer2 = $notes[$peer2Idx]
    $peer3 = $notes[$peer3Idx]

    $sb = New-Object System.Text.StringBuilder(4096)
    [void]$sb.Append("# $CjkNoteTitle $id`: $topicA and $topicB`n`n")
    [void]$sb.Append("> $CjkSummary`: $CjkBacklinkTxt ($($n.Profile) profile, depth $($n.Depth), tags ``#$tagA`` ``#$tagB``).`n`n")
    [void]$sb.Append("Cross-references: [[$($hub.Stem)]], [[$($peer1.Stem)]], [Peer $($peer2.Id)]($prefix$($peer2.Rel)), [Peer $($peer3.Id)]($prefix$($peer3.Rel)), and [Large Stress Note](${prefix}big-3mb.md).`n`n")

    # Place figures above the fold on image-heavy notes so opening the tab decodes real assets immediately
    if ($n.Profile -eq "image" -or ($id % 11 -eq 0)) {
        [void]$sb.Append("## Figures and Visual Checks`n`n")
        $imgCount = if ($n.Profile -eq "image") { 4 } else { 1 }
        for ($im = 0; $im -lt $imgCount; $im++) {
            $asset = $resolvedAssets[($idx + $im) % $resolvedAssets.Count]
            [void]$sb.Append("![Figure $($im + 1) $($asset.Name)]($prefix$($asset.Rel))`n`n")
        }
    }

    [void]$sb.Append("## 1. $CjkSection Overview`n`n")
    [void]$sb.Append("$CjkProsePhrase. In note $id we combine structured prose on **$topicA**, *incremental evaluation*, inline code ``stage_${id}_eval()``, and inline math `$\lambda_{$id} = \frac{1}{$id + 1} \sum_{k=1}^{8} \alpha_k$` to exercise parsing, backlink indexing, and rich text layout.`n`n")
    [void]$sb.Append("- [x] Verified cross-link target [[$($peer1.Stem)]] and relative link resolution`n")
    [void]$sb.Append("- [ ] Benchmark memory stability for ``$($n.Profile)`` workload across multi-tab sessions`n")
    [void]$sb.Append("  - Sub-item $id.1: inspect private bytes, working set, CPU time, and handle count`n")
    [void]$sb.Append("  - Sub-item $id.2: confirm deterministic byte-for-byte fixtures under seed ``$Seed```n`n")

    # Profile-specific rich content
    if ($n.Profile -eq "math" -or ($id % 3 -eq 0)) {
        $eqReps = if ($n.Profile -eq "math") { 6 } else { 1 }
        [void]$sb.Append("## 2. Mathematical Formulation`n`n")
        for ($e = 1; $e -le $eqReps; $e++) {
            $eqTag = "$id.$e"
            [void]$sb.Append("Consider operator `$T_{$e}(f)`$ acting on `$L^2(\mathbb{R})`$, satisfying `$\|T_{$e} f\|_2 \le C_{$e} \|f\|_2$` with residual `$\varepsilon_{$e} = 10^{-$($e + 2)}$`:`n`n")
            [void]$sb.Append("`$`$`n\widehat{f}_{$e}(\omega) = \int_{-\infty}^{\infty} f(t) e^{-i \omega t} \, dt = \sum_{n=0}^{$($e * 4)} \frac{(-i\omega)^n}{n!} \mu_{n,$id} \tag{$eqTag}`n`$`$`n`n")
        }
        [void]$sb.Append("By Parseval's identity and `$\text{Eq. } ($id.1)$`, the spectral energy stays bounded across nested blocks.`n`n")
    }

    if ($n.Profile -eq "table" -or ($id % 4 -eq 0)) {
        $rows = if ($n.Profile -eq "table") { 14 } else { 4 }
        [void]$sb.Append("## 4. Measurement Table`n`n")
        [void]$sb.Append("| Stage | Formula | Samples | Latency (ms) | Notes |`n")
        [void]$sb.Append("| :--- | :---: | ---: | ---: | :--- |`n")
        for ($r = 1; $r -le $rows; $r++) {
            $lat = [Math]::Round(0.45 + (($id + $r * 7) % 35) * 0.12, 2)
            [void]$sb.Append("| S$r-$topicA | `$\Delta_{$r} = \tau_{$r}/N$` | $($r * 25) | $lat | link [[$($peer2.Stem)]] |`n")
        }
        [void]$sb.Append("`n")
    }

    if ($n.Profile -eq "code" -or ($id % 5 -eq 0)) {
        $blocks = if ($n.Profile -eq "code") { 3 } else { 1 }
        [void]$sb.Append("## 5. Reference Implementation`n`n")
        for ($cb = 1; $cb -le $blocks; $cb++) {
            [void]$sb.Append("``````rust`n// Note $id block $cb ($topicA)`npub fn eval_stage_${id}_${cb}(input: &[f64]) -> f64 {`n    let mut acc = 0.0_f64;`n    for (i, &v) in input.iter().enumerate() {`n        acc += v * (1.0 / ((i + $cb) as f64));`n    }`n    acc`n}`n```````n`n")
        }
    }

    # Extra structured paragraphs so regular notes span ~2 KB to ~8 KB
    $extraParas = 2 + ($rng.Next(0, 5))
    [void]$sb.Append("## 6. Discussion`n`n")
    for ($p = 1; $p -le $extraParas; $p++) {
        [void]$sb.Append("Paragraph $p of note ${id}: $CjkProsePhrase. Tracking **$topicB** alongside ``#$tagA`` ensures that directory enumeration, full-text tokenization, backlink graph extraction, and tab-switching caches operate on realistic mixed-script Markdown content rather than empty stubs. Inline expressions like `$x_{$p}^2 + y_{$p}^2 = r_{$id}^2$` and links such as [Hub $($hub.Id)]($prefix$($hub.Rel)) keep graph density non-trivial.`n`n")
    }

    $content = $sb.ToString()
    $destPath = Join-Path $OutDirFull ($n.Rel.Replace('/', '\'))
    Write-Utf8Lf $destPath $content
    $totalNoteBytes += $Utf8NoBom.GetByteCount($content)
}

# Generate the multi-MB note (big-3mb.md) at the library root
$bigNoteRel = "big-3mb.md"
$bigNotePath = Join-Path $OutDirFull $bigNoteRel
$targetBytes = [long]([Math]::Round($BigNoteTargetMB * 1024.0 * 1024.0))
$bigSb = New-Object System.Text.StringBuilder([int]($targetBytes + 65536))
[void]$bigSb.Append("# Multi-MB Stress Note (~$([Math]::Round($BigNoteTargetMB, 1)) MB)`n`n")
[void]$bigSb.Append("STRESS_DOC_START_MARKER $CjkProsePhrase. This deterministic multi-megabyte Markdown note stresses full-document parsing, layout caching, scrollbar travel, and steady-state memory after scrolling to the end.`n`n")
[void]$bigSb.Append("Related library anchors: [[note_0001]], [[note_0002]], [Note 10]($($notes[9].Rel)), and [Note 500]($($notes[499].Rel)).`n`n")

$chapter = 1
$approxBytes = $Utf8NoBom.GetByteCount($bigSb.ToString())
while ($approxBytes -lt ($targetBytes - 4096)) {
    $linkTarget = $notes[($chapter * 19) % $notes.Count]
    $chunkSb = New-Object System.Text.StringBuilder(4096)
    [void]$chunkSb.Append("## Chapter $chapter ($CjkSection $chapter): Incremental Layout and Memory Stress`n`n")
    [void]$chunkSb.Append("Section $chapter.1: $CjkProsePhrase. In large technical documents, **incremental block measurement**, *text shaping*, inline code ``chunk_measure_$chapter()``, and inline math `$\sum_{k=1}^{$chapter} \frac{1}{k^2 + 1} \approx \frac{\pi \coth(\pi) - 1}{2}$` determine whether scrolling to the end of a 3 MB note stays bounded in private bytes and working set. See also [[$($linkTarget.Stem)]] and [Ref $($linkTarget.Id)]($($linkTarget.Rel)).`n`n")
    [void]$chunkSb.Append("Section $chapter.2: Detailed prose paragraph ensuring realistic soft-wrapping across viewport widths, mixed Latin and CJK glyph runs, punctuation kerning, and block-height cache stability as the viewport advances through thousands of blocks. Parameter ``stride=$($chapter % 64)`` and formula `$f_{$chapter}(x) = e^{-x^2/2} \cos($chapter x)$` vary deterministically per chapter.`n`n")
    [void]$chunkSb.Append("- [x] Chapter $chapter checklist item A: verify paragraph layout and inline math `$a_{$chapter}^2 + b_{$chapter}^2 = c_{$chapter}^2$`n")
    [void]$chunkSb.Append("- [ ] Chapter $chapter checklist item B: confirm scrollbar offset reaches document end cleanly`n")
    [void]$chunkSb.Append("  - Nested detail $chapter.a: zero leaked handles after prolonged idle period`n`n")

    if ($chapter % 3 -eq 0) {
        [void]$chunkSb.Append("| Chapter | Metric | Expression | Estimate |`n")
        [void]$chunkSb.Append("| :---: | :--- | :---: | ---: |`n")
        [void]$chunkSb.Append("| $chapter | Layout pass | `$\Delta t_{$chapter}$` | $([Math]::Round(0.8 + ($chapter % 11) * 0.15, 2)) ms |`n")
        [void]$chunkSb.Append("| $chapter | Working set | `$W_{$chapter}$` | $(140 + ($chapter % 55)) MiB |`n`n")
    }
    if ($chapter % 4 -eq 0) {
        [void]$chunkSb.Append("``````rust`nfn stress_chapter_$chapter(acc: u64, steps: usize) -> u64 {`n    let mut s = acc.wrapping_add($chapter);`n    for k in 0..steps {`n        s = s.rotate_left(3) ^ ((k as u64).wrapping_mul(0x9E37_79B9));`n    }`n    s`n}`n```````n`n")
    }
    if ($chapter % 5 -eq 0) {
        [void]$chunkSb.Append("`$`$`n\mathcal{E}_{$chapter} = \int_0^1 \left( \frac{\partial u}{\partial x} \right)^2 dx + \sum_{j=1}^{4} \beta_{j,$chapter} \phi_j(x)`n`$`$`n`n")
    }
    if ($chapter % 40 -eq 0) {
        $asset = $resolvedAssets[($chapter / 40) % $resolvedAssets.Count]
        [void]$chunkSb.Append("![Stress chapter $chapter figure]($($asset.Rel))`n`n")
    }

    $chunkText = $chunkSb.ToString()
    [void]$bigSb.Append($chunkText)
    $approxBytes += $Utf8NoBom.GetByteCount($chunkText)
    $chapter++
}

[void]$bigSb.Append("## End of Stress Document`n`n")
[void]$bigSb.Append("STRESS_DOC_END_MARKER Final paragraph after $($chapter - 1) chapters. Reaching this marker confirms full scroll travel to the bottom of the multi-MB note.`n")

$bigText = $bigSb.ToString()
Write-Utf8Lf $bigNotePath $bigText
$bigBytes = (Get-Item $bigNotePath).Length

# Compute deterministic tree SHA-256 across all generated files (sorted by relative path)
$sha = [System.Security.Cryptography.SHA256]::Create()
try {
    $allFiles = @(Get-ChildItem -Path $OutDirFull -Recurse -File | Sort-Object { $_.FullName.Substring($OutDirFull.Length + 1).Replace('\', '/') })
    $indexSb = New-Object System.Text.StringBuilder
    $totalTreeBytes = [long]0
    foreach ($f in $allFiles) {
        $rel = $f.FullName.Substring($OutDirFull.Length + 1).Replace('\', '/')
        $stream = [System.IO.File]::OpenRead($f.FullName)
        try {
            $hashBytes = $sha.ComputeHash($stream)
        } finally {
            $stream.Dispose()
        }
        $hex = [System.BitConverter]::ToString($hashBytes).Replace("-", "").ToLowerInvariant()
        [void]$indexSb.Append("$rel|$($f.Length)|$hex`n")
        $totalTreeBytes += $f.Length
    }
    $treeHashBytes = $sha.ComputeHash($Utf8NoBom.GetBytes($indexSb.ToString()))
    $treeSha256 = [System.BitConverter]::ToString($treeHashBytes).Replace("-", "").ToLowerInvariant()
} finally {
    $sha.Dispose()
}

$manifest = [pscustomobject]@{
    seed             = $Seed
    note_count       = $notes.Count
    folder_count     = $folderCount
    big_note_rel     = $bigNoteRel
    big_note_bytes   = $bigBytes
    big_note_chapters = ($chapter - 1)
    total_md_files   = ($notes.Count + 1)
    asset_count      = $resolvedAssets.Count
    total_files      = $allFiles.Count
    total_bytes      = $totalTreeBytes
    tree_sha256      = $treeSha256
    assets           = @($resolvedAssets | ForEach-Object { $_.Rel })
    tab_candidates   = @($tabCandidates)
}

if ($ManifestOut -ne "") {
    Assert-SafeScratchPath $ManifestOut $RepoRoot
    Write-Utf8Lf $ManifestOut ($manifest | ConvertTo-Json -Depth 6)
}

Write-Host ("Generated stress library at {0}: {1} notes + {2} ({3:F2} MiB, {4} ch), {5} assets, total {6:F2} MiB, sha256={7}" -f `
    $OutDirFull, $notes.Count, $bigNoteRel, ($bigBytes / 1MB), ($chapter - 1), $resolvedAssets.Count, ($totalTreeBytes / 1MB), $treeSha256.Substring(0, 16))

return $manifest
