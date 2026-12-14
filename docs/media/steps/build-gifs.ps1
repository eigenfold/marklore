# Builds the README GIFs from frames recorded by record-scene.ps1.
#
#   powershell -NoProfile -File docs\media\steps\build-gifs.ps1 -Lang zh|en -Scratch <folder>
#
# zh writes docs/media/<scene>.gif, en writes docs/media/<scene>-en.gif.
param(
    [Parameter(Mandatory)][ValidateSet("zh", "en")][string]$Lang,
    [Parameter(Mandatory)][string]$Scratch,
    [int]$MaxWidth = 1600,
    [int]$Colors = 128,
    [string[]]$Only = @()
)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repo = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$suffix = if ($Lang -eq "en") { "-en" } else { "" }
$frames = Join-Path $Scratch "$Lang\work\frames"

$scenes = [ordered]@{
    "ai-review"           = @{ frames = "f00,f01,f02,f03,f04,f05,f06,f07"; delays = "1200,1000,1400,1100,1600,1300,1500,1500" }
    "browser-reading"     = @{ frames = "f00,f01,f02,f03,f04,f05"; delays = "1300,1300,1400,1500,1400,1400" }
    "equation-references" = @{ frames = "f0000,f0001,f0002,f0004,f0006,f0010,f0020,f0023,f0026"; delays = "1500,1200,1600,90,90,90,90,90,1600" }
    "wysiwyg-editing"     = @{ frames = "f00,f01,f02,f03,f04,f05,f06"; delays = "1200,1200,1300,1200,1200,1300,1800" }
}
foreach ($name in $scenes.Keys) {
    if ($Only.Count -gt 0 -and $Only -notcontains $name) { continue }
    $s = $scenes[$name]
    $paths = $s.frames.Split(",") | ForEach-Object { Join-Path $frames "$name\$_.png" }
    $delays = $s.delays.Split(",") | ForEach-Object { [int]$_ }
    $out = Join-Path $repo "docs\media\$name$suffix.gif"
    & (Join-Path $repo "scripts\make-gif.ps1") -Frames $paths -DelaysMs $delays -Out $out -MaxWidth $MaxWidth -Colors $Colors
    "wrote $out ($((Get-Item $out).Length) B)"
}
