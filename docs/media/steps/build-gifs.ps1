# Builds the README GIFs from frames recorded by record-scene.ps1.
#
#   powershell -NoProfile -File docs\media\steps\build-gifs.ps1 -Lang zh|en -Scratch <folder>
#
# zh writes docs/media/<scene>.gif, en writes docs/media/<scene>-en.gif.
# A frame name ending in * stands for a filmed run (the script's film mode, files <name>000.png,
# <name>001.png, ...): every file of it, in order, each shown for that entry's delay.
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
    "ai-review"           = @{ frames = "f00,a*,f01,b*,f02,c*,f03,f04,d*,f05,e*,f06,f07"; delays = "1200,90,1000,90,1300,60,1100,1600,60,1200,80,1400,1500" }
    "browser-reading"     = @{ frames = "f00,a*,f01,b*,f02,c*,f03,d*,f04,e*,f05"; delays = "1300,50,1500,50,1400,50,1500,50,1400,50,1400" }
    "equation-references" = @{ frames = "f0000,a*,f0001,b*,f0002,c*,f0003"; delays = "1500,40,1200,50,1600,40,1600" }
    "wysiwyg-editing"     = @{ frames = "f00,a*,f01,b*,f02,c*,f03,d*,f04,e*,f05,f06"; delays = "1200,60,1200,80,1300,80,1200,60,1200,50,1300,1800" }
}
foreach ($name in $scenes.Keys) {
    if ($Only.Count -gt 0 -and $Only -notcontains $name) { continue }
    $s = $scenes[$name]
    $names = $s.frames.Split(",")
    $each = $s.delays.Split(",") | ForEach-Object { [int]$_ }
    if ($names.Count -ne $each.Count) { throw "${name}: $($names.Count) frames but $($each.Count) delays" }
    $paths = @(); $delays = @()
    for ($i = 0; $i -lt $names.Count; $i++) {
        if ($names[$i].EndsWith("*")) {
            $run = $names[$i].TrimEnd("*")
            $files = @(Get-ChildItem -Path (Join-Path $frames $name) -Filter "$run*.png" | Where-Object { $_.BaseName -match "^$([regex]::Escape($run))\d{3}$" } | Sort-Object Name)
            if ($files.Count -eq 0) { throw "${name}: no frames for $($names[$i])" }
            foreach ($file in $files) { $paths += $file.FullName; $delays += $each[$i] }
        } else {
            $paths += Join-Path $frames "$name\$($names[$i]).png"; $delays += $each[$i]
        }
    }
    $out = Join-Path $repo "docs\media\$name$suffix.gif"
    & (Join-Path $repo "scripts\make-gif.ps1") -Frames $paths -DelaysMs $delays -Out $out -MaxWidth $MaxWidth -Colors $Colors
    "wrote $out ($((Get-Item $out).Length) B)"
}
