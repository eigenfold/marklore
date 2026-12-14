param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,
    [string]$Scratch = (Join-Path ([System.IO.Path]::GetTempPath()) ("marklore-previewids-check-" + [guid]::NewGuid().ToString('N').Substring(0, 8)))
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$exeFull = (Resolve-Path $Exe).Path
$exeDir = Split-Path -Parent $exeFull
New-Item -ItemType Directory -Force -Path $Scratch, "$Scratch\_data", "$Scratch\shots" | Out-Null
$scratchFull = (Resolve-Path $Scratch).Path

function Write-SolidPng([string]$path, [int]$w, [int]$h, [int]$r, [int]$g, [int]$b) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $gr = [System.Drawing.Graphics]::FromImage($bmp)
    $gr.Clear([System.Drawing.Color]::FromArgb($r, $g, $b))
    $gr.Dispose()
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

Write-SolidPng "$scratchFull\dot.png" 28 28 220 48 48
Write-SolidPng "$scratchFull\blue.png" 28 28 48 80 220

$utf8 = New-Object System.Text.UTF8Encoding($false)
function Write-Lf($path, $text) {
    [System.IO.File]::WriteAllText($path, ($text -replace "`r`n", "`n"), $utf8)
}

Write-Lf "$scratchFull\host.md" @'
See [Diagrams](diagrams.md) here.

'@

Write-Lf "$scratchFull\diagrams.md" @'
> ```mermaid
> graph LR
>   A1[Alpha One] --> A2[Alpha Two] --> A3[Alpha Three] --> A4[Alpha Four] --> A5[Alpha Five] --> A6[Alpha Six]
> ```
>
> ```mermaid
> graph LR
>   B1[Beta One] --> B2[Beta Two] --> B3[Beta Three] --> B4[Beta Four] --> B5[Beta Five] --> B6[Beta Six] --> B7[Beta Seven] --> B8[Beta Eight] --> B9[Beta Nine]
> ```

'@

Write-Lf "$scratchFull\tab-img.md" @'
Body ![red dot](dot.png) and footnote[^1].

[^1]: Fn ![blue dot](blue.png) end.

'@

Write-Lf "$scratchFull\other.md" @'
# Other

Active tab so tab 2 is inactive and shows a hover preview.

'@

function Run-Gate([string]$stepsFile) {
    $logPath = Join-Path $exeDir 'marklore-gate.log'
    Remove-Item -Force -ErrorAction SilentlyContinue $logPath
    $prevDataDir = $env:FOLIO_DATA_DIR
    $env:FOLIO_DATA_DIR = "$scratchFull\_data"
    try {
        $p = Start-Process -FilePath $exeFull -ArgumentList @('--size', '1100x560', '--script', $stepsFile, $scratchFull) -Wait -PassThru -NoNewWindow
        if ($p.ExitCode -ne 0) {
            throw "marklore-gate exited with code $($p.ExitCode)"
        }
    } finally {
        if ($null -eq $prevDataDir) { Remove-Item Env:FOLIO_DATA_DIR -ErrorAction SilentlyContinue } else { $env:FOLIO_DATA_DIR = $prevDataDir }
    }
    if (-not (Test-Path $logPath)) {
        throw "missing log $logPath"
    }
    return [System.IO.File]::ReadAllText($logPath)
}

# Pass 1: measure preview card bounds and capture tab hover preview (item 3)
Write-Lf "$scratchFull\steps1.txt" @"
library-idle
open-tree host.md
mode read
wait 200
hover-link Diagrams
wait 800
peek-wait-loaded
wait 1500
preview-state
open-tree tab-img.md
open-tree other.md
wait 300
hover-tab 2
wait 800
tab-preview-state
shot $scratchFull\shots\item3-tab-preview.png
"@

$log1 = Run-Gate "$scratchFull\steps1.txt"
if ($log1 -notmatch 'preview-state → open .* bounds=(\d+),(\d+),(\d+),(\d+)') {
    Write-Host "FAIL: preview-state did not open"
    exit 1
}
$px = [int]$Matches[1]; $py = [int]$Matches[2]; $pw = [int]$Matches[3]; $ph = [int]$Matches[4]

if ($log1 -notmatch 'tab-preview-state → shown tab=tab-img\.md .* page=true bounds=(\d+),(\d+),(\d+),(\d+)') {
    Write-Host "FAIL: tab-preview-state did not show tab-img.md"
    exit 1
}
$tx = [int]$Matches[1]; $ty = [int]$Matches[2]; $tw = [int]$Matches[3]; $th = [int]$Matches[4]

# Pass 2: hover each nested diagram inside the single blockquote and expand each independently (item 2)
$d1x = $px + [int]($pw * 0.5)
$d1y = $py + 115
$d2y = $py + 215
$exX = $px + $pw - 64
$ex1Y = $py + 114
$ex2Y = $py + 214

