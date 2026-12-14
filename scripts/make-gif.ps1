<#
.SYNOPSIS
    Assembles PNG frames into a looping GIF89a with per-frame delays using built-in .NET only.

.DESCRIPTION
    Loads PNG frames via System.Drawing, optionally crops and downscales to at most MaxWidth (<= 2400 px),
    quantizes all frames to a shared Colors-entry (default 64) adaptive palette via PresentationCore,
    encodes frame 0 and minimal changed-rectangle delta frames (Disposal = 1) with GifBitmapEncoder,
    and writes a GIF89a stream with a NETSCAPE2.0 infinite-loop block and per-frame GCE delays.

.EXAMPLE
    pwsh/powershell -NoProfile -ExecutionPolicy Bypass -File scripts/make-gif.ps1 -Spec frames.json

    JSON spec format:
    {
      "out": "path/to/output.gif",
      "crop": [0, 32, 1040, 585],
      "maxWidth": 640,
      "colors": 64,
      "frames": [
        { "path": "frame-00.png", "delayMs": 1200 },
        { "path": "frame-01.png", "delayMs": 1000 }
      ]
    }

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts/make-gif.ps1 `
      -Frames f0.png,f1.png -DelaysMs 1200,1000 -Out out.gif -Crop 0,32,1040,585 -MaxWidth 640 -Colors 64
#>
param(
    [string]$Spec = "",
    [string[]]$Frames = @(),
    [int[]]$DelaysMs = @(),
    [string]$Out = "",
    [int[]]$Crop = @(),
    [int]$MaxWidth = 680,
    [int]$Colors = 64
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName PresentationCore
Add-Type -AssemblyName WindowsBase

if (-not ("MarkloreGifHelper" -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;

public static class MarkloreGifHelper {
    // Undithered nearest-color quantization preserves flat UI backgrounds for crisp text and high LZW compression.
    public static byte[] MapBgraToIndexed8(byte[] bgra, int width, int height, byte[] palRgb, int palCount) {
        int total = width * height;
        byte[] outIdx = new byte[total];
        var cache = new Dictionary<int, byte>(1024);
        for (int i = 0; i < total; i++) {
            int off = i * 4;
            int b = bgra[off];
            int g = bgra[off + 1];
            int r = bgra[off + 2];
            int key = (r << 16) | (g << 8) | b;
            byte bestIdx;
            if (!cache.TryGetValue(key, out bestIdx)) {
                int bestDist = int.MaxValue;
                bestIdx = 0;
                for (int p = 0; p < palCount; p++) {
                    int po = p * 3;
                    int dr = r - palRgb[po];
                    int dg = g - palRgb[po + 1];
                    int db = b - palRgb[po + 2];
                    int dist = dr * dr + dg * dg + db * db;
                    if (dist < bestDist) {
                        bestDist = dist;
                        bestIdx = (byte)p;
                        if (dist == 0) break;
                    }
                }
                cache[key] = bestIdx;
            }
            outIdx[i] = bestIdx;
        }
        return outIdx;
    }

    public static byte[] MaskUnchangedDelta(byte[] prev, byte[] curr, int width, int x0, int y0, int bw, int bh, byte transIdx) {
        byte[] outIdx = new byte[bw * bh];
        for (int dy = 0; dy < bh; dy++) {
            int srcRow = (y0 + dy) * width + x0;
            int dstRow = dy * bw;
            for (int dx = 0; dx < bw; dx++) {
                byte c = curr[srcRow + dx];
                outIdx[dstRow + dx] = (c == prev[srcRow + dx]) ? transIdx : c;
            }
        }
        return outIdx;
    }
}
"@
}

function Convert-BitmapToBgra32Source {
    param([System.Drawing.Bitmap]$Bitmap)
    $rect = New-Object System.Drawing.Rectangle 0, 0, $Bitmap.Width, $Bitmap.Height
    $bmpData = $Bitmap.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $stride = [Math]::Abs($bmpData.Stride)
        $byteCount = $stride * $Bitmap.Height
        $buffer = New-Object byte[] $byteCount
        [System.Runtime.InteropServices.Marshal]::Copy($bmpData.Scan0, $buffer, 0, $byteCount)
        return [System.Windows.Media.Imaging.BitmapSource]::Create(
            $Bitmap.Width,
            $Bitmap.Height,
            96.0,
            96.0,
            [System.Windows.Media.PixelFormats]::Bgra32,
            $null,
            $buffer,
            $stride
        )
    }
    finally {
        $Bitmap.UnlockBits($bmpData)
    }
}

function Load-ProcessedBitmap {
    param(
        [string]$Path,
        [int[]]$CropRect,
        [int]$TargetMaxWidth
    )
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $ms = New-Object System.IO.MemoryStream(,$bytes)
    $src = [System.Drawing.Bitmap]::FromStream($ms)
    try {
        $sx = 0; $sy = 0; $sw = $src.Width; $sh = $src.Height
        if ($CropRect.Count -eq 4) {
            $sx = [Math]::Max(0, [Math]::Min($CropRect[0], $src.Width - 1))
            $sy = [Math]::Max(0, [Math]::Min($CropRect[1], $src.Height - 1))
            $sw = [Math]::Max(1, [Math]::Min($CropRect[2], $src.Width - $sx))
            $sh = [Math]::Max(1, [Math]::Min($CropRect[3], $src.Height - $sy))
        }
        $dw = $sw
        $dh = $sh
        if ($dw -gt $TargetMaxWidth) {
            $scale = [double]$TargetMaxWidth / [double]$dw
            $dw = $TargetMaxWidth
            $dh = [Math]::Max(1, [int][Math]::Round($sh * $scale))
        }
        $dst = New-Object System.Drawing.Bitmap $dw, $dh, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [System.Drawing.Graphics]::FromImage($dst)
        try {
            $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
            $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
            $srcRect = New-Object System.Drawing.Rectangle $sx, $sy, $sw, $sh
            $dstRect = New-Object System.Drawing.Rectangle 0, 0, $dw, $dh
            $g.DrawImage($src, $dstRect, $srcRect, [System.Drawing.GraphicsUnit]::Pixel)
        }
        finally {
            $g.Dispose()
        }
        return $dst
    }
    finally {
        $src.Dispose()
        $ms.Dispose()
    }
}

function Parse-SingleFrameGif {
    param([byte[]]$Bytes)
    if ($Bytes.Length -lt 14) {
        throw "Encoded GIF stream too short ($($Bytes.Length) bytes)."
    }
    $lsdPacked = $Bytes[10]
    $pos = 13
    $gctBytes = [byte[]]@()
    $gctExp = 0
    if (($lsdPacked -band 0x80) -ne 0) {
        $gctExp = $lsdPacked -band 0x07
        $gctLen = 3 * (1 -shl ($gctExp + 1))
        $gctBytes = New-Object byte[] $gctLen
        [Array]::Copy($Bytes, $pos, $gctBytes, 0, $gctLen)
        $pos += $gctLen
    }

    while ($pos -lt $Bytes.Length) {
        $marker = $Bytes[$pos]
        if ($marker -eq 0x21) {
            $pos += 2
            while ($pos -lt $Bytes.Length) {
                $subLen = [int]$Bytes[$pos]
                $pos++
                if ($subLen -eq 0) { break }
                $pos += $subLen
            }
        }
        elseif ($marker -eq 0x2C) {
            break
        }
        else {
            throw ("Unexpected GIF block marker 0x{0:X2} at offset {1}." -f $marker, $pos)
        }
    }

    if ($pos + 10 -gt $Bytes.Length -or $Bytes[$pos] -ne 0x2C) {
        throw "GIF Image Descriptor not found."
    }
    $imgPacked = $Bytes[$pos + 9]
    $pos += 10

    $colorTable = $gctBytes
    $colorExp = $gctExp
    if (($imgPacked -band 0x80) -ne 0) {
        $colorExp = $imgPacked -band 0x07
        $lctLen = 3 * (1 -shl ($colorExp + 1))
        $colorTable = New-Object byte[] $lctLen
        [Array]::Copy($Bytes, $pos, $colorTable, 0, $lctLen)
        $pos += $lctLen
    }

    $lzwStart = $pos
    if ($pos -ge $Bytes.Length) {
        throw "GIF LZW minimum code size missing."
    }
    $pos++ # skip LZW minimum code size
    while ($pos -lt $Bytes.Length) {
        $subLen = [int]$Bytes[$pos]
        $pos++
        if ($subLen -eq 0) { break }
        $pos += $subLen
    }
    $lzwLen = $pos - $lzwStart
    $lzwData = New-Object byte[] $lzwLen
    [Array]::Copy($Bytes, $lzwStart, $lzwData, 0, $lzwLen)

    return [PSCustomObject]@{
        LsdPacked  = $lsdPacked
        BgIndex    = $Bytes[11]
        Aspect     = $Bytes[12]
        ColorExp   = $colorExp
        ColorTable = $colorTable
        LzwData    = $lzwData
    }
}

function Encode-SingleGifFrame {
    param([System.Windows.Media.Imaging.BitmapSource]$Source)
    $enc = New-Object System.Windows.Media.Imaging.GifBitmapEncoder
    $enc.Frames.Add([System.Windows.Media.Imaging.BitmapFrame]::Create($Source))
    $ms = New-Object System.IO.MemoryStream
    try {
        $enc.Save($ms)
        return Parse-SingleFrameGif -Bytes ($ms.ToArray())
    }
    finally {
        $ms.Dispose()
    }
}

function Compare-ByteArrays {
    param([byte[]]$A, [byte[]]$B)
    if ($A.Length -ne $B.Length) { return $false }
    for ($i = 0; $i -lt $A.Length; $i++) {
        if ($A[$i] -ne $B[$i]) { return $false }
    }
    return $true
}

function Write-U16LE {
    param([System.IO.Stream]$Stream, [int]$Value)
    $Stream.WriteByte([byte]($Value -band 0xFF))
    $Stream.WriteByte([byte](($Value -shr 8) -band 0xFF))
}

# Resolve inputs from -Spec or direct flags.
$frameList = New-Object System.Collections.Generic.List[object]
if (-not [string]::IsNullOrWhiteSpace($Spec)) {
    $specObj = Get-Content -LiteralPath $Spec -Raw -Encoding UTF8 | ConvertFrom-Json
    $Out = [string]$specObj.out
    if ($null -ne $specObj.PSObject.Properties["crop"] -and $null -ne $specObj.crop) {
        $Crop = @($specObj.crop | ForEach-Object { [int]$_ })
    }
    if ($null -ne $specObj.PSObject.Properties["maxWidth"] -and $null -ne $specObj.maxWidth) {
        $MaxWidth = [int]$specObj.maxWidth
    }
    if ($null -ne $specObj.PSObject.Properties["colors"] -and $null -ne $specObj.colors) {
        $Colors = [int]$specObj.colors
    }
    foreach ($f in $specObj.frames) {
        $frameList.Add([PSCustomObject]@{
            Path    = [string]$f.path
            DelayMs = [int]$f.delayMs
        })
    }
}
else {
    if ($Frames.Count -eq 0 -or $Frames.Count -ne $DelaysMs.Count) {
        throw "Provide -Spec or matching -Frames and -DelaysMs arrays."
    }
    for ($i = 0; $i -lt $Frames.Count; $i++) {
        $frameList.Add([PSCustomObject]@{
            Path    = $Frames[$i]
            DelayMs = [int]$DelaysMs[$i]
        })
    }
}

if ([string]::IsNullOrWhiteSpace($Out)) {
    throw "Output path -Out (or spec.out) is required."
}
if ($frameList.Count -eq 0) {
    throw "At least one frame is required."
}
if ($frameList.Count -gt 512) {
    throw "Frame count $($frameList.Count) exceeds 512."
}
$MaxWidth = [Math]::Max(1, [Math]::Min(2400, $MaxWidth))
$Colors = [Math]::Max(2, [Math]::Min(256, $Colors))

$bitmaps = New-Object System.Collections.Generic.List[System.Drawing.Bitmap]
try {
    foreach ($item in $frameList) {
        if (-not (Test-Path -LiteralPath $item.Path)) {
            throw "Missing input frame: $($item.Path)"
        }
        $bmp = Load-ProcessedBitmap -Path $item.Path -CropRect $Crop -TargetMaxWidth $MaxWidth
        $bitmaps.Add($bmp)
    }

    $width = $bitmaps[0].Width
    $height = $bitmaps[0].Height
    foreach ($bmp in $bitmaps) {
        if ($bmp.Width -ne $width -or $bmp.Height -ne $height) {
            throw "Frame dimensions mismatch: expected ${width}x${height}, got $($bmp.Width)x$($bmp.Height)."
        }
    }

    # Build a single shared adaptive palette from a vertical contact strip of all frames.
    $stripBmp = New-Object System.Drawing.Bitmap $width, ($height * $bitmaps.Count), ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $sg = [System.Drawing.Graphics]::FromImage($stripBmp)
        try {
            for ($i = 0; $i -lt $bitmaps.Count; $i++) {
                $sg.DrawImage($bitmaps[$i], 0, $i * $height, $width, $height)
            }
        }
        finally {
            $sg.Dispose()
        }
        $stripSrc = Convert-BitmapToBgra32Source -Bitmap $stripBmp
    }
    finally {
        $stripBmp.Dispose()
    }

    $paletteSlots = [Math]::Max(2, $Colors - 1)
    $rawPalette = New-Object System.Windows.Media.Imaging.BitmapPalette $stripSrc, $paletteSlots
    $palList = New-Object System.Collections.Generic.List[System.Windows.Media.Color]
    foreach ($c in $rawPalette.Colors) {
        $palList.Add($c)
    }
    $transIdx = [byte]$palList.Count
    $palList.Add([System.Windows.Media.Colors]::Magenta)
    $sharedPalette = New-Object System.Windows.Media.Imaging.BitmapPalette (,$palList)

    $palCount = $rawPalette.Colors.Count
    $palRgb = New-Object byte[] ($palCount * 3)
    for ($p = 0; $p -lt $palCount; $p++) {
        $c = $palList[$p]
        $palRgb[$p * 3]     = $c.R
        $palRgb[$p * 3 + 1] = $c.G
        $palRgb[$p * 3 + 2] = $c.B
    }

    # Quantize every frame cleanly without dithering and keep index buffers for delta rects.
    $indexedFrames = New-Object System.Collections.Generic.List[object]
    for ($i = 0; $i -lt $bitmaps.Count; $i++) {
        $bmp = $bitmaps[$i]
        $rect = New-Object System.Drawing.Rectangle 0, 0, $width, $height
        $bmpData = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        try {
            $stride = [Math]::Abs($bmpData.Stride)
            $bgra = New-Object byte[] ($stride * $height)
            [System.Runtime.InteropServices.Marshal]::Copy($bmpData.Scan0, $bgra, 0, $bgra.Length)
        }
        finally {
            $bmp.UnlockBits($bmpData)
        }
        $pixels = [MarkloreGifHelper]::MapBgraToIndexed8($bgra, $width, $height, $palRgb, $palCount)

        if ($indexedFrames.Count -gt 0 -and (Compare-ByteArrays -A $indexedFrames[$indexedFrames.Count - 1].Pixels -B $pixels)) {
            $indexedFrames[$indexedFrames.Count - 1].DelayMs += [Math]::Max(20, $frameList[$i].DelayMs)
        }
        else {
            $indexedFrames.Add([PSCustomObject]@{
                Pixels  = $pixels
                DelayMs = [Math]::Max(20, $frameList[$i].DelayMs)
            })
        }
    }

    $frame0Src = [System.Windows.Media.Imaging.BitmapSource]::Create(
        $width, $height, 96.0, 96.0,
        [System.Windows.Media.PixelFormats]::Indexed8, $sharedPalette, $indexedFrames[0].Pixels, $width
    )
    $parsed0 = Encode-SingleGifFrame -Source $frame0Src
    $gct = $parsed0.ColorTable

    $outDir = Split-Path -Parent $Out
    if (-not [string]::IsNullOrWhiteSpace($outDir) -and -not (Test-Path -LiteralPath $outDir)) {
        New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    }

    $outStream = New-Object System.IO.MemoryStream
    try {
        # Header: GIF89a
        $header = [System.Text.Encoding]::ASCII.GetBytes("GIF89a")
        $outStream.Write($header, 0, $header.Length)

        # Logical Screen Descriptor (promote Frame 0's color table to GCT)
        Write-U16LE -Stream $outStream -Value $width
        Write-U16LE -Stream $outStream -Value $height
        if ($gct.Length -gt 0) {
            $lsdPacked = [byte](0xF0 -bor ($parsed0.ColorExp -band 0x07))
            $outStream.WriteByte($lsdPacked)
            $outStream.WriteByte($parsed0.BgIndex)
            $outStream.WriteByte($parsed0.Aspect)
            $outStream.Write($gct, 0, $gct.Length)
        }
        else {
            $outStream.WriteByte([byte]($parsed0.LsdPacked -band 0x7F))
            $outStream.WriteByte($parsed0.BgIndex)
            $outStream.WriteByte($parsed0.Aspect)
        }

        # NETSCAPE2.0 infinite loop extension
        [byte[]]$netscape = @(
            0x21, 0xFF, 0x0B,
            0x4E, 0x45, 0x54, 0x53, 0x43, 0x41, 0x50, 0x45, 0x32, 0x2E, 0x30,
            0x03, 0x01, 0x00, 0x00, 0x00
        )
        $outStream.Write($netscape, 0, $netscape.Length)

        $totalMs = 0
        for ($i = 0; $i -lt $indexedFrames.Count; $i++) {
            $fr = $indexedFrames[$i]
            $delayMs = $fr.DelayMs
            $totalMs += $delayMs
            $cs = [Math]::Max(2, [Math]::Min(65535, [int][Math]::Round($delayMs / 10.0)))

            $x0 = 0; $y0 = 0; $bw = $width; $bh = $height
            $parsed = $parsed0
            $useTrans = $false
            if ($i -gt 0) {
                $prev = $indexedFrames[$i - 1].Pixels
                $curr = $fr.Pixels
                $minX = $width; $minY = $height; $maxX = -1; $maxY = -1
                for ($y = 0; $y -lt $height; $y++) {
                    $rowOff = $y * $width
                    for ($x = 0; $x -lt $width; $x++) {
                        if ($curr[$rowOff + $x] -ne $prev[$rowOff + $x]) {
                            if ($x -lt $minX) { $minX = $x }
                            if ($x -gt $maxX) { $maxX = $x }
                            if ($y -lt $minY) { $minY = $y }
                            if ($y -gt $maxY) { $maxY = $y }
                        }
                    }
                }
                if ($maxX -ge $minX -and $maxY -ge $minY) {
                    $x0 = $minX
                    $y0 = $minY
                    $bw = $maxX - $minX + 1
                    $bh = $maxY - $minY + 1
                }
                else {
                    $x0 = 0; $y0 = 0; $bw = 1; $bh = 1
                }
                $deltaPixels = [MarkloreGifHelper]::MaskUnchangedDelta($prev, $curr, $width, $x0, $y0, $bw, $bh, $transIdx)
                $deltaSrc = [System.Windows.Media.Imaging.BitmapSource]::Create(
                    $bw, $bh, 96.0, 96.0,
                    [System.Windows.Media.PixelFormats]::Indexed8, $sharedPalette, $deltaPixels, $bw
                )
                $parsed = Encode-SingleGifFrame -Source $deltaSrc
                $useTrans = $true
            }

            $needLct = -not (Compare-ByteArrays -A $parsed.ColorTable -B $gct)
            $frameTransIdx = $transIdx
            if ($useTrans -and $needLct -and $parsed.ColorTable.Length -ge 3) {
                for ($ci = 0; $ci -lt ($parsed.ColorTable.Length / 3); $ci++) {
                    if ($parsed.ColorTable[$ci * 3] -eq 255 -and $parsed.ColorTable[$ci * 3 + 1] -eq 0 -and $parsed.ColorTable[$ci * 3 + 2] -eq 255) {
                        $frameTransIdx = [byte]$ci
                        break
                    }
                }
            }

            # Graphic Control Extension (Disposal=1 Do Not Dispose -> 0x04, +0x01 if transparent index used)
            $outStream.WriteByte(0x21)
            $outStream.WriteByte(0xF9)
            $outStream.WriteByte(0x04)
            if ($useTrans) {
                $outStream.WriteByte(0x05)
                Write-U16LE -Stream $outStream -Value $cs
                $outStream.WriteByte($frameTransIdx)
            }
            else {
                $outStream.WriteByte(0x04)
                Write-U16LE -Stream $outStream -Value $cs
                $outStream.WriteByte(0x00)
            }
            $outStream.WriteByte(0x00)

            # Image Descriptor
            $outStream.WriteByte(0x2C)
            Write-U16LE -Stream $outStream -Value $x0
            Write-U16LE -Stream $outStream -Value $y0
            Write-U16LE -Stream $outStream -Value $bw
            Write-U16LE -Stream $outStream -Value $bh
            if ($needLct -and $parsed.ColorTable.Length -gt 0) {
                $outStream.WriteByte([byte](0x80 -bor ($parsed.ColorExp -band 0x07)))
                $outStream.Write($parsed.ColorTable, 0, $parsed.ColorTable.Length)
            }
            else {
                $outStream.WriteByte(0x00)
            }

            $outStream.Write($parsed.LzwData, 0, $parsed.LzwData.Length)
        }

        # GIF Trailer
        $outStream.WriteByte(0x3B)
        $gifBytes = $outStream.ToArray()
        [System.IO.File]::WriteAllBytes($Out, $gifBytes)

        Write-Output ("GIF: {0} | {1}x{2} | frames={3} | duration={4}ms | bytes={5}" -f $Out, $width, $height, $indexedFrames.Count, $totalMs, $gifBytes.Length)
    }
    finally {
        $outStream.Dispose()
    }
}
finally {
    foreach ($bmp in $bitmaps) {
        $bmp.Dispose()
    }
}
