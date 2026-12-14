# Composes docs/media/overview-pair.png (zh) or overview-pair-en.png (en) at 2560x1040 (2x of 1280x520):
# left, the time-loop card rendered from overview-pair-diagram[-en].svg; right, the window capture
# written by the overview-pair scene (record-scene.ps1 -Scene overview-pair).
#
#   $env:__COMPAT_LAYER = 'DPIUNAWARE'   # render the SVG card at exactly 900x1040 pixels
#   powershell -NoProfile -STA -File docs\media\steps\compose-overview-pair.ps1 -Lang en -SpacePng <scratch>\en\work\out\overview-space.png
param(
    [Parameter(Mandatory)][ValidateSet("zh", "en")][string]$Lang,
    [Parameter(Mandatory)][string]$SpacePng
)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

function New-RoundedPath([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $gp = New-Object System.Drawing.Drawing2D.GraphicsPath; $d = $r * 2.0
    $gp.AddArc($x, $y, $d, $d, 180, 90); $gp.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $gp.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90); $gp.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $gp.CloseFigure(); return $gp
}

$repo = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$suffix = if ($Lang -eq "en") { "-en" } else { "" }
$svgPath = Join-Path $PSScriptRoot "overview-pair-diagram$suffix.svg"
$outPath = Join-Path $repo "docs\media\overview-pair$suffix.png"
$text = if ($Lang -eq "en") {
    @{ font = "Segoe UI"; head = "Space loop · read, find, write and review in one window"
       sub = "Library search, backlinks, a pinned preview and AI marks and proposals side by side" }
} else {
    @{ font = "Microsoft YaHei UI"; head = "空间闭环 · 读、查、写、审都在同一窗口"
       sub = "全库搜索、反向链接浮层、固定悬浮预览窗与 AI 标记／提议并排协作" }
}

$svg = [System.IO.File]::ReadAllText($svgPath, [System.Text.Encoding]::UTF8)
$svg = $svg.Substring($svg.IndexOf("<svg"))
$svg2x = [regex]::Replace($svg, 'width=.450.\s+height=.520.', 'width="900" height="1040"', 1)
$html = '<!DOCTYPE html><html><head><meta charset=utf-8><meta http-equiv=X-UA-Compatible content=IE=edge><style>html,body{margin:0;padding:0;width:900px;height:1040px;overflow:hidden;background:#f5f2ea;}</style></head><body>' + $svg2x + '</body></html>'
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("marklore-overview-diag-" + $PID + ".html")
[System.IO.File]::WriteAllText($tmp, $html, (New-Object System.Text.UTF8Encoding($false)))
try {
    $wb = New-Object System.Windows.Forms.WebBrowser
    $wb.ScrollBarsEnabled = $false; $wb.ScriptErrorsSuppressed = $true; $wb.Width = 900; $wb.Height = 1040
    $wb.Navigate(([System.Uri]$tmp).AbsoluteUri)
    while ($wb.ReadyState -ne [System.Windows.Forms.WebBrowserReadyState]::Complete) { [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 20 }
    $left = New-Object System.Drawing.Bitmap(900, 1040, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $wb.DrawToBitmap($left, (New-Object System.Drawing.Rectangle(0, 0, 900, 1040))); $wb.Dispose()
} finally { Remove-Item -Force $tmp -ErrorAction SilentlyContinue }

$out = New-Object System.Drawing.Bitmap(2560, 1040, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [System.Drawing.Graphics]::FromImage($out)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
$g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
$g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
$g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
$g.Clear([System.Drawing.Color]::FromArgb(255, 245, 242, 234))
$g.DrawImage($left, 0, 0, 900, 1040); $left.Dispose()
$borderPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 216, 211, 198), 2.5)
$rightPath = New-RoundedPath 912 28 1620 984 24
$g.FillPath((New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 252, 250, 245))), $rightPath)
$g.DrawPath($borderPen, $rightPath)
$fh = New-Object System.Drawing.Font($text.font, 26, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
$fs = New-Object System.Drawing.Font($text.font, 19, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
$g.DrawString($text.head, $fh, (New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 31, 37, 34))), 948, 54)
$g.DrawString($text.sub, $fs, (New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 98, 106, 101))), 948, 92)
$sp = [System.Drawing.Bitmap]::FromFile($SpacePng)
$sc = [Math]::Min(1556.0 / $sp.Width, 842.0 / $sp.Height)
$dw = [float]([Math]::Round($sp.Width * $sc)); $dh = [float]([Math]::Round($sp.Height * $sc))
$dx = [float](912.0 + (1620.0 - $dw) / 2.0); $dy = [float](138.0 + (842.0 - $dh) / 2.0)
$g.FillPath((New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(28, 0, 0, 0))), (New-RoundedPath ($dx + 4) ($dy + 6) $dw $dh 16))
$clip = New-RoundedPath $dx $dy $dw $dh 14; $old = $g.Clip; $g.SetClip($clip); $g.DrawImage($sp, $dx, $dy, $dw, $dh); $g.Clip = $old
$g.DrawPath($borderPen, $clip); $sp.Dispose(); $g.Dispose()
$out.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png); $out.Dispose()
"wrote $outPath"