Write-Lf "$scratchFull\steps2.txt" @"
library-idle
open-tree host.md
mode read
wait 200
hover-link Diagrams
wait 800
peek-wait-loaded
wait 1500
hover-at $d1x $d1y
wait 400
shot $scratchFull\shots\item2-hover1.png
hover-at $d1x $d2y
wait 400
shot $scratchFull\shots\item2-hover2.png
hover-at $exX $ex1Y
wait 300
click-at $exX $ex1Y
wait 400
viewer-state
viewer-close
wait 200
hover-link Diagrams
wait 800
peek-wait-loaded
wait 1000
hover-at $exX $ex2Y
wait 300
click-at $exX $ex2Y
wait 400
viewer-state
"@

$log2 = Run-Gate "$scratchFull\steps2.txt"
$viewerMatches = [regex]::Matches($log2, 'viewer-state → .* drawn (\d+x\d+)')

$h1 = [System.Drawing.Bitmap]::FromFile("$scratchFull\shots\item2-hover1.png")
$h2 = [System.Drawing.Bitmap]::FromFile("$scratchFull\shots\item2-hover2.png")
$tab = [System.Drawing.Bitmap]::FromFile("$scratchFull\shots\item3-tab-preview.png")

try {
    $sx = $h1.Width / 1100.0
    $sy = $h1.Height / 560.0

    function Count-HoverOutline([System.Drawing.Bitmap]$active, [System.Drawing.Bitmap]$other, [int]$ly0, [int]$ly1) {
        $n = 0
        $x0 = [int](($px + 30) * $sx)
        $x1 = [int](($px + $pw - 30) * $sx)
        $y0 = [int]($ly0 * $sy)
        $y1 = [int]($ly1 * $sy)
        $x0 = [Math]::Max(0, $x0); $x1 = [Math]::Min($active.Width, $x1)
        $y0 = [Math]::Max(0, $y0); $y1 = [Math]::Min($active.Height, $y1)
        for ($y = $y0; $y -lt $y1; $y += 2) {
            for ($x = $x0; $x -lt $x1; $x += 2) {
                $ca = $active.GetPixel($x, $y)
                $cb = $other.GetPixel($x, $y)
                $diff = [Math]::Abs($ca.R - $cb.R) + [Math]::Abs($ca.G - $cb.G) + [Math]::Abs($ca.B - $cb.B)
                if ($diff -gt 12 -and ($ca.G - $ca.R) -gt 8) { $n++ }
            }
        }
        return $n
    }

    $d1Green = Count-HoverOutline $h1 $h2 ($py + 52) ($py + 155)
    $d2Green = Count-HoverOutline $h2 $h1 ($py + 157) ($py + 260)

    $tabRed = 0; $tabBlue = 0
    $tx0 = [Math]::Max(0, [int]($tx * $sx))
    $tx1 = [Math]::Min($tab.Width, [int](($tx + $tw) * $sx))
    $ty0 = [Math]::Max(0, [int]($ty * $sy))
    $ty1 = [Math]::Min($tab.Height, [int](($ty + $th) * $sy))
    for ($y = $ty0; $y -lt $ty1; $y += 2) {
        for ($x = $tx0; $x -lt $tx1; $x += 2) {
            $c = $tab.GetPixel($x, $y)
            if ($c.R -gt 180 -and $c.G -lt 80 -and $c.B -lt 80) { $tabRed++ }
            if ($c.B -gt 180 -and $c.R -lt 80 -and $c.G -lt 110) { $tabBlue++ }
        }
    }
} finally {
    $h1.Dispose()
    $h2.Dispose()
    $tab.Dispose()
}

$fail = 0
if ($d1Green -lt 800) {
    Write-Host "FAIL: item 2 diagram 1 missing independent hover outline in blockquote preview (d1Green=$d1Green d2Green=$d2Green)"
    $fail++
}
if ($d2Green -lt 800) {
    Write-Host "FAIL: item 2 diagram 2 missing independent hover outline in blockquote preview (d1Green=$d1Green d2Green=$d2Green)"
    $fail++
}
if ($viewerMatches.Count -lt 2) {
    Write-Host "FAIL: item 2 expected 2 viewer expansions, got $($viewerMatches.Count)"
    $fail++
} elseif ($viewerMatches[0].Groups[1].Value -eq $viewerMatches[1].Groups[1].Value) {
    Write-Host "FAIL: item 2 both expand buttons opened the same diagram ($($viewerMatches[0].Groups[1].Value))"
    $fail++
}
if ($tabRed -lt 100) {
    Write-Host "FAIL: item 3 tab hover preview missing body red image (tabRed=$tabRed)"
    $fail++
}
if ($tabBlue -lt 100) {
    Write-Host "FAIL: item 3 tab hover preview missing footnote blue image (tabBlue=$tabBlue)"
    $fail++
}

if ($fail -gt 0) { exit 1 }
$v1 = $viewerMatches[0].Groups[1].Value
$v2 = $viewerMatches[1].Groups[1].Value
Write-Host "previewids-check: OK (d1Green=$d1Green d2Green=$d2Green viewer=$v1/$v2 tabRed=$tabRed tabBlue=$tabBlue)"
