param(
    [Parameter(Mandatory)][string]$RepoRoot,
    [Parameter(Mandatory)][string]$ScratchRoot
)
# English counterpart of prepare-library-zh.ps1: copies the English showcase and adds the
# demo notes the README scenes use (docs/media/steps/en/*.txt).
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$utf8 = New-Object System.Text.UTF8Encoding($false)
function Write-Lf([string]$Path, [string]$Text) {
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    [System.IO.File]::WriteAllText($Path, ($Text -replace "`r`n", "`n"), $utf8)
}

$work = Join-Path $ScratchRoot "work"
$lib = Join-Path $work "Marklore Showcase"
if (Test-Path $lib) { Remove-Item -Recurse -Force $lib }
Copy-Item -Recurse -Force (Join-Path $RepoRoot "assets\showcase\en") $lib

$sec02 = Join-Path $lib "02-Science and Typesetting"

# 1. Compact full-window note (formulas + \tag + table + section rails + backlinks)
Write-Lf (Join-Path $sec02 "Spectral Estimation and Windows.md") @"
# Spectral Estimation and Windows

Finite sampling cuts a continuous signal off at the edges of the observation interval. A window in time is a convolution in frequency, so spectral resolution and side-lobe suppression are traded within one set of parameters.

## Continuous Spectrum and Energy

For a square-integrable signal `$f \in L^2(\mathbb{R})$`, the Fourier transform and Parseval's energy identity satisfy (see the [Convolution Theorem](Convolution%20Theorem.md#thm-conv)):

<a id="eq-energy"></a>

`$$
\hat{f}(\omega) = \int_{-\infty}^{\infty} f(t)e^{-i\omega t}\,dt, \qquad \|f\|_2^2 = \frac{1}{2\pi}\int_{-\infty}^{\infty} |\hat{f}(\omega)|^2\,d\omega \tag{1}
`$$

## Main Lobes and Side Lobes of Common Windows

A real measurement keeps only `$N$` samples, and multiplying them by a window `$w[n]$` causes **spectral leakage**. The table compares three common windows in frequency:

| Window | Shape | Main lobe width | Peak side lobe (dB) | Energy norm |
|---|---|---|---:|---|
| Rectangular | ![Rectangular window](assets/window-icon-rect.svg) | `$4\pi / N$` | -13.3 | `$\|w\|_2 = \sqrt{N}$` |
| Hann | ![Hann window](assets/window-icon-hann.svg) | `$8\pi / N$` | -31.5 | `$\|w\|_2 = \sqrt{3N/8}$` |
| Blackman | Very low side-lobe envelope | `$12\pi / N$` | -58.1 | `$|W(\omega)| = O(\omega^{-3})$` |

---

## Checking the Sampling Parameters

When neighbouring spectral peaks are closer than the main-lobe half-width `$\Delta\omega = 4\pi/N$`, lengthen the observation `$N$` first, then choose the window by dynamic range and the [anti-aliasing sample rate](Sampling%20and%20Charts.md).
"@

# 2. Serif typography + section fold rails + --- + <details>
Write-Lf (Join-Path $sec02 "Spectral Localization and Folding.md") @"
# Spectral Localization and Section Folding

## 1. The Time–Frequency Trade-off

For a smooth window `$w \in \mathcal{S}(\mathbb{R})$`, side-lobe decay is set by its regularity at the end points.

<details open>
<summary>Derivation · Integration by Parts and Boundary Cancellation</summary>

If `$w(t)$` has `$m-1$` derivatives that vanish at `$\pm T/2$`, integrating by parts gives `$\hat{w}(\omega) = (i\omega)^{-m}\widehat{w^{(m)}}(\omega)$`.

</details>

### 1.1 An Asymptotic Side-Lobe Bound

The Hann window `$w_{\mathrm{Hann}}(t) = \frac{1}{2}(1 + \cos(2\pi t/T))$` is smooth at its end points.

Its side lobes roll off at `$-18\text{ dB/oct}$`, three times the rectangular rate.

---

## 2. Choosing an Observation Window

When two sinusoids have comparable amplitudes but close frequencies `$\Delta f \approx 1/T$`, the main-lobe width decides the resolution; when a weak signal sits next to a strong interferer, a cosine-sum window with lower side lobes buys the dynamic range it needs.
"@

# 3. Compact WYSIWYG in-place editing note (inline formula + unpadded table + side-by-side images)
Write-Lf (Join-Path $sec02 "Editing in Place.md") @"
# Editing in Place

Anti-aliasing asks for a sample rate of `$f_s \ge 2B$`; when the analog filter has a finite transition band, leave extra bandwidth so that high frequencies do not fold back into the baseband.

| Filter order |   Minimum sample rate | Stop-band attenuation   |
|---|---:|---:|
| 4th-order Butterworth |   2.0B | -48 dB   |
| 6th-order Butterworth |   2.2B | -72 dB   |

