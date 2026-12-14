param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,
    [string]$Scratch = (Join-Path ([System.IO.Path]::GetTempPath()) ("marklore-footnotes-check-" + [guid]::NewGuid().ToString('N').Substring(0, 8)))
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$exeFull = (Resolve-Path $Exe).Path
$exeDir = Split-Path -Parent $exeFull
New-Item -ItemType Directory -Force -Path $Scratch, "$Scratch\_data", "$Scratch\shots", "$Scratch\html" | Out-Null
$scratchFull = (Resolve-Path $Scratch).Path

$bmp = New-Object System.Drawing.Bitmap(48, 48)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.Clear([System.Drawing.Color]::FromArgb(220, 48, 48))
$g.Dispose()
$bmp.Save("$scratchFull\dot.png", [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()

$utf8 = New-Object System.Text.UTF8Encoding($false)
function Write-Lf($path, $text) {
    [System.IO.File]::WriteAllText($path, ($text -replace "`r`n", "`n"), $utf8)
}

Write-Lf "$scratchFull\img-fn.md" @'
# Image Footnote

Inline image[^1] and inline fn^[See ![red dot](dot.png) here].

[^1]: Before ![red dot](dot.png) after.

'@

Write-Lf "$scratchFull\ref-fn.md" @'
# Ref Footnote

Ref image[^rimg], inline ref^[See [RefSite][r] and ![ref dot][img]], table[^tbl].

[^rimg]: Ref image ![ref dot][img] end.

[^tbl]: Intro:

    | H1 | H2 |
    | --- | --- |
    | **bold** | $x^2$ |

[r]: https://example.org "Ref Title"
[img]: dot.png "Ref Dot"

'@

Write-Lf "$scratchFull\anchor-end.md" @'
# Anchor End

AnchorEnd[^1] and Code[^2].

[^1]: **Should appear** even with trailing anchor!

[^2]:
        indented_code_line();

<a id="end"></a>

'@

Write-Lf "$scratchFull\steps.txt" @"
library-idle
open-tree img-fn.md
mode read
wait 500
shot $scratchFull\shots\img-fn.png
open-tree ref-fn.md
mode read
wait 500
shot $scratchFull\shots\ref-fn.png
export-pdf-html $scratchFull\html\ref-fn.html
open-tree anchor-end.md
mode read
wait 300
shot $scratchFull\shots\anchor-end.png
"@

$logPath = Join-Path $exeDir 'marklore-gate.log'
Remove-Item -Force -ErrorAction SilentlyContinue $logPath

$prevDataDir = $env:FOLIO_DATA_DIR
$env:FOLIO_DATA_DIR = "$scratchFull\_data"
try {
    $p = Start-Process -FilePath $exeFull -ArgumentList @('--size', '1100x850', '--script', "$scratchFull\steps.txt", $scratchFull) -Wait -PassThru -NoNewWindow
    if ($p.ExitCode -ne 0) {
        Write-Error "marklore-gate exited with code $($p.ExitCode)"
    }
} finally {
    if ($null -eq $prevDataDir) { Remove-Item Env:FOLIO_DATA_DIR -ErrorAction SilentlyContinue } else { $env:FOLIO_DATA_DIR = $prevDataDir }
}

if (-not (Test-Path $logPath)) {
    Write-Host "FAIL: missing log $logPath"
    exit 1
}

function Count-Red([string]$path, [double]$yFracMin) {
    $img = [System.Drawing.Bitmap]::FromFile($path)
    try {
        $n = 0
        $x0 = [int]($img.Width * 0.22); $x1 = [int]($img.Width * 0.78)
        $y0 = [int]($img.Height * $yFracMin); $y1 = [int]($img.Height * 0.95)
        for ($y = $y0; $y -lt $y1; $y += 2) {
            for ($x = $x0; $x -lt $x1; $x += 2) {
                $c = $img.GetPixel($x, $y)
                if ($c.R -gt 180 -and $c.G -lt 80 -and $c.B -lt 80) { $n++ }
            }
        }
        return $n
    } finally {
        $img.Dispose()
    }
}

function Count-Ink([string]$path, [double]$yFracMin) {
    $img = [System.Drawing.Bitmap]::FromFile($path)
    try {
        $bg = $img.GetPixel([int]($img.Width * 0.5), [int]($img.Height * 0.92))
        $n = 0
        $x0 = [int]($img.Width * 0.22); $x1 = [int]($img.Width * 0.78)
        $y0 = [int]($img.Height * $yFracMin); $y1 = [int]($img.Height * 0.85)
        for ($y = $y0; $y -lt $y1; $y += 2) {
            for ($x = $x0; $x -lt $x1; $x += 2) {
                $c = $img.GetPixel($x, $y)
                $d = [Math]::Abs($c.R - $bg.R) + [Math]::Abs($c.G - $bg.G) + [Math]::Abs($c.B - $bg.B)
                if ($d -gt 40) { $n++ }
            }
        }
        return $n
    } finally {
        $img.Dispose()
    }
}

$fail = 0
$r1 = Count-Red "$scratchFull\shots\img-fn.png" 0.35
if ($r1 -lt 100) { Write-Host "FAIL: img-fn.png missing red image in Read footnote (red=$r1)"; $fail++ }

$r2 = Count-Red "$scratchFull\shots\ref-fn.png" 0.35
if ($r2 -lt 100) { Write-Host "FAIL: ref-fn.png missing red ref-image in Read footnote (red=$r2)"; $fail++ }

$ink = Count-Ink "$scratchFull\shots\anchor-end.png" 0.45
if ($ink -lt 200) { Write-Host "FAIL: anchor-end.png missing footnote section below trailing anchor (ink=$ink)"; $fail++ }

$html = [System.IO.File]::ReadAllText("$scratchFull\html\ref-fn.html")
$fn2 = $html.IndexOf('id="fn2"')
$fn3 = $html.IndexOf('id="fn3"')
if ($fn2 -lt 0 -or $fn3 -lt 0) {
    Write-Host 'FAIL: missing fn2/fn3 in exported HTML'
    $fail++
} else {
    $inlineHtml = $html.Substring($fn2, $fn3 - $fn2)
    if ($inlineHtml -notmatch 'href="https://example\.org"') { Write-Host 'FAIL: inline footnote ref link not resolved in HTML export'; $fail++ }
    if ($inlineHtml -notmatch 'data:image/png;base64,') { Write-Host 'FAIL: inline footnote ref image not embedded in HTML export'; $fail++ }
    $tblHtml = $html.Substring($fn3)
    $tblEnd = $tblHtml.IndexOf('</table>')
    $backPos = $tblHtml.IndexOf('footnote-backref')
    if ($tblEnd -lt 0 -or $backPos -lt $tblEnd) { Write-Host 'FAIL: table footnote backref placed before </table>'; $fail++ }
}

if ($fail -gt 0) { exit 1 }
Write-Host "footnotes-check: OK (img_red=$r1 ref_red=$r2 anchor_ink=$ink)"
