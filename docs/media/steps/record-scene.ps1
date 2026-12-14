# Records one README scene with a `--features shot` build and rescales every PNG it writes to 2x.
#
#   powershell -NoProfile -File docs\media\steps\record-scene.ps1 -Gate <shot build exe> -Lang zh|en -Scene <name> -Scratch <folder>
#
# Steps come from docs\media\steps\<scene>.txt (zh) or docs\media\steps\en\<scene>.txt (en). Each run
# rebuilds the demo library with prepare-library-<lang>.ps1 and starts from a fresh data folder, so
# scenes do not share marks, proposals or edits. The app runs DPI-aware at the display's own scale;
# the captures are then resampled (high-quality bicubic) to twice the window's logical size.
param(
    [Parameter(Mandatory)][string]$Gate,
    [Parameter(Mandatory)][ValidateSet("zh", "en")][string]$Lang,
    [Parameter(Mandatory)][string]$Scene,
    [Parameter(Mandatory)][string]$Scratch,
    [string]$Fonts = "",
    [double]$DisplayScale = 0
)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$repo = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$steps = if ($Lang -eq "zh") { Join-Path $PSScriptRoot "$Scene.txt" } else { Join-Path $PSScriptRoot "en\$Scene.txt" }
if (-not (Test-Path $steps)) { throw "no steps: $steps" }

$root = Join-Path $Scratch $Lang
& (Join-Path $PSScriptRoot "prepare-library-$Lang.ps1") -RepoRoot $repo -ScratchRoot $root | Out-Null
$work = Join-Path $root "work"
$lib = if ($Lang -eq "zh") { Join-Path $work "Marklore 示例" } else { Join-Path $work "Marklore Showcase" }

$data = Join-Path $root "data-$Scene"
if (Test-Path $data) { Remove-Item -Recurse -Force $data }
New-Item -ItemType Directory -Force -Path $data | Out-Null
if ($Fonts) { Copy-Item -Recurse -Force $Fonts (Join-Path $data "fonts") }

$frames = Join-Path $work "frames\$Scene"
if (Test-Path $frames) { Remove-Item -Recurse -Force $frames }
New-Item -ItemType Directory -Force -Path $frames, (Join-Path $work "out") | Out-Null
Copy-Item -Force $steps (Join-Path $work "steps.txt")

$env:FOLIO_DATA_DIR = $data
$env:MARKLORE_DATA_DIR = $data
# A scene that shows an animation (a line `# motion: on` in its steps) records it as it plays;
# the others keep the settled frames the regression screenshots use.
if (Select-String -Quiet -Pattern '^#\s*motion:\s*on' -Path $steps) { $env:MARKLORE_CHROME_MOTION = "on" } else { Remove-Item Env:MARKLORE_CHROME_MOTION -ErrorAction SilentlyContinue }
Remove-Item Env:__COMPAT_LAYER -ErrorAction SilentlyContinue
$started = Get-Date
$p = Start-Process -FilePath $Gate -WorkingDirectory $work -WindowStyle Hidden -Wait -PassThru `
    -ArgumentList @("--script", "steps.txt", "--size", "1280x800", "`"$lib`"")
if ($p.ExitCode -ne 0) { throw "gate exited with $($p.ExitCode)" }

if ($DisplayScale -le 0) {
    $dpi = (Get-ItemProperty "HKCU:\Control Panel\Desktop\WindowMetrics" -Name AppliedDPI -ErrorAction SilentlyContinue).AppliedDPI
    $DisplayScale = if ($dpi) { $dpi / 96.0 } else { 1.0 }
}
$factor = 2.0 / $DisplayScale

$shots = @(Get-ChildItem -Recurse (Join-Path $work "out"), $frames -Filter *.png |
    Where-Object { $_.LastWriteTime -ge $started })
foreach ($f in $shots) {
    $src = [System.Drawing.Bitmap]::FromFile($f.FullName)
    $w = [int][Math]::Round($src.Width * $factor); $h = [int][Math]::Round($src.Height * $factor)
    if ([Math]::Abs($factor - 1.0) -lt 0.01) { $src.Dispose(); continue }
    $dst = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($dst)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
    $g.DrawImage($src, 0, 0, $w, $h)
    $g.Dispose(); $src.Dispose()
    $dst.Save($f.FullName, [System.Drawing.Imaging.ImageFormat]::Png); $dst.Dispose()
}
"$Lang/$Scene : $($shots.Count) PNG at 2x in $work"