<img src="assets/spectrum-overview.svg" alt="Time and frequency" width="48%"> <img src="assets/sampling-aliasing.svg" alt="Sampling and aliasing" width="48%">
"@

# 4. Long technical note (~2,100 blocks with equations, tables and diagrams), listed in the tree
$sb = New-Object System.Text.StringBuilder
[void]$sb.Append("# Signal Processing Handbook`n`n")
[void]$sb.Append("Derivations, parameter tables and pipelines for discrete-time Fourier analysis, windowed spectral estimation, multirate filter banks and fast convolution: over two thousand blocks for checking layout and smooth scrolling in a long document.`n`n")
for ($s = 1; $s -le 300; $s++) {
    $tag = $s
    [void]$sb.Append("## Section $s · Multirate Spectral Estimation and Error Bounds`n`n")
    [void]$sb.Append("In subband split $s, the input `$x[n] \in \ell^2(\mathbb{Z})$` passes the anti-aliasing kernel `$h_k[n]$` and is decimated by `$M=4$`. For subband index `$k = $($s % 8)$`, alias cancellation keeps reconstruction ripple below `$10^{-6}$` across the passband.`n`n")
    [void]$sb.Append("`$$`nE_{$s}(\omega) = \frac{1}{M}\sum_{m=0}^{M-1} H_k\!\left(\omega - \frac{2\pi m}{M}\right) X\!\left(\omega - \frac{2\pi m}{M}\right) \tag{$tag}`n`$$`n`n")
    if ($s % 3 -eq 1) {
        $snr1 = 52 + ($s % 25)
        $snr2 = 74 + ($s % 20)
        [void]$sb.Append("| Channel | Taps `$L$` | Main lobe | Stop band (dB) | Reconstruction error |`n")
        [void]$sb.Append("|---|---:|---|---:|---|`n")
        [void]$sb.Append("| Channel A-$s | 64 | `$2\pi / 64$` | -$snr1.4 | `$\|e\|_2 \le 1.8\times 10^{-4}$` |`n")
        [void]$sb.Append("| Channel B-$s | 128 | `$2\pi / 128$` | -$snr2.8 | `$\|e\|_2 \le 2.4\times 10^{-6}$` |`n`n")
    }
    if ($s % 15 -eq 1) {
        [void]$sb.Append("``````mermaid`nflowchart LR`n    X$s[`"input x[n]`"] --> H$s[`"polyphase H_$s(z)`"]`n    H$s --> D$s[`"decimate by M`"]`n    D$s --> F$s[`"FFT spectrum`"]`n```````n`n")
    }
    [void]$sb.Append("With Parseval's relation `$\sum_n |x[n]|^2 = \frac{1}{2\pi}\int_{-\pi}^{\pi} |X(e^{i\omega})|^2 d\omega$`, the group delay of this subband varies by less than `$0.05$` samples at high frequencies.`n`n")
}
Write-Lf (Join-Path $sec02 "Signal Processing Handbook.md") $sb.ToString()

# Links into the spectral note so it shows live backlink badges
$convPath = Join-Path $sec02 "Convolution Theorem.md"
$convText = [System.IO.File]::ReadAllText($convPath, $utf8)
$convExtra = "`nIn a finite observation, this convolution in frequency is the [energy identity](Spectral%20Estimation%20and%20Windows.md#eq-energy) of [Spectral Estimation and Windows](Spectral%20Estimation%20and%20Windows.md).`n"
Write-Lf $convPath ($convText + $convExtra)

$sampPath = Join-Path $sec02 "Sampling and Charts.md"
$sampText = [System.IO.File]::ReadAllText($sampPath, $utf8)
$sampExtra = "`nFor the trade-off between main lobe and side lobes after windowing, compare [Spectral Estimation and Windows](Spectral%20Estimation%20and%20Windows.md) and its [energy identity (1)](Spectral%20Estimation%20and%20Windows.md#eq-energy).`n"
Write-Lf $sampPath ($sampText + $sampExtra)

Write-Lf (Join-Path $sec02 "_目录.md") @"
# 02 · Science and Typesetting

> This page shows: the second tour section, a signal processing walk-through covering formulas, sortable tables, code blocks, Mermaid diagrams, `<details>` fold blocks, local images, properties and export to several formats.

This section follows a signal processing thread to show inline and display formulas, tables, code in several languages, flowcharts, sequence diagrams and XY charts, borderless folded proofs, footnotes, YAML properties, library search and export.

- [Fourier Analysis](Fourier%20Analysis.md)
  - [Spectral Estimation and Windows](Spectral%20Estimation%20and%20Windows.md)
  - [Convolution Theorem](Convolution%20Theorem.md)
  - [Sampling and Charts](Sampling%20and%20Charts.md)
- [Spectral Localization and Folding](Spectral%20Localization%20and%20Folding.md)
- [Editing in Place](Editing%20in%20Place.md)
- [Reading List and Export](Reading%20List%20and%20Export.md)
- [Signal Processing Handbook](Signal%20Processing%20Handbook.md)
"@

Write-Output "Library prepared at $lib"
